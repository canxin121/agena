//! Built-in human renderer for tool results.
//!
//! Tool output is durable machine-readable data, but the transcript should
//! present the useful facts a person needs to make a decision. This renderer
//! is the shared fallback for bundled tools: structured results become
//! Markdown, tables, command cards, diffs, or search results instead of a
//! generic JSON dump. JSON remains the last-resort representation for an
//! opaque result that has no readable text projection.

use std::collections::BTreeSet;

use agena_domain::text::{
    MarkerPlacement, truncate_head_tail_scalars, truncate_scalars_with_marker,
};
use agena_domain::{
    ArtifactRef, AttachmentSource, RawOutput, ToolOutput, ViewBlock, WebSearchResult,
};
use agena_tool::{
    CronJobSummary, CronRunSummary, FileSearchResultFacts, RenderContext, RenderError,
    ToolHumanRenderer, normalize_tool_summary, result_title_fragment_for_tool,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use crate::tool::payload::{ReadAttachmentOutput, ToolPayloadOutput};

/// A renderer for one built-in tool result. `tool_name` follows the same
/// resolution rules as [`ToolPayloadOutput::from_tool_output`]; `command` and
/// `cwd` let shell executions render a `$ command` card instead of a bare
/// output card.
#[derive(Debug, Clone)]
pub struct BuiltinHumanRenderer {
    pub tool_name: String,
    /// The shell command line from the invocation input, when known.
    pub command: Option<String>,
    /// The working directory from the invocation input, when known.
    pub cwd: Option<String>,
}

impl BuiltinHumanRenderer {
    const GENERIC_MAX_DEPTH: usize = 2;
    const GENERIC_MAX_ROWS: usize = 100;
    const GENERIC_MAX_COLUMNS: usize = 10;
    const GENERIC_MAX_VALUE_CHARS: usize = 1_200;
    const HUMAN_TEXT_MAX_CHARS: usize = 12_000;

    /// Preparing content returns only a reference. Nothing is displayed until
    /// the normal answer contains the fenced embed.
    pub fn inline_reply_model(tool_name: &str, raw: &RawOutput) -> Option<String> {
        if agena_domain::is_inline_ui_prepare_tool(tool_name) {
            let prepared = raw.payload.as_ref()?.get("inline_ui_prepared")?;
            let prepared =
                serde_json::from_value::<agena_domain::PreparedInlineUi>(prepared.clone()).ok()?;
            prepared.validate().ok()?;
            return Some(serde_json::json!({
                "reference": prepared.reference, "embed": prepared.marker(),
                "revision": raw.payload.as_ref().and_then(|value|value.get("revision")).cloned().unwrap_or(serde_json::json!(1)),
                "phase": raw.payload.as_ref().and_then(|value|value.get("phase")).cloned().unwrap_or(serde_json::json!("complete")),
                "message": "Not displayed yet. Insert embed unchanged in the answer; update this same reference for new facts."
            }).to_string());
        }
        None
    }

    pub fn new(tool_name: impl Into<String>) -> Self {
        Self {
            tool_name: tool_name.into(),
            command: None,
            cwd: None,
        }
    }

    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Derive the compact collapsed-row summary from the human-readable
    /// channel and the structured payload. The model projection is often a
    /// JSON serialization of the payload, which is useful to the model but is
    /// not a useful transcript headline.
    pub fn human_summary(raw: &RawOutput) -> String {
        let text = raw.text_content().trim();
        let text_json = Self::json_document(text);
        let payload = raw.payload.as_ref().or(text_json.as_ref());

        if !text.is_empty()
            && text_json.is_none()
            && Self::is_summary_text(text)
            && !payload.is_some_and(Self::has_descriptive_summary)
        {
            return normalize_tool_summary(text);
        }
        if let Some(summary) = payload.and_then(Self::payload_summary) {
            return normalize_tool_summary(summary);
        }
        if !text.is_empty() && text_json.is_none() {
            let first_line = text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or(text);
            return normalize_tool_summary(first_line);
        }
        if raw.truncated {
            return "Output truncated".to_owned();
        }
        if !raw.managed_outputs.is_empty() {
            return format!("{} managed output", raw.managed_outputs.len());
        }
        "No output".to_owned()
    }

    /// Derive the one-line result summary with the same tool-specific facts
    /// used by the collapsed title. Generic payload summaries remain the
    /// fallback so a descriptive message is preferred over a bare completed
    /// status.
    pub fn human_summary_for_tool(tool_name: &str, raw: &RawOutput) -> String {
        let specialized = result_title_fragment_for_tool(tool_name, raw);
        if !specialized.is_empty()
            && !matches!(
                specialized.as_str(),
                "completed" | "running" | "queued" | "failed"
            )
        {
            return normalize_tool_summary(specialized);
        }
        Self::human_summary(raw)
    }

    fn has_descriptive_summary(payload: &Value) -> bool {
        let Some(object) = payload.as_object() else {
            return false;
        };
        ["summary", "message", "title", "description"]
            .iter()
            .any(|key| {
                object
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty())
            })
    }

    fn payload_summary(payload: &Value) -> Option<String> {
        let object = payload.as_object()?;
        for key in ["summary", "message", "title", "description"] {
            if let Some(Value::String(value)) = object.get(key)
                && !value.trim().is_empty()
            {
                return Some(value.clone());
            }
        }

        for key in [
            "results",
            "findings",
            "servers",
            "snapshots",
            "resources",
            "resource_templates",
            "prompts",
            "jobs",
            "entries",
            "steps",
            "paths",
            "matches",
            "changes",
            "loaded_paths",
            "files",
            "memories",
            "sources",
            "warnings",
            "events",
            "items",
            "tasks",
        ] {
            if let Some(Value::Array(values)) = object.get(key) {
                return Some(format!(
                    "{} {}",
                    values.len(),
                    Self::count_label(key, values.len())
                ));
            }
        }

        for key in [
            "count",
            "total",
            "tool_count",
            "finding_count",
            "file_count",
            "source_count",
            "snapshot_count",
            "warning_count",
            "event_count",
            "memory_count",
        ] {
            if let Some(value) = object.get(key).and_then(Value::as_u64) {
                return Some(format!(
                    "{value} {}",
                    Self::count_label(key, value as usize)
                ));
            }
        }

        object
            .get("status")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(ToOwned::to_owned)
    }

    fn count_label(key: &str, count: usize) -> &'static str {
        match (key, count == 1) {
            ("results", true) => "result",
            ("results", false) => "results",
            ("findings", true) => "finding",
            ("findings", false) => "findings",
            ("servers", true) => "server",
            ("servers", false) => "servers",
            ("snapshots", true) => "snapshot",
            ("snapshots", false) => "snapshots",
            ("resources", true) => "resource",
            ("resources", false) => "resources",
            ("resource_templates", true) => "template",
            ("resource_templates", false) => "templates",
            ("prompts", true) => "prompt",
            ("prompts", false) => "prompts",
            ("jobs", true) => "job",
            ("jobs", false) => "jobs",
            ("entries", true) => "entry",
            ("entries", false) => "entries",
            ("steps", true) => "step",
            ("steps", false) => "steps",
            ("paths", true) => "path",
            ("paths", false) => "paths",
            ("changes", true) => "file changed",
            ("changes", false) => "files changed",
            ("loaded_paths", true) => "file loaded",
            ("loaded_paths", false) => "files loaded",
            ("files", true) => "file",
            ("files", false) => "files",
            ("matches", true) => "match",
            ("matches", false) => "matches",
            ("memories", true) => "memory",
            ("memories", false) => "memories",
            ("sources", true) => "source",
            ("sources", false) => "sources",
            ("warnings", true) => "warning",
            ("warnings", false) => "warnings",
            ("events", true) => "event",
            ("events", false) => "events",
            ("items", true) => "item",
            ("items", false) => "items",
            ("tasks", true) => "task",
            ("tasks", false) => "tasks",
            ("count", _) => "items",
            ("total", _) => "items",
            ("tool_count", _) => "tools",
            ("finding_count", _) => "findings",
            ("file_count", _) => "files",
            ("source_count", _) => "sources",
            ("snapshot_count", _) => "snapshots",
            ("warning_count", _) => "warnings",
            ("event_count", _) => "events",
            ("memory_count", _) => "memories",
            _ => "items",
        }
    }

    /// Render opaque output with the human-readable channel first.
    ///
    /// Bundled plugins deliberately keep their durable payloads open-ended:
    /// the settings, MCP, browser, memory, workflow, and provider adapters
    /// all return different JSON shapes. Treating every unknown shape as a
    /// JSON card made a short human summary hide the useful fields (for
    /// example, `settings.inspect` returned only "Inspected settings"). The
    /// generic projection below turns shallow objects and arrays into the same
    /// Markdown/details/table vocabulary used by the typed renderers. JSON is
    /// still the last resort for a genuinely opaque value.
    fn fallback(raw: &RawOutput) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let text = raw.text_content();
        let text_json = Self::json_document(text);
        if let Some(value) = &text_json {
            blocks.extend(Self::generic_payload_blocks(value, "text-data", false));
        } else if !text.trim().is_empty() {
            blocks.push(ViewBlock::Markdown {
                id: Some("text".into()),
                text: Self::bounded_human_text(text),
            });
        }

        // A plugin's text channel is often a deliberately concise list or
        // document preview. Project any additional structured facts below it.
        if let Some(payload) = raw.payload.as_ref().filter(|payload| !payload.is_null()) {
            blocks.extend(Self::generic_payload_blocks(
                payload,
                "result",
                !text.trim().is_empty(),
            ));
        }

        if blocks.is_empty()
            && let Some(payload) = text_json.as_ref().or(raw.payload.as_ref())
            && !payload.is_null()
        {
            blocks.push(ViewBlock::Json {
                id: Some("payload".into()),
                value: Self::redacted_setting_value(payload, None),
            });
        }

        Self::raw_media_blocks(&mut blocks, raw);
        Self::raw_attachment_blocks(&mut blocks, raw);
        if blocks.is_empty() {
            blocks.push(Self::markdown_block("empty", "No output."));
        }
        Self::raw_flags(&mut blocks, raw);
        blocks
    }

    fn json_document(text: &str) -> Option<Value> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let value = serde_json::from_str(text).ok()?;
        matches!(value, Value::Object(_) | Value::Array(_)).then_some(value)
    }

    fn is_summary_text(text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || Self::json_document(text).is_some() || text.len() > 320 {
            return false;
        }
        let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
        lines <= 2
            && !text.contains("```")
            && !text.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("- ") || line.starts_with("* ") || line.starts_with("| ")
            })
    }

    fn humanize_key(key: &str) -> String {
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

    fn generic_scalar(value: &Value) -> bool {
        matches!(
            value,
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
        )
    }

    fn generic_field_value(value: &Value) -> String {
        match value {
            Value::Null => "—".to_owned(),
            Value::String(text) if text.trim().is_empty() => "—".to_owned(),
            Value::String(text) => Self::bounded_generic_text(text),
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => value.to_string(),
            _ => Self::bounded_generic_text(&Self::display_value(value)),
        }
    }

    fn bounded_generic_text(value: &str) -> String {
        truncate_scalars_with_marker(
            value,
            Self::GENERIC_MAX_VALUE_CHARS,
            "… [truncated]",
            MarkerPlacement::AfterContent,
        )
        .text
    }

    /// Keep a long human document useful in a collapsed presentation by
    /// retaining both its beginning and its conclusion. The durable raw
    /// output still contains the complete text; this bound only controls the
    /// eagerly rendered view.
    fn bounded_human_text(value: &str) -> String {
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

    fn bounded_generic_value(value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(Self::bounded_generic_text(text)),
            Value::Object(_) | Value::Array(_) => Self::redacted_setting_value(value, None),
            _ => value.clone(),
        }
    }

    fn generic_skip_key(key: &str) -> bool {
        // These values are either redundant with the readable text or are
        // machine contracts that make a table unreadable. Their presence is
        // still available in the model payload and in the JSON fallback when
        // no other projection can be made.
        if matches!(
            key,
            "input_schema" | "output_schema" | "schema" | "provider_raw" | "raw" | "trace"
        ) {
            return true;
        }
        // A generic fallback must never turn a credential-bearing payload
        // into a readable secret dump. Settings have an additional
        // path-aware redaction pass below; this key-level guard covers
        // metadata and unknown plugin envelopes.
        Self::sensitive_setting_key(key)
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
            "client_secret",
            "credential",
            "cookie",
        ]
        .iter()
        .any(|marker| key.contains(marker))
            || key == "token"
            || key.ends_with("_token")
    }

    fn setting_path_is_sensitive(path: &str) -> bool {
        let path = path.to_ascii_lowercase();
        Self::sensitive_setting_key(path.as_str())
            || path.split(['.', '/', ':']).any(Self::sensitive_setting_key)
    }

    /// Redact settings without hiding useful non-secret configuration. A
    /// setting named `providers.openai.api_key` is masked even though its
    /// actual field is simply called `value`; nested records are also
    /// redacted when their own `path` identifies a secret setting.
    fn redacted_setting_value(value: &Value, path_hint: Option<&str>) -> Value {
        if path_hint.is_some_and(Self::setting_path_is_sensitive) {
            return Value::String("[redacted]".to_owned());
        }
        let mut value = value.clone();
        Self::redact_setting_children(&mut value, false);
        value
    }

    fn redact_setting_children(value: &mut Value, sensitive_path: bool) {
        match value {
            Value::Object(object) => Self::redact_setting_object(object, sensitive_path),
            Value::Array(values) => {
                for child in values {
                    Self::redact_setting_children(child, sensitive_path);
                }
            }
            _ => {}
        }
    }

    fn redact_setting_object(object: &mut serde_json::Map<String, Value>, sensitive_path: bool) {
        let sensitive_path = sensitive_path
            || ["path", "key", "setting"]
                .iter()
                .filter_map(|key| object.get(*key).and_then(Value::as_str))
                .any(Self::setting_path_is_sensitive);
        for (key, child) in object {
            if Self::sensitive_setting_key(key)
                || (sensitive_path && matches!(key.as_str(), "value" | "current" | "previous"))
            {
                *child = Value::String("[redacted]".to_owned());
            } else {
                Self::redact_setting_children(child, sensitive_path);
            }
        }
    }

    fn redacted_setting_records(values: &[Value]) -> Vec<Value> {
        values
            .iter()
            .map(|value| {
                let Some(object) = value.as_object() else {
                    return value.clone();
                };
                let path = object
                    .get("path")
                    .or_else(|| object.get("key"))
                    .and_then(Value::as_str);
                Self::redacted_setting_value(value, path)
            })
            .collect()
    }

    fn generic_object_table(id: &str, values: &[Value]) -> Option<ViewBlock> {
        let objects = values
            .iter()
            .filter_map(Value::as_object)
            .collect::<Vec<_>>();
        if objects.len() != values.len() || objects.is_empty() {
            return None;
        }

        let mut columns = Vec::new();
        let mut seen = BTreeSet::new();
        for object in &objects {
            for (column, value) in *object {
                if Self::generic_skip_key(column)
                    || !Self::generic_scalar(value)
                    || !seen.insert(column.clone())
                {
                    continue;
                }
                columns.push(column.clone());
                if columns.len() == Self::GENERIC_MAX_COLUMNS {
                    break;
                }
            }
            if columns.len() == Self::GENERIC_MAX_COLUMNS {
                break;
            }
        }
        if columns.is_empty() {
            return None;
        }

        let rows = objects
            .iter()
            .take(Self::GENERIC_MAX_ROWS)
            .map(|object| {
                columns
                    .iter()
                    .map(|column| object.get(column).cloned().unwrap_or(Value::Null))
                    .map(|value| Self::bounded_generic_value(&value))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        Some(ViewBlock::Table {
            id: Some(id.to_owned()),
            columns: columns
                .iter()
                .map(|column| Self::humanize_key(column))
                .collect(),
            rows,
        })
    }

    fn generic_value_blocks(id: &str, title: &str, value: &Value) -> Vec<ViewBlock> {
        let value = Self::redacted_setting_value(value, None);
        Self::generic_value_blocks_at_depth(id, title, &value, 0)
    }

    fn generic_value_blocks_at_depth(
        id: &str,
        title: &str,
        value: &Value,
        depth: usize,
    ) -> Vec<ViewBlock> {
        match value {
            Value::Object(object) => Self::generic_object_blocks(id, title, object, depth, false),
            Value::Array(values) => {
                if values.is_empty() {
                    return vec![Self::markdown_block(
                        format!("{id}-empty"),
                        format!("### {title}\nNo items."),
                    )];
                }
                if let Some(table) = Self::generic_object_table(id, values) {
                    let mut blocks = vec![table];
                    if values.len() > Self::GENERIC_MAX_ROWS {
                        blocks.push(Self::markdown_block(
                            format!("{id}-table-status"),
                            format!(
                                "_Showing the first {} of {} rows._",
                                Self::GENERIC_MAX_ROWS,
                                values.len()
                            ),
                        ));
                    }
                    blocks.extend(Self::generic_array_nested_blocks(id, values, depth));
                    return blocks;
                }
                let items = values
                    .iter()
                    .take(Self::GENERIC_MAX_ROWS)
                    .map(Self::generic_field_value)
                    .collect::<Vec<_>>();
                vec![Self::markdown_block(
                    format!("{id}-list"),
                    format!(
                        "### {title}\n{}",
                        items
                            .iter()
                            .map(|item| format!("- {item}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ),
                )]
                .into_iter()
                .chain((values.len() > Self::GENERIC_MAX_ROWS).then(|| {
                    Self::markdown_block(
                        format!("{id}-list-status"),
                        format!(
                            "_Showing the first {} of {} items._",
                            Self::GENERIC_MAX_ROWS,
                            values.len()
                        ),
                    )
                }))
                .collect()
            }
            value => vec![Self::details_block(
                id,
                title,
                &[(title, Self::generic_field_value(value))],
            )],
        }
    }

    /// Preserve nested facts that cannot fit into the scalar columns of an
    /// object table. For example, workflow steps have `checkpoints`, MCP
    /// prompt messages have nested content, and browser records can carry
    /// nested result objects. Flattening one level keeps the table compact
    /// while still exposing those facts as their own bounded table/list.
    fn generic_array_nested_blocks(id: &str, values: &[Value], depth: usize) -> Vec<ViewBlock> {
        if depth > Self::GENERIC_MAX_DEPTH {
            return Vec::new();
        }

        let mut nested = std::collections::BTreeMap::<String, (Vec<Value>, bool)>::new();
        for object in values.iter().filter_map(Value::as_object) {
            for (key, value) in object {
                if Self::generic_skip_key(key) || Self::generic_scalar(value) {
                    continue;
                }
                let (values, truncated) = nested.entry(key.clone()).or_default();
                if values.len() >= Self::GENERIC_MAX_ROWS {
                    *truncated = true;
                    continue;
                }
                match value {
                    Value::Array(items) => {
                        let remaining = Self::GENERIC_MAX_ROWS.saturating_sub(values.len());
                        if items.len() > remaining {
                            *truncated = true;
                        }
                        values.extend(items.iter().take(remaining).cloned());
                    }
                    value => values.push(value.clone()),
                }
            }
        }

        nested
            .into_iter()
            .flat_map(|(key, (values, truncated))| {
                let child_id = format!("{id}-{}", key.replace(['.', '_'], "-"));
                let child_title = Self::humanize_key(key.as_str());
                let mut blocks = Self::generic_value_blocks_at_depth(
                    child_id.as_str(),
                    child_title.as_str(),
                    &Value::Array(values),
                    depth + 1,
                );
                if truncated {
                    blocks.push(Self::markdown_block(
                        format!("{child_id}-status"),
                        format!(
                            "_Nested {child_title} values were capped at {}._",
                            Self::GENERIC_MAX_ROWS
                        ),
                    ));
                }
                blocks
            })
            .collect()
    }

    fn generic_object_blocks(
        id: &str,
        title: &str,
        object: &serde_json::Map<String, Value>,
        depth: usize,
        text_rendered: bool,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let fields = object
            .iter()
            .filter(|(key, value)| {
                !Self::generic_skip_key(key)
                    && !(text_rendered && key.as_str() == "text")
                    && !Self::technical_field(&Self::humanize_key(key))
                    && Self::generic_scalar(value)
            })
            .filter(|(_, value)| !matches!(value, Value::Null))
            .map(|(key, value)| (Self::humanize_key(key), Self::generic_field_value(value)))
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            let fields = fields
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect::<Vec<_>>();
            blocks.push(Self::details_block(id, title, &fields));
        }

        for (key, value) in object {
            if Self::generic_skip_key(key) || Self::generic_scalar(value) {
                continue;
            }
            let child_id = format!("{id}-{}", key.replace(['.', '_'], "-"));
            let child_title = Self::humanize_key(key);
            // Arrays at the depth boundary can still become useful bounded
            // tables/lists (browser snapshots commonly put `elements` here).
            // Only stop descending into another object at the boundary; the
            // array renderer itself will suppress deeper nested projections.
            if depth >= Self::GENERIC_MAX_DEPTH && matches!(value, Value::Object(_)) {
                blocks.push(Self::markdown_block(
                    child_id,
                    format!("### {child_title}\n{}", Self::generic_field_value(value)),
                ));
            } else {
                blocks.extend(Self::generic_value_blocks_at_depth(
                    child_id.as_str(),
                    child_title.as_str(),
                    value,
                    depth + 1,
                ));
            }
        }
        blocks
    }

    fn generic_payload_blocks(payload: &Value, id: &str, text_rendered: bool) -> Vec<ViewBlock> {
        // RawOutput::text_content reads this exact string or top-level text
        // field. Once it is the body, Details should contain only additional
        // facts. Nested text fields and other descriptions remain untouched.
        match Self::redacted_setting_value(payload, None) {
            Value::String(_) if text_rendered => Vec::new(),
            Value::Object(object) if text_rendered => {
                Self::generic_object_blocks(id, "Details", &object, 0, true)
            }
            value => Self::generic_value_blocks_at_depth(id, "Details", &value, 0),
        }
    }

    fn read_attachment_has_media_card(
        description: &ReadAttachmentOutput,
        read_info: Option<&Value>,
        loaded_paths: &[String],
        raw: &RawOutput,
    ) -> bool {
        // Keep the original path visible even when the durable attachment is
        // now an opaque blob reference. Matching names alone cannot establish
        // that a media card represents this particular read result.
        if description.path.trim().is_empty()
            || !loaded_paths.iter().any(|path| path == &description.path)
        {
            return false;
        }
        let read_hash = read_info
            .filter(|info| {
                info.get("path").and_then(Value::as_str) == Some(description.path.as_str())
            })
            .and_then(|info| info.get("sha256"))
            .and_then(Value::as_str)
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
        raw.attachments.iter().any(|item| {
            if item.kind != description.kind
                || item.mime != description.mime
                || item.size_bytes != Some(description.size_bytes)
                || description
                    .filename
                    .as_ref()
                    .is_some_and(|name| item.filename.as_ref() != Some(name))
                || description
                    .width
                    .is_some_and(|width| item.width != Some(width))
                || description
                    .height
                    .is_some_and(|height| item.height != Some(height))
                || description
                    .duration_ms
                    .is_some_and(|duration| item.duration_ms != Some(duration))
                || description
                    .page_count
                    .is_some_and(|pages| item.page_count != Some(pages))
            {
                return false;
            }
            let same_bytes = read_hash.is_some_and(|hash| {
                item.sha256
                    .as_deref()
                    .is_some_and(|value| hash.eq_ignore_ascii_case(value))
            });
            match &item.source {
                AttachmentSource::LocalPath { path } => path == &description.path,
                AttachmentSource::Url { url } => {
                    if let Some(path) = url.strip_prefix("file://") {
                        path == description.path.as_str()
                    } else {
                        same_bytes
                            && ["agena:media:", "https://", "http://"]
                                .iter()
                                .any(|prefix| url.starts_with(prefix))
                    }
                }
                AttachmentSource::DataUrl { url } => {
                    same_bytes
                        && url.starts_with("data:")
                        && url
                            .split_once(',')
                            .is_some_and(|(_, data)| !data.is_empty())
                }
                AttachmentSource::Base64 { data } => same_bytes && !data.is_empty(),
                // These sources need their descriptive fallback; a Media
                // block alone does not make provider-only or expired bytes
                // available to either human client.
                AttachmentSource::FileId { .. }
                | AttachmentSource::ProviderData { .. }
                | AttachmentSource::Unavailable { .. } => false,
            }
        })
    }

    pub fn attachment_artifact(attachment: &agena_domain::AttachmentItem) -> ArtifactRef {
        let uri = match &attachment.source {
            AttachmentSource::Url { url } | AttachmentSource::DataUrl { url } => url.clone(),
            AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. } => {
                format!("data:{};base64,{data}", attachment.mime)
            }
            AttachmentSource::FileId { file_id } => format!("file-id:{file_id}"),
            AttachmentSource::LocalPath { path } => format!("file://{path}"),
            // The bytes are gone; keep a stable, non-resolvable uri so the
            // view still renders the attachment row instead of panicking.
            AttachmentSource::Unavailable { .. } => format!("unavailable:{}", attachment.kind),
        };
        ArtifactRef {
            uri,
            mime: attachment.mime.clone(),
            name: attachment
                .filename
                .clone()
                .or_else(|| attachment.title.clone()),
            size_bytes: attachment.size_bytes,
            sha256: attachment.sha256.clone(),
        }
    }

    fn raw_media_blocks(blocks: &mut Vec<ViewBlock>, raw: &RawOutput) {
        for (index, attachment) in raw.attachments.iter().enumerate() {
            let id = if raw.attachments.len() == 1 {
                "media".to_owned()
            } else {
                format!("media-{index}")
            };
            blocks.push(ViewBlock::Media {
                id: Some(id),
                artifact: Self::attachment_artifact(attachment),
            });
        }
    }

    fn attachment_source_label(attachment: &agena_domain::AttachmentItem) -> String {
        match &attachment.source {
            // The bytes belong to the media preview, not the metadata table.
            AttachmentSource::DataUrl { .. } => format!("data:{}", attachment.mime),
            AttachmentSource::Unavailable { reason } => Self::bounded_generic_text(reason),
            _ => attachment
                .source
                .summary_hint()
                .map(Self::bounded_generic_text)
                .unwrap_or_default(),
        }
    }

    fn raw_attachment_blocks(blocks: &mut Vec<ViewBlock>, raw: &RawOutput) {
        if raw.attachments.is_empty()
            // Resolvable attachments already have a first-class preview/file
            // card. Repeating their Kind/Label/Source table obscures that card.
            // Retain the textual fallback for unavailable/provider-only bytes.
            || raw.attachments.iter().all(|attachment| {
                !matches!(
                    &attachment.source,
                    AttachmentSource::Unavailable { .. } | AttachmentSource::ProviderData { .. }
                ) && blocks.iter().any(|block| {
                    matches!(block, ViewBlock::Media { artifact, .. }
                        if artifact.uri == Self::attachment_artifact(attachment).uri)
                })
            })
            || blocks.iter().any(|block| {
                matches!(
                    block.block_id(),
                    Some("attachment") | Some("attachments") | Some("image-meta")
                )
            })
        {
            return;
        }
        if raw.attachments.len() == 1 {
            let attachment = &raw.attachments[0];
            let fields = [
                ("Kind", attachment.kind.to_string()),
                ("Label", attachment.summary_label()),
                ("MIME", attachment.mime.clone()),
                ("Source", Self::attachment_source_label(attachment)),
                (
                    "Size",
                    attachment
                        .size_bytes
                        .map(|size| format!("{size} bytes"))
                        .unwrap_or_default(),
                ),
                (
                    "Dimensions",
                    match (attachment.width, attachment.height) {
                        (Some(width), Some(height)) => format!("{width} × {height}"),
                        _ => String::new(),
                    },
                ),
                (
                    "Duration",
                    attachment
                        .duration_ms
                        .map(|duration| format!("{duration} ms"))
                        .unwrap_or_default(),
                ),
                (
                    "Pages",
                    attachment
                        .page_count
                        .map(|pages| pages.to_string())
                        .unwrap_or_default(),
                ),
                ("SHA-256", attachment.sha256.clone().unwrap_or_default()),
            ];
            blocks.push(Self::details_block("attachments", "Attachment", &fields));
            return;
        }

        let rows = raw
            .attachments
            .iter()
            .map(|attachment| {
                vec![
                    Value::String(attachment.kind.to_string()),
                    Value::String(attachment.summary_label()),
                    Value::String(attachment.mime.clone()),
                    Value::String(Self::attachment_source_label(attachment)),
                    attachment
                        .size_bytes
                        .map(|size| Value::String(format!("{size} bytes")))
                        .unwrap_or(Value::Null),
                ]
            })
            .collect::<Vec<_>>();
        blocks.push(ViewBlock::Table {
            id: Some("attachments".into()),
            columns: vec![
                "Kind".into(),
                "Label".into(),
                "MIME".into(),
                "Source".into(),
                "Size".into(),
            ],
            rows,
        });
    }

    fn markdown_block(id: impl Into<String>, text: impl Into<String>) -> ViewBlock {
        ViewBlock::Markdown {
            id: Some(id.into()),
            text: text.into(),
        }
    }

    /// Render source/text previews with a fence that cannot be closed by the
    /// content itself. Tool output is untrusted user/workspace data; a fixed
    /// triple-backtick fence would turn a file containing ``` into malformed
    /// Markdown and could make the rest of the presentation look like code.
    fn markdown_code_block(
        id: impl Into<String>,
        heading: &str,
        text: &str,
        language: Option<&str>,
    ) -> ViewBlock {
        let text = Self::bounded_human_text(text);
        let max_backticks = text
            .split(|character| character != '`')
            .map(str::len)
            .max()
            .unwrap_or_default();
        let fence = "`".repeat(max_backticks.max(2) + 1);
        let language = language.unwrap_or_default();
        Self::markdown_block(
            id,
            format!("### {heading}\n{fence}{language}\n{text}\n{fence}"),
        )
    }

    fn source_language(path: &str) -> Option<&'static str> {
        let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match extension.as_str() {
            "rs" => "rust",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "ts" | "tsx" => "typescript",
            "py" => "python",
            "rb" => "ruby",
            "go" => "go",
            "java" => "java",
            "c" => "c",
            "h" | "hpp" | "cc" | "cpp" => "cpp",
            "cs" => "csharp",
            "php" => "php",
            "sh" | "bash" | "zsh" => "bash",
            "ps1" => "powershell",
            "json" => "json",
            "yaml" | "yml" => "yaml",
            "toml" => "toml",
            "html" | "htm" => "html",
            "css" => "css",
            "sql" => "sql",
            "md" | "markdown" => "markdown",
            _ => return None,
        })
    }

    fn technical_field(label: &str) -> bool {
        matches!(
            label.to_ascii_lowercase().as_str(),
            "sha-256"
                | "sha256"
                | "before sha-256"
                | "after sha-256"
                | "hash"
                | "hash skipped"
                | "revision"
                | "request id"
                | "response id"
                | "correlation id"
                | "last event"
                | "catalog generation"
                | "generation"
        )
    }

    fn inline_code(value: &str) -> String {
        let max_run = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(max_run + 1);
        let value = value.replace(['\n', '\r'], " ");
        format!("{fence} {value} {fence}")
    }

    fn detail_value(label: &str, value: &str) -> String {
        if value == "[redacted]" {
            return value.to_owned();
        }
        if matches!(
            label.to_ascii_lowercase().as_str(),
            "path"
                | "file"
                | "name"
                | "command"
                | "pattern"
                | "branch"
                | "model"
                | "id"
                | "session"
                | "task"
                | "process"
                | "monitor"
                | "query"
                | "uri"
                | "url"
                | "target"
                | "kind"
                | "root"
                | "type"
        ) {
            return Self::inline_code(value);
        }
        let mut escaped = String::new();
        for c in value.chars() {
            if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>') {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        escaped.replace('\n', "\n  ")
    }

    fn details_block(id: impl Into<String>, title: &str, fields: &[(&str, String)]) -> ViewBlock {
        let mut lines = vec![format!("### {title}")];
        for (label, value) in fields {
            if !value.trim().is_empty() && !Self::technical_field(label) {
                lines.push(format!(
                    "- **{label}**: {}",
                    Self::detail_value(label, value)
                ));
            }
        }
        Self::markdown_block(id, lines.join("\n"))
    }

    fn details_block_if_nonempty(
        id: impl Into<String>,
        title: &str,
        fields: &[(&str, String)],
    ) -> Option<ViewBlock> {
        fields
            .iter()
            .any(|(label, value)| !value.trim().is_empty() && !Self::technical_field(label))
            .then(|| Self::details_block(id, title, fields))
    }

    fn list_block(id: impl Into<String>, title: &str, values: &[String]) -> Option<ViewBlock> {
        if values.is_empty() {
            return None;
        }
        let mut lines = vec![format!("### {title}")];
        lines.extend(values.iter().map(|value| format!("- {value}")));
        Some(Self::markdown_block(id, lines.join("\n")))
    }

    fn table_block(
        id: impl Into<String>,
        columns: Vec<&str>,
        rows: Vec<Vec<Value>>,
    ) -> Option<ViewBlock> {
        if rows.is_empty() {
            return None;
        }
        Some(ViewBlock::Table {
            id: Some(id.into()),
            columns: columns.into_iter().map(str::to_owned).collect(),
            rows,
        })
    }

    fn serialized<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }

    fn display_value(value: &Value) -> String {
        match value {
            Value::Null => String::new(),
            Value::String(value) => value.clone(),
            _ => serde_json::to_string(&Self::redacted_setting_value(value, None))
                .unwrap_or_default(),
        }
    }

    fn readable_problem(value: &Value) -> String {
        if let Value::Object(object) = value {
            if let Some(Value::Object(user)) = object.get("user") {
                for key in ["fallback", "message"] {
                    if let Some(Value::String(message)) = user.get(key)
                        && !message.trim().is_empty()
                    {
                        return message.clone();
                    }
                }
            }
            for key in ["message", "detail", "fallback"] {
                if let Some(Value::String(message)) = object.get(key)
                    && !message.trim().is_empty()
                {
                    return message.clone();
                }
            }
        }
        Self::display_value(value)
    }

    fn event_log_blocks(events: &[agena_domain::ProcessEvent]) -> Vec<ViewBlock> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for event in events {
            match event.stream {
                agena_domain::ProcessStream::Stdout => stdout.push(event.line.clone()),
                agena_domain::ProcessStream::Stderr => stderr.push(event.line.clone()),
            }
        }
        let mut blocks = Vec::new();
        if !stdout.is_empty() {
            blocks.push(ViewBlock::Log {
                id: Some("stdout".into()),
                stream: agena_domain::CommandOutputStream::Stdout,
                text: Self::bounded_human_text(stdout.join("\n").as_str()),
            });
        }
        if !stderr.is_empty() {
            blocks.push(ViewBlock::Log {
                id: Some("stderr".into()),
                stream: agena_domain::CommandOutputStream::Stderr,
                text: Self::bounded_human_text(stderr.join("\n").as_str()),
            });
        }
        blocks
    }

    fn process_rows(processes: &[agena_domain::ProcessSummary]) -> Vec<Vec<Value>> {
        processes
            .iter()
            .map(|process| {
                vec![
                    json!(process.process_id),
                    json!(process.status.to_string()),
                    json!(process.command),
                    json!(
                        process
                            .exit_code
                            .map(|code| code.to_string())
                            .unwrap_or_default()
                    ),
                    json!(process.buffered_lines),
                    json!(process.dropped_lines),
                ]
            })
            .collect()
    }

    fn cron_job_rows(jobs: &[CronJobSummary]) -> Vec<Vec<Value>> {
        jobs.iter()
            .map(|job| {
                let schedule = job
                    .expression
                    .as_deref()
                    .or(job.at.as_deref())
                    .map(Self::bounded_generic_text)
                    .unwrap_or_default();
                let schedule = match job.timezone.as_deref() {
                    Some(timezone) if !timezone.trim().is_empty() && !schedule.is_empty() => {
                        format!("{schedule} ({})", Self::bounded_generic_text(timezone))
                    }
                    _ => schedule,
                };
                let status = if job.paused {
                    "paused"
                } else if job.completed {
                    "completed"
                } else {
                    job.last_run_status.as_deref().unwrap_or("ready")
                };
                let failure = job
                    .last_run_failure
                    .as_ref()
                    .map(Self::serialized)
                    .map(|value| Self::readable_problem(&value))
                    .map(|value| Self::bounded_generic_text(&value))
                    .unwrap_or_default();
                vec![
                    json!(job.id),
                    json!(schedule),
                    json!(status),
                    json!(
                        job.next_fire_at
                            .as_deref()
                            .map(Self::compact_timestamp)
                            .unwrap_or_default()
                    ),
                    json!(Self::bounded_generic_text(&job.prompt)),
                    json!(failure),
                ]
            })
            .collect()
    }

    fn cron_columns() -> Vec<&'static str> {
        vec!["ID", "Schedule", "Status", "Next", "Task", "Issue"]
    }

    /// ISO timestamps are useful in the raw result but too wide for a table
    /// cell and a collapsed title. Keep the date, minute, and timezone while
    /// dropping seconds/fractional precision.
    fn compact_timestamp(value: &str) -> String {
        let value = value.trim();
        if value.is_ascii()
            && value.len() >= 16
            && value.as_bytes().get(10) == Some(&b'T')
            && value.as_bytes().get(13) == Some(&b':')
        {
            let mut compact = format!("{} {}", &value[..10], &value[11..16]);
            if value.ends_with('Z') {
                compact.push('Z');
            } else if value.as_bytes().get(19) == Some(&b'+')
                || value.as_bytes().get(19) == Some(&b'-')
            {
                let end = value
                    .char_indices()
                    .skip(19)
                    .take_while(|(_, character)| *character != ' ')
                    .map(|(index, character)| index + character.len_utf8())
                    .last()
                    .unwrap_or(value.len())
                    .min(value.len());
                compact.push_str(&value[19..end.min(25)]);
            }
            return compact;
        }
        Self::bounded_generic_text(value)
    }

    fn compact_epoch_millis(value: &Value) -> String {
        let Some(millis) = value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        else {
            return Self::generic_field_value(value);
        };
        DateTime::<Utc>::from_timestamp_millis(millis)
            .map(|timestamp| timestamp.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| millis.to_string())
    }

    fn cron_run_rows(entries: &[CronRunSummary]) -> Vec<Vec<Value>> {
        entries
            .iter()
            .map(|entry| {
                let failure = entry
                    .failure
                    .as_ref()
                    .map(Self::serialized)
                    .map(|value| Self::readable_problem(&value))
                    .map(|value| Self::bounded_generic_text(&value))
                    .unwrap_or_default();
                vec![
                    json!(entry.job_id),
                    json!(Self::compact_timestamp(&entry.triggered_at)),
                    json!(entry.status),
                    json!(
                        entry
                            .attempt
                            .map(|attempt| attempt.to_string())
                            .unwrap_or_default()
                    ),
                    json!(entry.delivery_key.clone().unwrap_or_default()),
                    json!(
                        entry
                            .session_id
                            .map(|id| id.to_string())
                            .unwrap_or_default()
                    ),
                    json!(failure),
                ]
            })
            .collect()
    }

    fn raw_flags(blocks: &mut Vec<ViewBlock>, raw: &RawOutput) {
        if let Some(error) = raw
            .payload
            .as_ref()
            .and_then(|payload| payload.get("output_capture_error"))
            .and_then(Value::as_str)
        {
            blocks.push(Self::details_block(
                "capture-error",
                "Output capture interrupted",
                &[("Reason", error.to_owned())],
            ));
        }
        if !raw.truncated && raw.managed_outputs.is_empty() {
            return;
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
                    .map(|item| item.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        blocks.push(Self::details_block("output-meta", "Output status", &fields));
    }

    /// A tool result's text field may not be covered by its other view blocks.
    fn append_unrendered_payload_text(blocks: &mut Vec<ViewBlock>, raw: &RawOutput) {
        let text = raw.text_content().trim();
        if text.is_empty() || Self::json_document(text).is_some() {
            return;
        }
        if let Some(payload) = raw.payload.as_ref() {
            let includes = |value: &Value| {
                value
                    .as_str()
                    .is_some_and(|body| !body.trim().is_empty() && text.contains(body.trim()))
            };
            if blocks.iter().any(|block| match block.block_id() {
                Some("web-fetch" | "web-fetch-content") => includes(&payload["markdown"]),
                Some("memory-body") => includes(&payload["body"]),
                Some("browser-tree" | "browser-text") => payload
                    .as_object()
                    .and_then(Self::browser_snapshot_object)
                    .is_some_and(|snapshot| {
                        snapshot
                            .get("tree")
                            .or_else(|| snapshot.get("text"))
                            .is_some_and(includes)
                    }),
                Some("web-batch-pages") => payload["results"].as_array().is_some_and(|results| {
                    results
                        .iter()
                        .any(|result| includes(&result["page"]["markdown"]))
                }),
                _ => false,
            }) {
                return;
            }
            // Resource API results already carry the vendor JSON. Their
            // clipped JSON preview cannot be parsed and redacted as a document.
            if payload.get("response").is_some()
                && payload.get("receipt_path").is_some()
                && text.starts_with(['{', '['])
                && text.ends_with("\n…[truncated]")
            {
                return;
            }
        }
        let preview = Self::bounded_human_text(text);
        let contains_text = |value: &str| value.contains(text) || value.contains(preview.as_str());
        if blocks.iter().any(|block| match block {
            ViewBlock::Text { text: value, .. }
            | ViewBlock::Markdown { text: value, .. }
            | ViewBlock::Log { text: value, .. }
            | ViewBlock::Diff { diff: value, .. } => contains_text(value),
            ViewBlock::Command { stdout, stderr, .. } => {
                contains_text(stdout) || contains_text(stderr)
            }
            _ => false,
        }) {
            return;
        }
        blocks.push(Self::markdown_block("output-text", preview));
    }

    fn object_text(object: &serde_json::Map<String, Value>, key: &str) -> String {
        object
            .get(key)
            .filter(|value| !value.is_null())
            .map(Self::generic_field_value)
            .unwrap_or_default()
    }

    fn object_string(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }

    fn object_count(object: &serde_json::Map<String, Value>, key: &str) -> usize {
        object
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default()
    }

    fn object_array<'a>(
        object: &'a serde_json::Map<String, Value>,
        key: &str,
    ) -> Option<&'a Vec<Value>> {
        object.get(key).and_then(Value::as_array)
    }

    fn body_range_fields(object: &serde_json::Map<String, Value>) -> [(&'static str, String); 4] {
        let range = object
            .get("body_range")
            .and_then(Value::as_object)
            .unwrap_or(object);
        [
            ("Page offset", Self::object_text(range, "offset")),
            (
                "Characters in this page",
                Self::object_text(range, "returned_chars"),
            ),
            (
                "Available characters",
                Self::object_text(range, "total_chars"),
            ),
            ("Next page offset", Self::object_text(range, "next_offset")),
        ]
    }

    fn scalar_table(
        id: impl Into<String>,
        title: &str,
        values: &[Value],
        columns: &[(&str, &str)],
    ) -> Option<ViewBlock> {
        if values.is_empty() {
            return None;
        }

        // Plugin envelopes are open-ended. When a backend returns a compact
        // scalar list instead of records, keep every item visible as a
        // bounded Markdown list rather than silently producing an empty
        // table. The same path also handles mixed object/scalar arrays.
        if values.iter().any(|value| !value.is_object()) {
            let lines = values
                .iter()
                .take(Self::GENERIC_MAX_ROWS)
                .map(Self::generic_field_value)
                .map(|value| format!("- {value}"))
                .collect::<Vec<_>>();
            let suffix = (values.len() > Self::GENERIC_MAX_ROWS).then(|| {
                format!(
                    "\n\n_Showing the first {} of {} items._",
                    Self::GENERIC_MAX_ROWS,
                    values.len()
                )
            });
            return Some(Self::markdown_block(
                id,
                format!(
                    "### {title}\n{}{}",
                    lines.join("\n"),
                    suffix.unwrap_or_default()
                ),
            ));
        }

        let rows = values
            .iter()
            .filter_map(Value::as_object)
            .map(|object| {
                columns
                    .iter()
                    .map(|(key, _)| {
                        object
                            .get(*key)
                            .map(Self::bounded_generic_value)
                            .unwrap_or(Value::Null)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        Self::table_block(id, columns.iter().map(|(_, label)| *label).collect(), rows).or_else(
            || {
                Some(Self::markdown_block(
                    format!("{}-empty", title.to_ascii_lowercase().replace(' ', "-")),
                    format!(
                        "### {title}\n{}",
                        values
                            .iter()
                            .take(Self::GENERIC_MAX_ROWS)
                            .map(Self::generic_field_value)
                            .map(|value| format!("- {value}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ),
                ))
            },
        )
    }

    fn grep_rows(results: &[String]) -> Vec<Vec<Value>> {
        results
            .iter()
            .map(|result| {
                // The grep executor emits `path:line: text`. Accept the
                // optional `path:line:column: text` form as well, while
                // retaining the complete record when a future backend uses a
                // different diagnostic format.
                let parts = result.splitn(4, ':').collect::<Vec<_>>();
                if parts.len() >= 3 && parts[1].trim().parse::<u64>().is_ok() {
                    let (column, text) =
                        if parts.len() == 4 && parts[2].trim().parse::<u64>().is_ok() {
                            (Value::String(parts[2].trim().to_owned()), parts[3].trim())
                        } else {
                            (Value::Null, parts[2].trim())
                        };
                    vec![
                        Value::String(parts[0].trim().to_owned()),
                        Value::String(parts[1].trim().to_owned()),
                        column,
                        Value::String(Self::bounded_generic_text(text)),
                    ]
                } else {
                    vec![
                        Value::String(Self::bounded_generic_text(result)),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                    ]
                }
            })
            .collect()
    }

    fn diagnostic_rows(values: &[Value]) -> Vec<Vec<Value>> {
        values.iter().map(Self::diagnostic_row).collect()
    }

    fn diagnostic_row(value: &Value) -> Vec<Value> {
        let (location, severity, message) = match value {
            Value::String(text) => Self::parse_diagnostic_text(text),
            Value::Object(object) => Self::diagnostic_object_parts(object),
            other => (
                String::new(),
                String::new(),
                Self::generic_field_value(other),
            ),
        };
        vec![
            Value::String(if location.is_empty() {
                "—".to_owned()
            } else {
                Self::bounded_generic_text(location.as_str())
            }),
            Value::String(if severity.is_empty() {
                "—".to_owned()
            } else {
                Self::bounded_generic_text(severity.as_str())
            }),
            Value::String(if message.is_empty() {
                "—".to_owned()
            } else {
                Self::bounded_generic_text(message.as_str())
            }),
        ]
    }

    fn diagnostic_object_parts(
        object: &serde_json::Map<String, Value>,
    ) -> (String, String, String) {
        let mut location = object
            .get("location")
            .or_else(|| object.get("path"))
            .or_else(|| object.get("file"))
            .or_else(|| object.get("file_path"))
            .or_else(|| object.get("uri"))
            .map(Self::diagnostic_location_value)
            .unwrap_or_default();

        let mut line = object
            .get("line")
            .or_else(|| object.get("line_number"))
            .and_then(Self::diagnostic_number);
        let mut column = object
            .get("column")
            .or_else(|| object.get("character"))
            .and_then(Self::diagnostic_number);

        if let Some(range) = object.get("range").and_then(Value::as_object)
            && let Some(start) = range.get("start").and_then(Value::as_object)
        {
            line = line.or_else(|| {
                start
                    .get("line")
                    .and_then(Self::diagnostic_number)
                    .map(|value| value.saturating_add(1))
            });
            column = column.or_else(|| {
                start
                    .get("character")
                    .or_else(|| start.get("column"))
                    .and_then(Self::diagnostic_number)
                    .map(|value| value.saturating_add(1))
            });
        }

        if location.is_empty() {
            location = match (line, column) {
                (Some(line), Some(column)) => format!("line {line}:{column}"),
                (Some(line), None) => format!("line {line}"),
                _ => String::new(),
            };
        }

        if !location.is_empty() {
            if let Some(line) = line
                && !location
                    .rsplit_once(':')
                    .and_then(|(_, value)| value.parse::<u64>().ok())
                    .is_some_and(|value| value == line)
            {
                location.push(':');
                location.push_str(line.to_string().as_str());
            }
            if let Some(column) = column
                && !location.ends_with(format!(":{column}").as_str())
            {
                location.push(':');
                location.push_str(column.to_string().as_str());
            }
        }

        let severity = object
            .get("severity")
            .or_else(|| object.get("level"))
            .or_else(|| object.get("kind"))
            .map(Self::diagnostic_severity_value)
            .unwrap_or_default();
        let message = object
            .get("message")
            .or_else(|| object.get("text"))
            .or_else(|| object.get("description"))
            .map(Self::diagnostic_text_value)
            .unwrap_or_default();
        (location, severity, message)
    }

    fn diagnostic_location_value(value: &Value) -> String {
        match value {
            Value::String(value) => value.trim().to_owned(),
            Value::Object(object) => {
                let path = object
                    .get("path")
                    .or_else(|| object.get("file"))
                    .or_else(|| object.get("file_path"))
                    .or_else(|| object.get("uri"))
                    .map(Self::diagnostic_text_value)
                    .unwrap_or_default();
                let line = object.get("line").and_then(Self::diagnostic_number);
                let column = object
                    .get("column")
                    .or_else(|| object.get("character"))
                    .and_then(Self::diagnostic_number);
                if path.is_empty() {
                    Self::generic_field_value(value)
                } else {
                    match (line, column) {
                        (Some(line), Some(column)) => format!("{path}:{line}:{column}"),
                        (Some(line), None) => format!("{path}:{line}"),
                        _ => path,
                    }
                }
            }
            _ => Self::diagnostic_text_value(value),
        }
    }

    fn diagnostic_text_value(value: &Value) -> String {
        match value {
            Value::String(value) => value.trim().to_owned(),
            _ => Self::generic_field_value(value),
        }
    }

    fn diagnostic_number(value: &Value) -> Option<u64> {
        value
            .as_u64()
            .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
            .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
    }

    fn diagnostic_severity_value(value: &Value) -> String {
        let severity = Self::diagnostic_text_value(value).to_ascii_lowercase();
        match severity.as_str() {
            "1" => "error".to_owned(),
            "2" => "warning".to_owned(),
            "3" => "info".to_owned(),
            "4" => "hint".to_owned(),
            _ => severity,
        }
    }

    fn parse_diagnostic_text(text: &str) -> (String, String, String) {
        let text = text.trim();
        if text.is_empty() {
            return (String::new(), String::new(), String::new());
        }

        let mut location_end = None;
        for (index, character) in text.char_indices() {
            if character != ':' {
                continue;
            }
            let after = &text[index + character.len_utf8()..];
            let line_digits = after
                .char_indices()
                .take_while(|(_, character)| character.is_ascii_digit())
                .map(|(index, character)| index + character.len_utf8())
                .last()
                .unwrap_or_default();
            if line_digits == 0 {
                continue;
            }
            let mut end = index + character.len_utf8() + line_digits;
            let rest = &text[end..];
            if let Some(column_start) = rest.strip_prefix(':') {
                let column_digits = column_start
                    .char_indices()
                    .take_while(|(_, character)| character.is_ascii_digit())
                    .map(|(index, character)| index + character.len_utf8())
                    .last()
                    .unwrap_or_default();
                if column_digits > 0 {
                    end += 1 + column_digits;
                }
            }
            let remainder = &text[end..];
            if remainder.is_empty()
                || remainder
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_whitespace() || character == ':')
            {
                location_end = Some(end);
                break;
            }
        }

        let (location, remainder) = location_end
            .map(|end| (text[..end].trim().to_owned(), text[end..].trim()))
            .unwrap_or_else(|| (String::new(), text));
        let remainder = remainder.trim_start_matches([':', ' ']).trim();
        let mut words = remainder.splitn(2, |character: char| {
            character.is_whitespace() || character == ':'
        });
        let first = words.next().unwrap_or_default().trim();
        let severity_token = first.trim_matches(['[', ']']).trim();
        let severity = Self::diagnostic_severity_value(&Value::String(severity_token.to_owned()));
        let known_severity = matches!(
            severity.as_str(),
            "error" | "warning" | "warn" | "info" | "information" | "hint" | "note"
        );
        if known_severity {
            let message = words
                .next()
                .unwrap_or_default()
                .trim_start_matches(':')
                .trim()
                .to_owned();
            return (location, severity, message);
        }
        (location, String::new(), remainder.to_owned())
    }

    fn mcp_content_text(value: &Value) -> String {
        match value {
            Value::String(text) => Self::bounded_generic_text(text),
            Value::Object(object) => ["text", "markdown", "content", "value"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(Self::bounded_generic_text)
                .unwrap_or_else(|| Self::bounded_generic_text(&Self::display_value(value))),
            value => Self::bounded_generic_text(&Self::display_value(value)),
        }
    }

    fn mcp_readable_content(id: &str, values: &[Value]) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        for (index, value) in values.iter().enumerate() {
            let value = value.get("resource").unwrap_or(value);
            let Some(object) = value.as_object() else {
                blocks.push(Self::markdown_block(
                    format!("{id}-{index}"),
                    Self::mcp_content_text(value),
                ));
                continue;
            };
            let mime = object
                .get("mime_type")
                .or_else(|| object.get("mimeType"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let uri = Self::object_text(object, "uri");
            let text = object.get("text").and_then(Value::as_str).unwrap_or("");
            if !text.is_empty() {
                let language = match mime {
                    "application/json" => Some("json"),
                    "text/javascript" | "application/javascript" => Some("javascript"),
                    "text/x-python" => Some("python"),
                    "text/plain" => Some("text"),
                    _ => None,
                };
                if let Some(language) = language {
                    blocks.push(Self::markdown_code_block(
                        format!("{id}-{index}"),
                        if uri.is_empty() { "Content" } else { &uri },
                        text,
                        Some(language),
                    ));
                } else {
                    if !uri.is_empty() {
                        blocks.push(Self::markdown_block(
                            format!("{id}-uri-{index}"),
                            Self::inline_code(&uri),
                        ));
                    }
                    blocks.push(Self::markdown_block(
                        format!("{id}-{index}"),
                        Self::bounded_human_text(text),
                    ));
                }
            } else {
                let fields = [
                    ("Type", Self::object_text(object, "type")),
                    ("URI", uri),
                    ("Media type", mime.to_owned()),
                ];
                blocks.push(Self::details_block(
                    format!("{id}-{index}"),
                    "Resource",
                    &fields,
                ));
            }
        }
        if values.is_empty() {
            blocks.push(Self::markdown_block(id, "No content returned."));
        }
        blocks
    }

    fn provider_operation_label(tool_name: &str) -> &'static str {
        agena_tool::provider_tools::cloud_tool(tool_name)
            .map(|tool| tool.title)
            .unwrap_or("Provider operation")
    }

    fn empty_state_block(tool_name: &str) -> ViewBlock {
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

    fn provider_call_value(call: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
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

    fn provider_call_action(call: &serde_json::Map<String, Value>) -> String {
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

    fn provider_call_target(call: &serde_json::Map<String, Value>) -> String {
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

    fn provider_call_rows(calls: &[Value]) -> Vec<Vec<Value>> {
        calls
            .iter()
            .filter_map(Value::as_object)
            .map(|call| {
                vec![
                    Value::String(Self::provider_call_value(call, &["type"])),
                    Value::String(Self::provider_call_action(call)),
                    Value::String(Self::provider_call_value(
                        call,
                        &["id", "call_id", "callId"],
                    )),
                    Value::String(Self::provider_call_value(call, &["status", "state"])),
                    Value::String(Self::provider_call_value(
                        call,
                        &["server_label", "server", "server_name", "mcp_server_name"],
                    )),
                ]
            })
            .collect()
    }

    fn provider_call_operation_blocks(key: &str, calls: &[Value]) -> Vec<ViewBlock> {
        calls
            .iter()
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

    fn provider_count_value(object: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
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
        let mut text_parts = Vec::new();
        let mut structured = Vec::new();
        let mut collect = |value: &Value| match value {
            Value::String(text) if !text.trim().is_empty() => {
                text_parts.push(Self::bounded_human_text(text));
            }
            Value::Object(object) => {
                let text = ["text", "content", "markdown"]
                    .iter()
                    .find_map(|key| object.get(*key).and_then(Value::as_str))
                    .filter(|text| !text.trim().is_empty());
                if let Some(text) = text {
                    text_parts.push(Self::bounded_human_text(text));
                } else {
                    structured.push(value.clone());
                }
            }
            _ => structured.push(value.clone()),
        };

        match value {
            Value::Array(values) => values.iter().for_each(&mut collect),
            value => collect(value),
        }

        let mut blocks = Vec::new();
        if !text_parts.is_empty() {
            blocks.push(Self::markdown_block(
                id,
                format!("### {title}\n{}", text_parts.join("\n\n")),
            ));
        }
        if !structured.is_empty() {
            blocks.extend(Self::generic_value_blocks(
                &format!("{id}-data"),
                "Other content",
                &Value::Array(structured),
            ));
        }
        if blocks.is_empty() {
            blocks.extend(Self::generic_value_blocks(id, title, value));
        }
        blocks
    }

    fn provider_has_pending_calls(object: &serde_json::Map<String, Value>) -> bool {
        object
            .get("pending_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            || object.get("continuation_required").and_then(Value::as_bool) == Some(true)
    }

    fn specific_provider_operation_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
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
                let command = {
                    let value = Self::object_text(object, "command");
                    if value == pending_command {
                        String::new()
                    } else {
                        value
                    }
                };
                let fields = [
                    ("Command", command),
                    ("Status", Self::object_text(object, "status")),
                    ("Exit code", Self::object_text(object, "exit_code")),
                    ("Output", Self::object_text(object, "output")),
                    (
                        "Pending calls",
                        Self::provider_count_value(object, &["pending_calls"]),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("provider-shell", "Shell result", &fields)
                {
                    blocks.push(block);
                }
            }
            "claude.advisor" => {
                if let Some(error) = object.get("error") {
                    blocks.extend(Self::generic_value_blocks(
                        "provider-advisor-error",
                        "Advisor error",
                        error,
                    ));
                } else {
                    blocks.push(Self::markdown_block(
                        "provider-advisor",
                        "### Advisor\nResponse received.",
                    ));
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

    fn specific_provider_blocks(
        tool_name: &str,
        object: &serde_json::Map<String, Value>,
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
        let status_is_failure = object
            .get("status")
            .or_else(|| object.get("state"))
            .and_then(Value::as_str)
            .is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "failed" | "error" | "cancelled" | "timed_out" | "timed out"
                )
            });
        let mut fields = Vec::new();
        for (key, label) in [
            ("operation", "Operation"),
            ("provider", "Provider"),
            ("status", "Status"),
            ("model", "Model"),
            ("continuation_required", "Continuation required"),
        ] {
            if (key == "provider" && cloud.is_some())
                || (key == "status" && operation_has_status && !status_is_failure)
            {
                continue;
            }
            let value = Self::object_text(object, key);
            if !value.is_empty() && !(key == "continuation_required" && value == "false") {
                fields.push((label, value));
            }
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
            if let Some(text) = object
                .get("text")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                blocks.push(Self::markdown_block(
                    "provider-media-analysis",
                    format!("### Analysis\n{text}"),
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
            if !calls.is_empty() && !Self::provider_call_rows(calls).is_empty() {
                blocks.extend(Self::provider_call_operation_blocks(tool_name, calls));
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
        if let Some(error) = object.get("error") {
            blocks.extend(Self::generic_value_blocks(
                "provider-error",
                "Provider error",
                error,
            ));
        }
        blocks
    }

    fn string_list_block(
        id: impl Into<String>,
        title: &str,
        values: Option<&Vec<Value>>,
        empty: &str,
    ) -> ViewBlock {
        let values = values
            .map(|values| {
                values
                    .iter()
                    .map(Self::generic_field_value)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if values.is_empty() {
            return Self::markdown_block(id, format!("### {title}\n{empty}"));
        }
        let mut lines = vec![format!("### {title}")];
        lines.extend(values.into_iter().map(|value| format!("- `{value}`")));
        Self::markdown_block(id, lines.join("\n"))
    }

    fn lsp_count_status(
        id: &str,
        label: &str,
        shown: usize,
        total: usize,
        truncated: bool,
    ) -> Option<ViewBlock> {
        (truncated || shown < total).then(|| {
            let total = total.max(shown);
            Self::markdown_block(
                format!("{id}-status"),
                format!("{label} truncated. Showing {shown} of {total}."),
            )
        })
    }

    fn lsp_location_blocks(
        key: &str,
        locations: Vec<String>,
        total: usize,
        truncated: bool,
    ) -> Vec<ViewBlock> {
        let (id, title, empty) = match key {
            "lsp.definition" => ("definitions", "Definitions", "No definitions found."),
            "lsp.implementation" => (
                "implementations",
                "Implementations",
                "No implementations found.",
            ),
            _ => ("references", "References", "No references found."),
        };
        let status = Self::lsp_count_status(id, title, locations.len(), total, truncated);
        let locations = locations
            .iter()
            .map(|location| Self::inline_code(location))
            .collect::<Vec<_>>();
        let mut blocks = Vec::new();
        if let Some(block) = Self::list_block(id, title, &locations) {
            blocks.push(block);
        } else if status.is_none() {
            blocks.push(Self::markdown_block(id, empty));
        }
        blocks.extend(status);
        blocks
    }

    fn lsp_diagnostic_blocks(
        id: &str,
        entries: &[Value],
        state: &str,
        total: usize,
        truncated: bool,
    ) -> Vec<ViewBlock> {
        let status = Self::lsp_count_status(id, "Diagnostics", entries.len(), total, truncated);
        let mut blocks = Vec::new();
        if let Some(table) = Self::table_block(
            id,
            vec!["Location", "Severity", "Message"],
            Self::diagnostic_rows(entries),
        ) {
            blocks.push(table);
        } else if status.is_none() {
            let text = if state == "current" {
                "### Diagnostics\nNo diagnostics for the synchronized version."
            } else {
                "### Diagnostics\nCurrent-version diagnostics are not confirmed; do not infer clean code."
            };
            blocks.push(Self::markdown_block(id, text));
        }
        blocks.extend(status);
        blocks
    }

    fn specific_lsp_blocks(key: &str, object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "lsp.start" => blocks.extend(Self::details_block_if_nonempty(
                "lsp-start",
                "Language server running",
                &[
                    ("Server", Self::object_text(object, "server")),
                    ("Root", Self::object_text(object, "root")),
                ],
            )),
            "lsp.stop" => blocks.extend(Self::details_block_if_nonempty(
                "lsp-stop",
                "Language servers stopped",
                &[
                    ("Server", Self::object_text(object, "server")),
                    (
                        "Instances stopped",
                        Self::object_text(object, "stopped_instances"),
                    ),
                ],
            )),
            "lsp.servers" => {
                if let Some(servers) = Self::object_array(object, "servers")
                    && let Some(table) = Self::scalar_table(
                        "lsp-servers",
                        "Configured language servers",
                        servers,
                        &[
                            ("name", "Server"),
                            ("command", "Command"),
                            ("args", "Arguments"),
                            ("file_extensions", "File extensions"),
                            ("command_available", "Executable found"),
                            ("executable", "Executable path"),
                            ("running_roots", "Running project roots"),
                        ],
                    )
                {
                    blocks.push(table);
                } else {
                    blocks.push(Self::markdown_block(
                        "lsp-servers",
                        "### Configured language servers\nNo language servers configured.",
                    ));
                }
            }
            "lsp.definition" | "lsp.references" | "lsp.implementation" => {
                let locations = Self::object_array(object, "locations")
                    .into_iter()
                    .flatten()
                    .map(|location| {
                        location
                            .as_str()
                            .map_or_else(|| Self::generic_field_value(location), str::to_owned)
                    })
                    .collect();
                blocks.extend(Self::lsp_location_blocks(
                    key,
                    locations,
                    Self::object_count(object, "total_locations"),
                    object.get("truncated").and_then(Value::as_bool) == Some(true),
                ));
            }
            "lsp.symbols" => {
                if let Some(symbols) = Self::object_array(object, "symbols")
                    && let Some(table) = Self::scalar_table(
                        "lsp-symbols",
                        "Symbols",
                        symbols,
                        &[
                            ("name", "Name"),
                            ("path", "File"),
                            ("container", "Container"),
                        ],
                    )
                {
                    blocks.push(table);
                } else {
                    blocks.push(Self::markdown_block("lsp-symbols", "No symbols found."));
                }
            }
            "lsp.diagnostics_many" => {
                if let Some(files) = Self::object_array(object, "files")
                    && let Some(table) = Self::scalar_table(
                        "lsp-diagnostics-many",
                        "File diagnostics",
                        files,
                        &[
                            ("file", "File"),
                            ("state", "State"),
                            ("total_diagnostics", "Diagnostics"),
                            ("truncated", "Truncated"),
                            ("error", "Issue"),
                        ],
                    )
                {
                    blocks.push(table);
                }
            }
            "lsp.hover" => {
                if let Some(contents) = object.get("contents") {
                    if let Some(text) = contents.as_str().filter(|text| !text.trim().is_empty()) {
                        blocks.push(Self::markdown_block(
                            "lsp-hover",
                            format!("### Hover information\n{}", Self::bounded_human_text(text)),
                        ));
                    } else if !contents.is_null() {
                        blocks.extend(Self::generic_value_blocks(
                            "lsp-hover",
                            "Hover information",
                            contents,
                        ));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "lsp-hover",
                        "### Hover information\nNo hover information.",
                    ));
                }
                if object.get("truncated").and_then(Value::as_bool) == Some(true) {
                    blocks.push(Self::markdown_block(
                        "lsp-hover-status",
                        "Hover information truncated.",
                    ));
                }
            }
            "lsp.diagnostics" => {
                let state = object
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let entries = Self::object_array(object, "entries").map_or(&[][..], Vec::as_slice);
                blocks.extend(Self::lsp_diagnostic_blocks(
                    "lsp-diagnostics",
                    entries,
                    state,
                    Self::object_count(object, "total_diagnostics"),
                    object.get("truncated").and_then(Value::as_bool) == Some(true),
                ));
            }
            _ => {}
        }
        blocks
    }

    fn specific_interaction_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "interaction.ask" | "ask_user" => {
                let answers = object.get("answers").and_then(Value::as_object);
                if let Some(questions) = Self::object_array(object, "questions") {
                    let rows = questions
                        .iter()
                        .enumerate()
                        .filter_map(|(index, question)| {
                            let question = question.as_object()?;
                            let prompt = question
                                .get("question")
                                .or_else(|| question.get("text"))
                                .map(Self::generic_field_value)
                                .unwrap_or_else(|| format!("Question {}", index + 1));
                            let answer = answers
                                .and_then(|answers| answers.get(index.to_string().as_str()))
                                .map(Self::generic_field_value)
                                .unwrap_or_else(|| "—".to_owned());
                            Some(vec![Value::String(prompt), Value::String(answer)])
                        })
                        .collect::<Vec<_>>();
                    if let Some(table) =
                        Self::table_block("interaction-answers", vec!["Question", "Answer"], rows)
                    {
                        blocks.push(table);
                    }
                } else if let Some(answers) = answers {
                    let rows = answers
                        .iter()
                        .map(|(question, answer)| {
                            vec![
                                Value::String(question.clone()),
                                Value::String(Self::generic_field_value(answer)),
                            ]
                        })
                        .collect::<Vec<_>>();
                    if let Some(table) =
                        Self::table_block("interaction-answers", vec!["Question", "Answer"], rows)
                    {
                        blocks.push(table);
                    }
                }
                if let Some(block) = Self::details_block_if_nonempty(
                    "interaction-status",
                    "User input",
                    &[
                        ("Timed out", Self::object_text(object, "timed_out")),
                        ("Auto resolved", Self::object_text(object, "auto_resolved")),
                    ],
                ) {
                    blocks.push(block);
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "interaction-answers",
                        "### Answers\nNo answers were recorded.",
                    ));
                }
            }
            "interaction.notify" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "notification-meta",
                    "Notification",
                    &[
                        ("Title", Self::object_text(object, "title")),
                        ("Level", Self::object_text(object, "level")),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(body) = Self::object_string(object, "body_markdown") {
                    blocks.push(Self::markdown_block("notification-body", body));
                } else if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "notification-body",
                        "### Notification\nNo notification body.",
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn specific_web_blocks(key: &str, object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "web.search" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-search-meta",
                    "Web search",
                    &[
                        ("Query", Self::object_text(object, "query")),
                        ("Engine", Self::object_text(object, "engine")),
                        ("Tried", Self::object_text(object, "attempted_engines")),
                        ("Partial", Self::object_text(object, "partial")),
                        ("Truncated", Self::object_text(object, "truncated")),
                        (
                            "Effective limit",
                            Self::object_text(object, "effective_limit"),
                        ),
                        ("Warnings", Self::object_text(object, "warnings")),
                        ("Engine errors", Self::object_text(object, "engine_errors")),
                        ("Usage", Self::object_text(object, "usage")),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(results) = Self::object_array(object, "results") {
                    if results.is_empty() {
                        blocks.push(Self::markdown_block(
                            "web-search-results",
                            "### Search results\nNo web search results.",
                        ));
                    } else if let Some(table) = Self::scalar_table(
                        "web-search-results",
                        "Search results",
                        results,
                        &[
                            ("title", "Title"),
                            ("url", "URL"),
                            ("description", "Description"),
                            ("source", "Source"),
                            ("engine", "Engine"),
                        ],
                    ) {
                        blocks.push(table);
                    }
                }
            }
            "web.fetch" | "web.read" => {
                let mut fields = vec![
                    ("Title", Self::object_text(object, "title")),
                    ("URL", Self::object_text(object, "url")),
                    ("Final URL", Self::object_text(object, "final_url")),
                    ("Canonical URL", Self::object_text(object, "canonical_url")),
                    ("HTTP status", Self::object_text(object, "status")),
                    ("Content", Self::object_text(object, "content_status")),
                    ("Page ID", Self::object_text(object, "page_id")),
                    ("Content type", Self::object_text(object, "content_type")),
                    ("Rendered", Self::object_text(object, "rendered")),
                    ("Source truncated", Self::object_text(object, "truncated")),
                ];
                fields.extend(Self::body_range_fields(object));
                if let Some(block) =
                    Self::details_block_if_nonempty("web-fetch-meta", "Fetched page", &fields)
                {
                    blocks.push(block);
                }
                if let Some(markdown) = object.get("markdown").and_then(Value::as_str)
                    && !markdown.trim().is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "web-fetch-content",
                        Self::bounded_human_text(markdown),
                    ));
                }
                if let Some(links) = object.get("links").and_then(Value::as_array) {
                    let links = links
                        .iter()
                        .filter_map(Value::as_str)
                        .map(Self::inline_code)
                        .collect::<Vec<_>>();
                    blocks.push(
                        Self::list_block("web-fetch-links", "Links", &links).unwrap_or_else(|| {
                            Self::markdown_block("web-fetch-links", "### Links\nNo links found.")
                        }),
                    );
                }
                if let Some(warnings) = object.get("warnings").and_then(Value::as_array) {
                    blocks.push(Self::string_list_block(
                        "web-fetch-warnings",
                        "Page notes",
                        Some(warnings),
                        "No page notes.",
                    ));
                }
                if let Some(excerpts) = object.get("focus_excerpts").and_then(Value::as_array) {
                    let excerpts = excerpts
                        .iter()
                        .filter_map(Value::as_str)
                        .map(Self::bounded_human_text)
                        .collect::<Vec<_>>();
                    if let Some(block) =
                        Self::list_block("web-fetch-excerpts", "Focused excerpts", &excerpts)
                    {
                        blocks.push(block);
                    }
                }
            }
            "web.fetch_many" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-batch-summary",
                    "Read pages",
                    &[
                        ("Pages", Self::object_text(object, "unique_url_count")),
                        ("Readable", Self::object_text(object, "usable_count")),
                        ("Partial", Self::object_text(object, "partial")),
                    ],
                ) {
                    blocks.push(block);
                }
                let results = Self::object_array(object, "results").map_or(&[][..], Vec::as_slice);
                let rows: Vec<Value> = results
                    .iter()
                    .map(|result| {
                        let page = &result["page"];
                        let range = page.get("body_range").unwrap_or(page);
                        json!({
                            "url": result["url"], "title": page["title"], "status": page["status"],
                            "content": page["content_status"], "usable": result["usable"],
                            "page_id": page["page_id"], "next_offset": range["next_offset"],
                            "truncated": page["truncated"], "error": result["error"]
                        })
                    })
                    .collect();
                if let Some(table) = Self::scalar_table(
                    "web-batch-pages",
                    "Pages",
                    &rows,
                    &[
                        ("title", "Title"),
                        ("url", "URL"),
                        ("status", "HTTP"),
                        ("content", "Content"),
                        ("usable", "Readable"),
                        ("page_id", "Page ID"),
                        ("next_offset", "Next page offset"),
                        ("truncated", "Source truncated"),
                        ("error", "Error"),
                    ],
                ) {
                    blocks.push(table);
                }
                for (index, result) in results.iter().enumerate() {
                    if let Some(markdown) = result["page"]["markdown"].as_str()
                        && !markdown.trim().is_empty()
                    {
                        blocks.push(Self::markdown_block(
                            format!("web-batch-content-{index}"),
                            Self::bounded_human_text(markdown),
                        ));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "web-batch-pages",
                        "No pages returned.",
                    ));
                }
            }
            "web.query" => {
                let results = Self::object_array(object, "results")
                    .cloned()
                    .unwrap_or_default();
                let rows: Vec<Value> = results.iter().map(|result| serde_json::json!({
                    "title":result["hit"]["title"], "url":result["hit"]["url"], "preview":result["hit"]["preview"], "fetched_at":result["fetched_at"]
                })).collect();
                if let Some(table) = Self::scalar_table(
                    "web-query-results",
                    "Stored page matches",
                    &rows,
                    &[
                        ("title", "Title"),
                        ("url", "URL"),
                        ("preview", "Passage"),
                        ("fetched_at", "Fetched"),
                    ],
                ) {
                    blocks.push(table);
                }
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-query-summary",
                    "Local crawl index",
                    &[("Omitted", Self::object_text(object, "omitted_count"))],
                ) {
                    blocks.push(block);
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "web-query-results",
                        "No matching stored pages.",
                    ));
                }
            }
            "web.crawl" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-crawl-summary",
                    "Crawl run",
                    &[
                        ("Start URL", Self::object_text(object, "start_url")),
                        ("Engine", Self::object_text(object, "engine")),
                        ("Rendered", Self::object_text(object, "rendered")),
                        ("Indexed", Self::object_text(object, "stored_count")),
                        ("Cached", Self::object_text(object, "cached_count")),
                        ("Concurrency", Self::object_text(object, "concurrency")),
                        (
                            "Exact duplicates",
                            Self::object_text(object, "duplicate_count"),
                        ),
                        (
                            "Near duplicates",
                            Self::object_text(object, "near_duplicate_count"),
                        ),
                        ("Failures", Self::object_text(object, "failure_count")),
                        (
                            "Total cached documents",
                            Self::object_text(object, "total_documents"),
                        ),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(documents) = Self::object_array(object, "documents") {
                    if let Some(table) = Self::scalar_table(
                        "web-crawl-documents",
                        "Indexed pages",
                        documents,
                        &[
                            ("title", "Title"),
                            ("url", "URL"),
                            ("depth", "Depth"),
                            ("chunk_count", "Chunks"),
                            ("fetched_at", "Fetched"),
                        ],
                    ) {
                        blocks.push(table);
                    } else if documents.is_empty() {
                        blocks.push(Self::markdown_block(
                            "web-crawl-documents",
                            "### Indexed pages\nNo pages indexed.",
                        ));
                    }
                }
                if let Some(failures) = Self::object_array(object, "failures")
                    && !failures.is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "web-crawl-failures",
                        format!(
                            "### Crawl failures\n{}",
                            failures
                                .iter()
                                .map(Self::readable_problem)
                                .map(|value| format!("- {value}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                    ));
                }
                if let Some(errors) = Self::object_array(object, "page_errors")
                    && let Some(table) = Self::scalar_table(
                        "web-crawl-page-errors",
                        "Pages needing attention",
                        errors,
                        &[
                            ("url", "URL"),
                            ("reason", "Reason"),
                            ("status", "HTTP"),
                            ("content_status", "Content"),
                        ],
                    )
                {
                    blocks.push(table);
                }
            }
            _ => {}
        }
        blocks
    }

    fn parse_discovery_tool_line(line: &str) -> Option<Vec<Value>> {
        let mut rest = line.trim().strip_prefix("- ")?.trim();
        let name_end = rest.find(char::is_whitespace)?;
        let name = rest[..name_end].to_owned();
        rest = rest[name_end..].trim_start();
        let tags_end = rest.strip_prefix('[')?.find(']')?;
        let tags = rest[1..=tags_end].to_owned();
        rest = rest[tags_end + 2..].trim_start();
        let mut plugin = String::new();
        if rest.starts_with('(')
            && let Some(end) = rest.find(')')
        {
            plugin = rest[1..end].to_owned();
            rest = rest[end + 1..].trim_start();
        }
        let summary = rest
            .strip_prefix(':')
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        Some(vec![
            Value::String(name),
            Value::String(tags),
            Value::String(plugin),
            Value::String(summary),
        ])
    }

    fn parse_discovery_plugin_line(line: &str) -> Option<Vec<Value>> {
        let mut rest = line.trim().strip_prefix("- ")?.trim();
        let name_end = rest.find(char::is_whitespace)?;
        let name = rest[..name_end].to_owned();
        rest = rest[name_end..].trim_start();
        let tags_end = rest.strip_prefix('[')?.find(']')?;
        let tags = rest[1..=tags_end].to_owned();
        rest = rest[tags_end + 2..].trim_start();
        let mut version = String::new();
        if rest.starts_with('(')
            && let Some(end) = rest.find(')')
        {
            version = rest[1..end]
                .strip_prefix('v')
                .unwrap_or(&rest[1..end])
                .to_owned();
            rest = rest[end + 1..].trim_start();
        }
        let (summary, tools) = if let Some(summary) = rest.strip_prefix(':') {
            let summary = summary.trim();
            if let Some((summary, tools)) = summary.split_once(" · tools:") {
                (summary.trim().to_owned(), tools.trim().to_owned())
            } else {
                (summary.to_owned(), String::new())
            }
        } else {
            (String::new(), String::new())
        };
        Some(vec![
            Value::String(name),
            Value::String(version),
            Value::String(tags),
            Value::String(tools),
            Value::String(summary),
        ])
    }

    fn specific_discovery_text_blocks(tool_name: &str, text: &str) -> Vec<ViewBlock> {
        let text = text.trim();
        if text.is_empty() {
            return Vec::new();
        }
        let key = agena_tool::normalized_tool_identity(tool_name);
        let is_tools_api = key.starts_with("tools.")
            || key.starts_with("tools_")
            || key.starts_with("plugins.")
            || key.starts_with("plugins_");
        if !is_tools_api {
            return Vec::new();
        }
        if key == "tools.help" || key == "tools_help" {
            return vec![Self::markdown_block("discovery-help", text.to_owned())];
        }
        let is_plugins = key.contains("plugins");
        let is_tags = key.ends_with("tags") || key.ends_with("_tags");
        let mut rows = Vec::new();
        let mut unparsed = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with("- ") {
                continue;
            }
            let row = if is_tags {
                line.strip_prefix("- ")
                    .and_then(|value| value.split_once(':'))
                    .map(|(tag, count)| {
                        vec![
                            Value::String(tag.trim().to_owned()),
                            Value::String(count.trim().to_owned()),
                        ]
                    })
            } else if is_plugins {
                Self::parse_discovery_plugin_line(line)
            } else {
                Self::parse_discovery_tool_line(line)
            };
            if let Some(row) = row {
                rows.push(row);
            } else {
                unparsed.push(line.to_owned());
            }
        }

        let mut blocks = Vec::new();
        if let Some(first_line) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
            blocks.push(Self::markdown_block(
                "discovery-page",
                format!("### Discovery page\n{first_line}"),
            ));
        }
        let columns = if is_tags {
            vec!["Tag", "Count"]
        } else if is_plugins {
            vec!["Plugin", "Version", "Tags", "Tools", "Summary"]
        } else {
            vec!["Tool", "Tags", "Plugin", "Summary"]
        };
        let has_rows = !rows.is_empty();
        if let Some(table) = Self::table_block(
            if is_tags {
                "discovery-tags"
            } else if is_plugins {
                "discovery-plugins"
            } else {
                "discovery-tools"
            },
            columns,
            rows,
        ) {
            blocks.push(table);
        } else if !has_rows {
            let empty_label = if is_tags {
                "tags"
            } else if is_plugins {
                "plugins"
            } else {
                "tools"
            };
            blocks.push(Self::markdown_block(
                "discovery-empty",
                format!(
                    "### {}\nNo matching {empty_label} found.",
                    Self::humanize_key(empty_label)
                ),
            ));
        }
        if !unparsed.is_empty() {
            blocks.push(Self::markdown_block(
                "discovery-source",
                format!("### Additional output\n{}", unparsed.join("\n")),
            ));
        }
        if blocks.len() == 1
            && blocks
                .first()
                .and_then(ViewBlock::text_value)
                .is_some_and(|value| {
                    value
                        == format!(
                            "### Discovery page\n{}",
                            text.lines().next().unwrap_or_default()
                        )
                })
        {
            blocks.clear();
            blocks.push(Self::markdown_block("discovery", text.to_owned()));
        }
        blocks
    }

    fn specific_mcp_blocks(key: &str, object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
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
                ));
            }
            "mcp.prompts.list" => {
                if let Some(prompts) = Self::object_array(object, "prompts")
                    && let Some(table) = Self::scalar_table(
                        "mcp-prompts",
                        "Prompt templates",
                        prompts,
                        &[
                            ("name", "Name"),
                            ("description", "Description"),
                            ("arguments", "Arguments"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if object
                    .get("prompts")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "mcp-prompts",
                        "### Prompt templates\nNo MCP prompts found.",
                    ));
                }
            }
            "mcp.prompts.get" => {
                if let Some(messages) = Self::object_array(object, "messages") {
                    for (index, message) in messages.iter().enumerate() {
                        let role = message
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("Message");
                        blocks.push(Self::markdown_block(
                            format!("mcp-prompt-role-{index}"),
                            format!("### {role}"),
                        ));
                        let content = message.get("content").unwrap_or(message);
                        blocks.extend(Self::mcp_readable_content(
                            &format!("mcp-prompt-messages-{index}"),
                            std::slice::from_ref(content),
                        ));
                    }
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
                if let Some(content) = Self::object_array(object, "content")
                    && (!content.is_empty()
                        || object.get("structured_content").is_none_or(Value::is_null))
                {
                    blocks.extend(Self::mcp_readable_content("mcp-content", content));
                }
                if let Some(structured) = object.get("structured_content") {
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

    fn memory_field<'a>(
        object: &'a serde_json::Map<String, Value>,
        key: &str,
    ) -> Option<&'a Value> {
        match key.split_once('.') {
            Some((parent, field)) => object.get(parent)?.as_object()?.get(field),
            None => object.get(key),
        }
    }

    fn memory_text(object: &serde_json::Map<String, Value>, key: &str) -> String {
        Self::memory_field(object, key)
            .filter(|value| !value.is_null())
            .map(Self::generic_field_value)
            .unwrap_or_default()
    }

    fn memory_table(id: &str, values: &[Value], columns: &[(&str, &str)]) -> Option<ViewBlock> {
        if values.is_empty() || values.iter().any(|value| !value.is_object()) {
            return None;
        }
        let rows = values
            .iter()
            .take(Self::GENERIC_MAX_ROWS)
            .filter_map(Value::as_object)
            .map(|object| {
                columns
                    .iter()
                    .map(|(key, _)| {
                        Self::memory_field(object, key)
                            .map(Self::bounded_generic_value)
                            .unwrap_or(Value::Null)
                    })
                    .collect()
            })
            .collect();
        Self::table_block(id, columns.iter().map(|(_, label)| *label).collect(), rows)
    }

    fn specific_memory_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        // Revision hashes stay in the machine payload; the human projection
        // follows the shared rule that omits technical identifiers.
        let mut blocks = Vec::new();
        match key {
            "memory.search" => {
                let fields = [
                    ("Query", Self::object_text(object, "query")),
                    ("Limit", Self::object_text(object, "limit")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-search-meta", "Memory search", &fields)
                {
                    blocks.push(block);
                }
                if let Some(results) = Self::object_array(object, "results")
                    && let Some(table) = Self::memory_table(
                        "memory-results",
                        results,
                        &[
                            ("name", "Name"),
                            ("metadata.kind", "Kind"),
                            ("metadata.scope", "Scope"),
                            ("metadata.status", "Status"),
                            ("excerpt.text", "Excerpt"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if let Some(results) = object.get("results").and_then(Value::as_array)
                    && !results.is_empty()
                {
                    blocks.extend(Self::generic_value_blocks(
                        "memory-results",
                        "Matching memories",
                        &Value::Array(results.clone()),
                    ));
                } else if object
                    .get("results")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "memory-results",
                        "### Matching memories\nNo matching memories found.",
                    ));
                }
            }
            "memory.list" => {
                let fields = [("Limit", Self::object_text(object, "limit"))];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-list-meta", "Memory catalog", &fields)
                {
                    blocks.push(block);
                }
                if let Some(memories) = Self::object_array(object, "memories")
                    && let Some(table) = Self::memory_table(
                        "memories",
                        memories,
                        &[
                            ("name", "Name"),
                            ("metadata.kind", "Kind"),
                            ("metadata.scope", "Scope"),
                            ("metadata.status", "Status"),
                            ("description", "Description"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if let Some(memories) = object.get("memories").and_then(Value::as_array)
                    && !memories.is_empty()
                {
                    blocks.extend(Self::generic_value_blocks(
                        "memories",
                        "Memory records",
                        &Value::Array(memories.clone()),
                    ));
                } else if object
                    .get("memories")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "memories",
                        "### Memory records\nNo memory records found.",
                    ));
                }
            }
            "memory.get" => {
                let mut fields = vec![
                    ("Name", Self::object_text(object, "name")),
                    ("Kind", Self::memory_text(object, "metadata.kind")),
                    ("Scope", Self::memory_text(object, "metadata.scope")),
                    ("Status", Self::memory_text(object, "metadata.status")),
                    ("Description", Self::object_text(object, "description")),
                    ("File", Self::object_text(object, "file_name")),
                ];
                fields.extend(Self::body_range_fields(object));
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-meta", "Memory", &fields)
                {
                    blocks.push(block);
                }
                if let Some(body) = Self::object_string(object, "body") {
                    blocks.push(Self::markdown_block(
                        "memory-body",
                        format!("### Memory content\n{}", Self::bounded_human_text(&body)),
                    ));
                }
            }
            "memory.write" => {
                let fields = [
                    ("Name", Self::object_text(object, "name")),
                    ("Kind", Self::memory_text(object, "metadata.kind")),
                    ("Scope", Self::memory_text(object, "metadata.scope")),
                    ("Status", Self::memory_text(object, "metadata.status")),
                    ("Description", Self::object_text(object, "description")),
                    ("File", Self::object_text(object, "file_name")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-write", "Memory saved", &fields)
                {
                    blocks.push(block);
                } else {
                    blocks.push(Self::markdown_block(
                        "memory-write",
                        "### Memory saved\nNo save details returned.",
                    ));
                }
                if let Some(body) = Self::object_string(object, "body") {
                    blocks.push(Self::markdown_block(
                        "memory-body",
                        format!("### Memory content\n{}", Self::bounded_human_text(&body)),
                    ));
                }
            }
            "memory.delete" => {
                let fields = [
                    ("Name", Self::object_text(object, "name")),
                    ("Deleted", Self::object_text(object, "deleted")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-delete", "Memory deletion", &fields)
                {
                    blocks.push(block);
                } else {
                    blocks.push(Self::markdown_block(
                        "memory-delete",
                        "### Memory deletion\nNo deletion details returned.",
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn specific_plan_blocks(key: &str, object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        if object.get("cleared").and_then(Value::as_bool).is_some() {
            let fields = [("Cleared", Self::object_text(object, "cleared"))];
            blocks.push(Self::details_block("plan-clear", "Plan", &fields));
        }
        let plan = object.get("plan").and_then(Value::as_object);
        if let Some(plan) = plan {
            let fields = [
                ("Title", Self::object_text(plan, "title")),
                ("Objective", Self::object_text(plan, "objective")),
                ("Phase", Self::object_text(plan, "phase")),
                ("Autorun", Self::object_text(plan, "autorun")),
                ("View", Self::object_text(object, "view")),
                ("Decision", Self::object_text(object, "decision")),
            ];
            if let Some(block) = Self::details_block_if_nonempty("plan-meta", "Plan", &fields) {
                blocks.push(block);
            }
            if let Some(steps) = plan.get("steps").and_then(Value::as_array) {
                let rows = steps
                    .iter()
                    .enumerate()
                    .filter_map(|(index, step)| {
                        let step = step.as_object()?;
                        Some(vec![
                            json!(index + 1),
                            step.get("title").cloned().unwrap_or(Value::Null),
                            step.get("status").cloned().unwrap_or(Value::Null),
                            step.get("executor").cloned().unwrap_or(Value::Null),
                            json!(
                                step.get("checkpoints")
                                    .and_then(Value::as_array)
                                    .map_or(0, Vec::len)
                            ),
                            step.get("note").cloned().unwrap_or(Value::Null),
                        ])
                    })
                    .collect::<Vec<_>>();
                if let Some(table) = Self::table_block(
                    "plan-steps",
                    vec!["#", "Step", "Status", "Executor", "Checks", "Note"],
                    rows,
                ) {
                    blocks.push(table);
                } else if steps.is_empty() {
                    blocks.push(Self::markdown_block(
                        "plan-steps",
                        "### Plan steps\nNo plan steps defined.",
                    ));
                }

                let mut checkpoint_rows = Vec::new();
                for (step_index, step) in steps.iter().enumerate() {
                    let Some(step) = step.as_object() else {
                        continue;
                    };
                    let Some(checkpoints) = step.get("checkpoints").and_then(Value::as_array)
                    else {
                        continue;
                    };
                    for (check_index, checkpoint) in checkpoints.iter().enumerate() {
                        let Some(checkpoint) = checkpoint.as_object() else {
                            continue;
                        };
                        checkpoint_rows.push(vec![
                            json!(step_index + 1),
                            step.get("title").cloned().unwrap_or(Value::Null),
                            json!(check_index + 1),
                            checkpoint.get("text").cloned().unwrap_or(Value::Null),
                            checkpoint.get("status").cloned().unwrap_or(Value::Null),
                        ]);
                    }
                }
                if let Some(table) = Self::table_block(
                    "plan-checkpoints",
                    vec!["Step", "Step title", "Check", "Checkpoint", "Status"],
                    checkpoint_rows,
                ) {
                    blocks.push(table);
                }
            }
            if let Some(document) = Self::object_string(plan, "document_markdown") {
                blocks.push(Self::markdown_block(
                    "plan-document",
                    Self::bounded_human_text(&document),
                ));
            }
        }
        if let Some(current_step) = object.get("current_step").and_then(Value::as_object) {
            let fields = [
                ("Index", Self::object_text(object, "current_step_index")),
                ("Title", Self::object_text(current_step, "title")),
                ("Goal", Self::object_text(object, "current_step_goal")),
                ("Status", Self::object_text(current_step, "status")),
            ];
            if let Some(block) =
                Self::details_block_if_nonempty("plan-current", "Current step", &fields)
            {
                blocks.push(block);
            }
        }
        if key == "plan.review"
            && let Some(decision) = Self::object_string(object, "decision")
            && !blocks.iter().any(|block| {
                block
                    .text_value()
                    .is_some_and(|text| text.contains(&format!("**Decision**: {decision}")))
            })
        {
            blocks.push(Self::markdown_block(
                "plan-decision",
                format!("### Review decision\n{decision}"),
            ));
        }
        if blocks.is_empty() {
            blocks.push(Self::markdown_block(
                "plan-empty",
                "### Plan\nNo plan details returned.",
            ));
        }
        blocks
    }

    fn specific_filesystem_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "fs.write" | "fs.replace" => {
                let (id, title) = if key == "fs.write" {
                    ("file-write", "File written")
                } else {
                    ("file-replace", "Text replaced")
                };
                blocks.extend(Self::file_mutation_blocks(
                    id,
                    title,
                    object,
                    &[
                        ("Action", Self::object_text(object, "kind")),
                        ("Replacements", Self::object_text(object, "replacements")),
                        ("Bytes", Self::object_text(object, "bytes")),
                    ],
                ));
            }
            "fs.document" => {
                let fields = [
                    ("Path", Self::object_text(object, "path")),
                    ("Converter", Self::object_text(object, "backend")),
                    ("Extracted lines", Self::object_text(object, "total_lines")),
                    (
                        "Matching lines",
                        Self::object_text(object, "matching_lines"),
                    ),
                    ("Truncated", Self::object_text(object, "truncated")),
                    ("Warnings", Self::object_text(object, "warnings")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("document-meta", "Document text", &fields)
                {
                    blocks.push(block);
                }
                if let Some(lines) = Self::object_array(object, "lines")
                    && let Some(table) = Self::scalar_table(
                        "document-lines",
                        "Extracted text",
                        lines,
                        &[
                            ("line", "Line"),
                            ("text", "Text"),
                            ("text_truncated", "Shortened"),
                        ],
                    )
                {
                    blocks.push(table);
                }
                if object.get("empty").and_then(Value::as_bool) == Some(true) {
                    blocks.push(Self::markdown_block(
                        "document-empty",
                        "No text was extracted. A scanned PDF may require OCR.",
                    ));
                }
            }
            "fs.read_many" => {
                if let Some(files) = Self::object_array(object, "files")
                    && let Some(table) = Self::scalar_table(
                        "read-many-files",
                        "Files read",
                        files,
                        &[
                            ("path", "Path"),
                            ("bytes", "Bytes"),
                            ("returned_bytes", "Returned"),
                            ("truncated", "Truncated"),
                            ("sha256", "SHA-256"),
                            ("error", "Error"),
                        ],
                    )
                {
                    blocks.push(table);
                }
                if object.get("truncated").and_then(Value::as_bool) == Some(true) {
                    blocks.push(Self::markdown_block(
                        "read-many-meta",
                        "_Read limit reached; some file contents are omitted._",
                    ));
                }
                for (index, file) in Self::object_array(object, "files")
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let Some(file) = file.as_object() else {
                        continue;
                    };
                    let Some(content) = file.get("content").and_then(Value::as_str) else {
                        continue;
                    };
                    let path = Self::object_text(file, "path");
                    blocks.push(Self::markdown_code_block(
                        format!("file-preview-{index}"),
                        &path,
                        content,
                        Self::source_language(&path),
                    ));
                }
            }
            "fs.stat" => {
                let fields = [
                    ("Path", Self::object_text(object, "path")),
                    ("Type", Self::object_text(object, "kind")),
                    ("Size", Self::object_text(object, "size")),
                    (
                        "Modified",
                        object
                            .get("modified_at_ms")
                            .map(Self::compact_epoch_millis)
                            .unwrap_or_default(),
                    ),
                    ("Read-only", Self::object_text(object, "readonly")),
                    ("SHA-256", Self::object_text(object, "sha256")),
                    ("Hash skipped", Self::object_text(object, "hash_skipped")),
                    (
                        "Symlink target",
                        Self::object_text(object, "symlink_target"),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("file-stat", "File metadata", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    fn specific_report_blocks(object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        if let Some(summary) = Self::object_string(object, "summary") {
            blocks.push(Self::markdown_block(
                "findings-summary",
                format!("### Summary\n{summary}"),
            ));
        }
        if let Some(findings) = Self::object_array(object, "findings")
            && let Some(table) = Self::scalar_table(
                "findings",
                "Findings",
                findings,
                &[
                    ("severity", "Severity"),
                    ("file", "File"),
                    ("line", "Line"),
                    ("end_line", "End line"),
                    ("title", "Finding"),
                    ("confidence", "Confidence"),
                    ("body", "Details"),
                ],
            )
        {
            blocks.push(table);
        }
        if let Some(counts) = object.get("counts") {
            blocks.extend(Self::generic_value_blocks(
                "finding-counts",
                "Severity counts",
                counts,
            ));
        }
        blocks
    }

    fn specific_session_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "session.environment" => {
                let fields = [
                    ("Workspace", Self::object_text(object, "workspace_root")),
                    ("Git branch", Self::object_text(object, "git_branch")),
                    ("Commit", Self::object_text(object, "git_short_sha")),
                    ("Dirty", Self::object_text(object, "git_dirty")),
                    ("Shell", Self::object_text(object, "shell")),
                    ("OS", Self::object_text(object, "os")),
                    ("Architecture", Self::object_text(object, "arch")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("environment", "Environment", &fields)
                {
                    blocks.push(block);
                }
                if let Some(available) = object
                    .get("cli_tools")
                    .and_then(|cli| cli.get("available"))
                    .and_then(Value::as_object)
                {
                    let rows = available
                        .iter()
                        .map(|(name, path)| serde_json::json!({"name": name, "executable": path}))
                        .collect::<Vec<_>>();
                    if let Some(table) = Self::scalar_table(
                        "environment-cli-tools",
                        "Available host CLIs",
                        &rows,
                        &[("name", "Tool"), ("executable", "Executable")],
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "environment-cli-tools",
                            "### Available host CLIs\nNo catalogued executables found on PATH.",
                        ));
                    }
                }
                if let Some(error) = Self::object_string(object, "git_error") {
                    blocks.push(Self::markdown_block(
                        "environment-git-error",
                        format!("### Git status unavailable\n{error}"),
                    ));
                }
            }
            "session.executables" => {
                if let Some(tools) = Self::object_array(object, "tools") {
                    if let Some(table) = Self::scalar_table(
                        "executables",
                        "Host executables",
                        tools,
                        &[
                            ("name", "Tool"),
                            ("available", "Available"),
                            ("executable", "Executable"),
                            ("version", "Version"),
                            ("purpose", "Purpose"),
                            ("probe_error", "Version probe error"),
                        ],
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "executables",
                            "### Host executables\nNo matching executables found on PATH.",
                        ));
                    }
                    let guidance = tools
                        .iter()
                        .filter_map(Value::as_object)
                        .filter_map(|tool| {
                            let text = Self::object_string(tool, "guidance")?;
                            Some((Self::object_text(tool, "name"), text))
                        })
                        .collect::<Vec<_>>();
                    let fields = guidance
                        .iter()
                        .map(|(name, text)| (name.as_str(), text.clone()))
                        .collect::<Vec<_>>();
                    if let Some(block) = Self::details_block_if_nonempty(
                        "executable-guidance",
                        "Usage guidance",
                        &fields,
                    ) {
                        blocks.push(block);
                    }
                }
                if let Some(missing) = Self::object_array(object, "missing")
                    && !missing.is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "executables-missing",
                        format!(
                            "### Unavailable\n{}",
                            missing
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
            }
            "session.model" => {
                let fields = [
                    ("Provider", Self::object_text(object, "model_provider_id")),
                    ("Adapter", Self::object_text(object, "model_adapter_id")),
                    ("Model", Self::object_text(object, "model_id")),
                    ("Thinking", Self::object_text(object, "thinking_mode")),
                    ("Speed", Self::object_text(object, "speed_mode")),
                    ("Verbosity", Self::object_text(object, "verbosity")),
                    (
                        "Context window",
                        Self::object_text(object, "model_context_window_tokens"),
                    ),
                    (
                        "Max input",
                        Self::object_text(object, "model_max_input_tokens"),
                    ),
                    (
                        "Max output",
                        Self::object_text(object, "model_max_output_tokens"),
                    ),
                ];
                if let Some(block) = Self::details_block_if_nonempty("model", "Model", &fields) {
                    blocks.push(block);
                }
            }
            "session.tokens" => {
                let fields = [
                    ("Current", Self::object_text(object, "current_tokens")),
                    (
                        "Measured prompt",
                        Self::object_text(object, "measured_prompt_tokens"),
                    ),
                    ("Projected", Self::object_text(object, "projected_tokens")),
                    ("Limit", Self::object_text(object, "limit_tokens")),
                    ("Remaining", Self::object_text(object, "remaining_tokens")),
                    ("Reserved", Self::object_text(object, "reserved_tokens")),
                    ("Usage ratio", Self::object_text(object, "usage_ratio")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("tokens", "Token usage", &fields)
                {
                    blocks.push(block);
                }
            }
            "session.get" | "session.rename" => {
                let session = object
                    .get("session")
                    .and_then(Value::as_object)
                    .unwrap_or(object);
                let fields = [
                    ("ID", Self::object_text(session, "id")),
                    ("Title", Self::object_text(session, "title")),
                    ("Parent", Self::object_text(session, "parent_id")),
                    ("Root", Self::object_text(session, "root_id")),
                    ("Subagent", Self::object_text(session, "is_subagent")),
                ];
                if let Some(block) = Self::details_block_if_nonempty("session", "Session", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    fn specific_agent_blocks(object: &serde_json::Map<String, Value>) -> Vec<ViewBlock> {
        let fields = [
            ("Agent", Self::object_text(object, "agent_id")),
            ("Name", Self::object_text(object, "name")),
            ("Status", Self::object_text(object, "status")),
            ("State", Self::object_text(object, "state")),
            ("Wake reason", Self::object_text(object, "reason")),
        ];
        Self::details_block_if_nonempty("agent", "Agent", &fields)
            .into_iter()
            .collect()
    }

    fn specific_settings_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "settings.get" => {
                let fields = [
                    ("Path", Self::object_text(object, "path")),
                    ("Source", Self::object_text(object, "source")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("settings-read-meta", "Setting", &fields)
                {
                    blocks.push(block);
                }
                if let Some(value) = object.get("value") {
                    let path = Self::object_string(object, "path");
                    let value = Self::redacted_setting_value(value, path.as_deref());
                    blocks.extend(Self::generic_value_blocks(
                        "settings-value",
                        "Value",
                        &value,
                    ));
                }
            }
            "settings.list" => {
                if let Some(items) = Self::object_array(object, "items") {
                    let items = Self::redacted_setting_records(items);
                    if !items.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "settings-items",
                            "Settings",
                            &items,
                            &[
                                ("path", "Path"),
                                ("kind", "Kind"),
                                ("value", "Value"),
                                ("source", "Source"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if items.is_empty() {
                        blocks.push(Self::markdown_block(
                            "settings-items",
                            "### Settings\nNo settings found.",
                        ));
                    }
                }
                let fields = [
                    ("Source", Self::object_text(object, "source")),
                    ("Path", Self::object_text(object, "path")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-list-meta",
                    "Settings source",
                    &fields,
                ) {
                    blocks.push(block);
                }
            }
            "settings.inspect" => {
                let fields = [("Path", Self::object_text(object, "path"))];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-inspect-meta",
                    "Settings inspection",
                    &fields,
                ) {
                    blocks.push(block);
                }
                for (child_key, title) in [
                    ("global", "Global"),
                    ("workspace", "Workspace"),
                    ("effective", "Effective"),
                    ("applied_layers", "Applied layers"),
                    ("layers", "Layers"),
                ] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let path = Self::object_string(object, "path");
                        let value = Self::redacted_setting_value(value, path.as_deref());
                        blocks.extend(Self::generic_value_blocks(child_id.as_str(), title, &value));
                    }
                }
            }
            "settings.set" | "settings.delete" | "settings.patch" => {
                let fields = [
                    ("Operation", Self::object_text(object, "operation")),
                    ("Path", Self::object_text(object, "path")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Dry run", Self::object_text(object, "dry_run")),
                    ("Changed", Self::object_text(object, "changed")),
                    ("Created", Self::object_text(object, "created")),
                    ("Deleted", Self::object_text(object, "deleted")),
                    ("Validated", Self::object_text(object, "validated")),
                    (
                        "Reload required",
                        Self::object_text(object, "reload_required"),
                    ),
                    (
                        "Reload requested",
                        Self::object_text(object, "reload_requested"),
                    ),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-edit-meta",
                    "Settings change",
                    &fields,
                ) {
                    blocks.push(block);
                }
                for (child_key, title) in [
                    ("previous", "Previous"),
                    ("current", "Current"),
                    ("reload", "Reload"),
                ] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let path = Self::object_string(object, "path");
                        let value = Self::redacted_setting_value(value, path.as_deref());
                        blocks.extend(Self::generic_value_blocks(child_id.as_str(), title, &value));
                    }
                }
                for child_key in ["updated_paths", "changed_paths", "deleted_paths"] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let child_title = Self::humanize_key(child_key);
                        blocks.extend(Self::generic_value_blocks(
                            child_id.as_str(),
                            child_title.as_str(),
                            value,
                        ));
                    }
                }
            }
            "settings.validate" => {
                let fields = [
                    ("Valid", Self::object_text(object, "valid")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-validation",
                    "Settings validation",
                    &fields,
                ) {
                    blocks.push(block);
                }
                if let Some(warnings) = Self::object_array(object, "warnings") {
                    if !warnings.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "settings-warnings",
                            "Validation warnings",
                            warnings,
                            &[("path", "Path"), ("message", "Warning")],
                        )
                    {
                        blocks.push(table);
                    } else if warnings.is_empty() {
                        blocks.push(Self::markdown_block(
                            "settings-warnings",
                            "### Validation warnings\nNo validation warnings.",
                        ));
                    }
                }
                if let Some(files) = object.get("files") {
                    blocks.extend(Self::generic_value_blocks("settings-files", "Files", files));
                }
            }
            _ => {}
        }
        blocks
    }

    fn browser_snapshot_object(
        object: &serde_json::Map<String, Value>,
    ) -> Option<&serde_json::Map<String, Value>> {
        object
            .get("snapshot")
            .and_then(Value::as_object)
            .or_else(|| {
                object
                    .get("result")
                    .and_then(Value::as_object)
                    .and_then(|result| result.get("snapshot"))
                    .and_then(Value::as_object)
            })
    }

    fn browser_action_summary(key: &str, object: &serde_json::Map<String, Value>) -> String {
        let result = object.get("result").and_then(Value::as_object);
        let action = object
            .get("action")
            .or_else(|| result.and_then(|result| result.get("action")));
        let label = match key {
            "browser.open" => "opened",
            "browser.snapshot" => "inspected",
            "browser.click" => "clicked",
            "browser.type" => "typed",
            "browser.wait" => "ready",
            _ => "completed",
        };
        let Some(action) = action else {
            return label.to_owned();
        };
        if let Some(action) = action.as_object() {
            if action.get("status").and_then(Value::as_str) == Some("outcome_unknown") {
                return "outcome unknown".to_owned();
            }
            if action.get("ok").and_then(Value::as_bool) == Some(false) {
                return "failed".to_owned();
            }
            if let Some(method) = action.get("method").and_then(Value::as_str) {
                return format!("{label} via {method}");
            }
            if key == "browser.action"
                && let Some(kind) = action.get("kind").and_then(Value::as_str)
            {
                return kind.replace('_', " ");
            }
        }
        label.to_owned()
    }

    fn specific_browser_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "browser.list" => {
                if let Some(sessions) = Self::object_array(object, "sessions") {
                    if !sessions.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "browser-sessions",
                            "Browser pages",
                            sessions,
                            &[
                                ("session_id", "Session"),
                                ("context_id", "Context"),
                                ("opener_session_id", "Opened from"),
                                ("title", "Title"),
                                ("url", "URL"),
                                ("attached", "Attached"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if sessions.is_empty() {
                        blocks.push(Self::markdown_block(
                            "browser-sessions",
                            "### Browser pages\nNo browser pages found.",
                        ));
                    }
                }
                let fields = [(
                    "Browser running",
                    Self::object_text(object, "browser_running"),
                )];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-status", "Browser", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.open" | "browser.snapshot" | "browser.click" | "browser.type"
            | "browser.wait" | "browser.action" => {
                let snapshot = Self::browser_snapshot_object(object);
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("Context", Self::object_text(object, "context_id")),
                    ("Action", Self::browser_action_summary(key, object)),
                    (
                        "Observation",
                        object
                            .get("observation")
                            .and_then(Value::as_object)
                            .map(|observation| Self::object_text(observation, "message"))
                            .unwrap_or_default(),
                    ),
                    (
                        "Title",
                        snapshot
                            .map(|value| Self::object_text(value, "title"))
                            .unwrap_or_default(),
                    ),
                    (
                        "URL",
                        snapshot
                            .map(|value| Self::object_text(value, "url"))
                            .unwrap_or_default(),
                    ),
                    ("Condition", Self::object_text(object, "condition")),
                    ("Elapsed", Self::object_text(object, "elapsed_ms")),
                    (
                        "Document Requests Intercepted",
                        Self::object_text(object, "document_requests_intercepted"),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-page", "Page result", &fields)
                {
                    blocks.push(block);
                }
                let action = object
                    .get("action")
                    .and_then(|action| action.get("result"))
                    .or_else(|| object.get("result").and_then(|result| result.get("action")));
                if let Some(action) = action {
                    blocks.extend(Self::generic_value_blocks(
                        "browser-action",
                        "Action",
                        action,
                    ));
                }
                if let Some(snapshot) = snapshot {
                    let truncated =
                        snapshot.get("truncated").and_then(Value::as_bool) == Some(true);
                    if let Some(elements) = Self::object_array(snapshot, "elements")
                        && let Some(table) = Self::scalar_table(
                            "browser-elements",
                            "Interactive elements",
                            elements,
                            &[
                                ("ref", "Ref"),
                                ("role", "Role"),
                                ("name", "Name"),
                                ("selector", "Selector"),
                            ],
                        )
                    {
                        blocks.push(table);
                    }
                    if let Some(tree) = Self::object_string(snapshot, "tree") {
                        let heading = if truncated {
                            "Accessibility tree (snapshot truncated)"
                        } else {
                            "Accessibility tree"
                        };
                        blocks.push(Self::markdown_code_block(
                            "browser-tree",
                            heading,
                            &tree,
                            None,
                        ));
                    } else if let Some(text) = snapshot.get("text").and_then(Value::as_str)
                        && !text.trim().is_empty()
                    {
                        let heading = if truncated {
                            "Page text (snapshot truncated)"
                        } else {
                            "Page text"
                        };
                        blocks.push(Self::markdown_block(
                            "browser-text",
                            format!("### {heading}\n{}", Self::bounded_human_text(text)),
                        ));
                    }
                }
            }
            "browser.close" => {
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("Closed", Self::object_text(object, "closed")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-close", "Page closed", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.shutdown" => {
                let closed_pages = Self::object_array(object, "closed_sessions")
                    .map(|pages| pages.len().to_string())
                    .unwrap_or_else(|| Self::object_text(object, "closed"));
                let fields = [("Closed", closed_pages)];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-shutdown", "Browser shutdown", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.screenshot" => {
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("Path", Self::object_text(object, "path")),
                    ("Size", Self::object_text(object, "size_bytes")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-screenshot", "Screenshot", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.download" => {
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("URL", Self::object_text(object, "url")),
                    ("Filename", Self::object_text(object, "filename")),
                    ("Path", Self::object_text(object, "path")),
                    ("Size", Self::object_text(object, "size_bytes")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-download", "Download", &fields)
                {
                    blocks.push(block);
                }
                if let Some(redirects) = object.get("preflight_redirects") {
                    blocks.extend(Self::generic_value_blocks(
                        "browser-redirects",
                        "Preflight redirects",
                        redirects,
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn specific_repository_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "repo.status" | "snapshot.status" => {
                let fields = [
                    ("Root", Self::object_text(object, "root")),
                    ("Branch", Self::object_text(object, "branch")),
                    ("Head", Self::object_text(object, "head")),
                    ("Dirty", Self::object_text(object, "dirty")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("repository-meta", "Repository", &fields)
                {
                    blocks.push(block);
                }
                if let Some(changes) = Self::object_array(object, "changes") {
                    if !changes.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "repository-changes",
                            "Changes",
                            changes,
                            &[
                                ("path", "Path"),
                                ("kind", "Kind"),
                                ("additions", "Additions"),
                                ("deletions", "Deletions"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if changes.is_empty() {
                        blocks.push(Self::markdown_block(
                            "repository-changes",
                            "### Changes\nNo uncommitted changes.",
                        ));
                    }
                }
                if let Some(snapshots) = Self::object_array(object, "snapshots") {
                    if !snapshots.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "active-snapshots",
                            "Active snapshots",
                            snapshots,
                            &[
                                ("session_id", "Session"),
                                ("path", "Path"),
                                ("branch", "Branch"),
                                ("created_here", "Created here"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if snapshots.is_empty() {
                        blocks.push(Self::markdown_block(
                            "active-snapshots",
                            "### Active snapshots\nNo active snapshots.",
                        ));
                    }
                }
            }
            "snapshot.enter" | "snapshot.exit" => {
                let fields = [
                    ("Action", Self::object_text(object, "action")),
                    ("Path", Self::object_text(object, "path")),
                    ("Branch", Self::object_text(object, "branch")),
                    ("Backend", Self::object_text(object, "backend")),
                    ("Note", Self::object_text(object, "note")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("snapshot-operation", "Snapshot", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    fn file_mutation_blocks(
        id: &str,
        title: &str,
        object: &serde_json::Map<String, Value>,
        extra: &[(&str, String)],
    ) -> Vec<ViewBlock> {
        let has_diff = object
            .get("diff")
            .and_then(Value::as_str)
            .is_some_and(|diff| !diff.is_empty());
        let mut fields = Vec::new();
        if !has_diff {
            fields.push(("Path", Self::object_text(object, "path")));
        }
        fields.extend_from_slice(extra);
        let mut blocks = Self::details_block_if_nonempty(id, title, &fields)
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(diff) = object.get("diff").and_then(Value::as_str) {
            if diff.is_empty() {
                blocks.push(Self::markdown_block("diff-status", "No text changes."));
            } else {
                blocks.push(ViewBlock::Diff {
                    id: Some("diff".into()),
                    diff: diff.into(),
                    language: Some("diff".into()),
                });
            }
            if object.get("diff_truncated").and_then(Value::as_bool) == Some(true) {
                blocks.push(Self::markdown_block(
                    "diff-status",
                    format!(
                        "_Diff preview truncated. Complete change: +{} / −{} lines._",
                        Self::object_text(object, "additions"),
                        Self::object_text(object, "deletions"),
                    ),
                ));
            }
        } else if object.contains_key("path") {
            blocks.push(Self::markdown_block(
                "diff-status",
                object
                    .get("diff_unavailable_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("This recorded result has no diff preview."),
            ));
        }
        blocks
    }

    /// Build the object used by tool-specific presentation renderers from the
    /// structured payload and a JSON text fallback. Keep the payload's values
    /// when keys overlap, except that an explicit failure status from the text
    /// must not be hidden by a stale `status: completed` payload.
    fn specific_result_object(raw: &RawOutput) -> Option<serde_json::Map<String, Value>> {
        let mut object = serde_json::Map::new();
        let mut merge = |source: &serde_json::Map<String, Value>| {
            for (key, value) in source {
                let should_replace = matches!(key.as_str(), "status" | "state")
                    && Self::is_failure_status(value)
                    && object
                        .get(key)
                        .is_none_or(|current| !Self::is_failure_status(current));
                if should_replace {
                    object.insert(key.clone(), value.clone());
                } else {
                    object.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        };

        if let Some(payload) = raw.payload.as_ref().and_then(Value::as_object) {
            merge(payload);
        }
        if let Some(text_object) =
            Self::json_document(raw.text_content()).and_then(|value| value.as_object().cloned())
        {
            merge(&text_object);
        }
        Self::redact_setting_object(&mut object, false);
        (!object.is_empty()).then_some(object)
    }

    fn is_failure_status(value: &Value) -> bool {
        value.as_str().is_some_and(|status| {
            matches!(
                status.trim().to_ascii_lowercase().as_str(),
                "failed"
                    | "failure"
                    | "error"
                    | "cancelled"
                    | "canceled"
                    | "timed_out"
                    | "timed out"
            )
        })
    }

    fn specific_tool_blocks(tool_name: &str, raw: &RawOutput) -> Vec<ViewBlock> {
        let key = agena_tool::normalized_tool_identity(tool_name);
        let Some(object) = Self::specific_result_object(raw) else {
            if raw.text_content().trim().is_empty() {
                return vec![Self::empty_state_block(&key)];
            }
            return Vec::new();
        };
        let mut blocks = if key.starts_with("chatgpt.")
            || key.starts_with("claude.")
            || key.starts_with("gemini.")
            || object.contains_key("response_receipt")
            || object.contains_key("continuation_required")
            || object.contains_key("pending_calls")
            || (object.contains_key("provider") && object.contains_key("tool"))
        {
            Self::specific_provider_blocks(&key, &object)
        } else {
            Vec::new()
        };
        match key.as_str() {
            value if value.starts_with("fs.") => {
                blocks.extend(Self::specific_filesystem_blocks(value, &object));
            }
            "report.findings" => blocks.extend(Self::specific_report_blocks(&object)),
            value if value.starts_with("session.") => {
                blocks.extend(Self::specific_session_blocks(value, &object));
            }
            value if value.starts_with("interaction.") || value == "ask_user" => {
                blocks.extend(Self::specific_interaction_blocks(value, &object));
            }
            value if value.starts_with("lsp.") => {
                blocks.extend(Self::specific_lsp_blocks(value, &object));
            }
            value if value.starts_with("mcp.") => {
                blocks.extend(Self::specific_mcp_blocks(value, &object));
            }
            value if value.starts_with("memory.") => {
                blocks.extend(Self::specific_memory_blocks(value, &object));
            }
            value if value.starts_with("plan.") => {
                blocks.extend(Self::specific_plan_blocks(value, &object));
            }
            value if value.starts_with("agent.") => {
                blocks.extend(Self::specific_agent_blocks(&object));
            }
            value if value.starts_with("settings.") => {
                blocks.extend(Self::specific_settings_blocks(value, &object));
            }
            value if value.starts_with("web.") => {
                blocks.extend(Self::specific_web_blocks(value, &object));
            }
            value if value.starts_with("browser.") => {
                blocks.extend(Self::specific_browser_blocks(value, &object));
            }
            "repo.status" | "snapshot.status" | "snapshot.enter" | "snapshot.exit" => {
                blocks.extend(Self::specific_repository_blocks(key.as_str(), &object));
            }
            _ => {}
        }
        if let Some(files) = object
            .get(super::POST_EDIT_VALIDATION)
            .and_then(|validation| validation.get("files"))
            .and_then(Value::as_array)
            && let Some(table) = Self::scalar_table(
                "post-edit-validation",
                "Post-edit diagnostics",
                files,
                &[
                    ("file", "File"),
                    ("state", "State"),
                    ("total_diagnostics", "Diagnostics"),
                ],
            )
        {
            blocks.push(table);
        }
        if blocks.is_empty() && raw.text_content().trim().is_empty() && object.is_empty() {
            blocks.push(Self::empty_state_block(&key));
        }
        blocks
    }

    /// Extract plain text from an ACP `rawOutput` value when it represents a
    /// string, a single-field text wrapper (`{"output": "..."}` as emitted by
    /// Antigravity), or MCP-style text content items.
    pub fn external_agent_output_text(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
            Value::Object(map) => {
                if map.len() == 1 {
                    for key in ["output", "text", "result", "stdout"] {
                        if let Some(text) = map
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|text| !text.trim().is_empty())
                        {
                            return Some(text.to_owned());
                        }
                    }
                }
                if let Some(items) = map.get("content").and_then(Value::as_array) {
                    let parts = items
                        .iter()
                        .filter_map(|item| {
                            (item["type"] == "text")
                                .then(|| item["text"].as_str())
                                .flatten()
                                .filter(|text| !text.trim().is_empty())
                        })
                        .collect::<Vec<_>>();
                    if !parts.is_empty() {
                        return Some(parts.join("\n"));
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub fn external_agent_blocks(raw: &RawOutput) -> Option<Vec<ViewBlock>> {
        let result = raw
            .payload
            .as_ref()?
            .get("external_agent")
            .filter(|value| value.is_object())?;
        let mut blocks = Vec::new();
        let text = raw.text_content();
        let mut has_result_text = false;
        if !text.is_empty() {
            blocks.push(ViewBlock::Text {
                id: Some("acp-result".into()),
                text: text.to_owned(),
            });
            has_result_text = true;
        } else if let Some(output_text) = Self::external_agent_output_text(&result["output"]) {
            blocks.push(ViewBlock::Text {
                id: Some("acp-result".into()),
                text: output_text,
            });
            has_result_text = true;
        }
        let locations = result["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|location| {
                Some(vec![
                    Value::String(location["path"].as_str()?.to_owned()),
                    location["line"].clone(),
                ])
            })
            .collect::<Vec<_>>();
        if !locations.is_empty() {
            blocks.push(ViewBlock::Table {
                id: Some("acp-locations".into()),
                columns: vec!["Path".into(), "Line".into()],
                rows: locations,
            });
        }
        for (index, item) in result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = format!("acp-content-{index}");
            match item["type"].as_str() {
                Some("diff") if item["changes"].is_array() => {
                    let rows = item["changes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|change| {
                            Some(vec![
                                Value::String(change["operation"].as_str()?.to_owned()),
                                Value::String(change["path"].as_str()?.to_owned()),
                                change["old_path"].clone(),
                            ])
                        })
                        .collect::<Vec<_>>();
                    if !rows.is_empty() {
                        blocks.push(ViewBlock::Table {
                            id: Some(id.clone()),
                            columns: vec!["Operation".into(), "Path".into(), "From".into()],
                            rows,
                        });
                    }
                    if let Some(diff) = item["patch"]
                        .as_str()
                        .filter(|diff| !diff.trim().is_empty())
                    {
                        blocks.push(ViewBlock::Diff {
                            id: Some(format!("{id}-patch")),
                            diff: diff.to_owned(),
                            language: Some("diff".into()),
                        });
                    }
                    if item["truncated"] == true {
                        blocks.push(ViewBlock::Text {
                            id: Some(format!("{id}-truncated")),
                            text: "Diff preview truncated.".into(),
                        });
                    }
                }
                Some("diff") => {
                    let Some(path) = item["path"].as_str() else {
                        continue;
                    };
                    let path = path.replace(['\n', '\r', '\t'], " ");
                    let preview = crate::file_diff_preview(
                        &path,
                        item["old_text"].as_str(),
                        item["new_text"].as_str(),
                    );
                    if preview.diff.is_empty() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id.clone()),
                            text: format!("{path}: no text changes"),
                        });
                    } else {
                        blocks.push(ViewBlock::Diff {
                            id: Some(id.clone()),
                            diff: preview.diff,
                            language: Some("diff".into()),
                        });
                    }
                    if preview.diff_truncated || item["truncated"] == true {
                        blocks.push(ViewBlock::Text {
                            id: Some(format!("{id}-truncated")),
                            text: "Diff preview truncated.".into(),
                        });
                    }
                }
                Some("terminal") => {
                    if let Some(terminal) = item["terminal_id"].as_str() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id.clone()),
                            text: format!("Terminal {terminal}"),
                        });
                        if let Some(output) =
                            item["output"].as_str().filter(|text| !text.is_empty())
                        {
                            blocks.push(ViewBlock::Log {
                                id: Some(format!("{id}-output")),
                                stream: agena_domain::CommandOutputStream::Stdout,
                                text: output.to_owned(),
                            });
                        }
                    }
                }
                Some("session") => {
                    if let Some(session) = item["session_id"].as_str() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id),
                            text: format!("Subagent {session}"),
                        });
                    }
                }
                Some("resource") => {
                    if let Some(text) = item["text"].as_str() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id),
                            text: text.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        if !has_result_text && blocks.is_empty() && !result["output"].is_null() {
            blocks.push(ViewBlock::Json {
                id: Some("acp-raw-result".into()),
                value: Self::redacted_setting_value(&result["output"], None),
            });
        }
        Self::raw_media_blocks(&mut blocks, raw);
        Self::raw_attachment_blocks(&mut blocks, raw);
        Some(blocks)
    }

    fn structured_blocks(
        tool_name: &str,
        raw: &RawOutput,
        output: &ToolOutput,
        command: Option<&str>,
        cwd: Option<&str>,
    ) -> Vec<ViewBlock> {
        let parsed = ToolPayloadOutput::from_tool_output(tool_name, output);
        let mut blocks = if parsed.is_none() {
            Self::specific_tool_blocks(tool_name, raw)
        } else {
            Vec::new()
        };
        if parsed.is_none() && blocks.is_empty() {
            blocks = Self::specific_discovery_text_blocks(tool_name, raw.text_content());
            if blocks.is_empty() {
                return Vec::new();
            }
        }
        let discovery_text_projected = parsed.is_none()
            && blocks.iter().any(|block| {
                block
                    .block_id()
                    .is_some_and(|id| id.starts_with("discovery"))
            });

        if let Some(parsed) = parsed {
            match parsed {
                ToolPayloadOutput::ApplyPatch {
                    changes,
                    diff,
                    progress,
                    ..
                } => {
                    let has_changes = !changes.is_empty();
                    let has_diff = !diff.trim().is_empty();
                    if !changes.is_empty() {
                        blocks.push(ViewBlock::FileChanges {
                            id: Some("changes".into()),
                            changes,
                        });
                    }
                    if has_diff {
                        blocks.push(ViewBlock::Diff {
                            id: Some("diff".into()),
                            diff,
                            language: Some("diff".into()),
                        });
                    }
                    let mut fields = Vec::new();
                    if !has_changes && !has_diff && !progress.is_empty() {
                        fields.push(("Progress", progress.join(" · ")));
                    }
                    if !fields.is_empty() {
                        blocks.push(Self::details_block("patch-meta", "Patch", &fields));
                    }
                    if !has_changes && !has_diff && fields.is_empty() {
                        blocks.push(Self::markdown_block(
                            "patch-empty",
                            "### Patch\nNo file changes returned.",
                        ));
                    }
                }
                ToolPayloadOutput::Read {
                    read_info,
                    preview,
                    loaded_paths,
                    truncated,
                    attachment,
                    ..
                } => {
                    let has_preview = preview
                        .as_deref()
                        .is_some_and(|preview| !preview.trim().is_empty());
                    let has_attachment = attachment.is_some();
                    if let Some(block) =
                        Self::list_block("loaded-paths", "Loaded paths", &loaded_paths)
                    {
                        blocks.push(block);
                    }
                    if let Some(preview) = preview {
                        let language = loaded_paths
                            .first()
                            .and_then(|path| Self::source_language(path));
                        blocks.push(Self::markdown_code_block(
                            "preview",
                            "Preview",
                            preview.as_str(),
                            language,
                        ));
                    }
                    if let Some(attachment) = attachment
                        && !Self::read_attachment_has_media_card(
                            &attachment,
                            read_info.as_ref(),
                            &loaded_paths,
                            raw,
                        )
                    {
                        let mut fields = vec![
                            ("Path", attachment.path),
                            ("Type", attachment.kind.to_string()),
                            ("MIME", attachment.mime),
                            ("Size", format!("{} bytes", attachment.size_bytes)),
                        ];
                        if let Some(filename) = attachment.filename {
                            fields.push(("Filename", filename));
                        }
                        if let Some(width) = attachment.width {
                            fields.push(("Width", width.to_string()));
                        }
                        if let Some(height) = attachment.height {
                            fields.push(("Height", height.to_string()));
                        }
                        if let Some(duration) = attachment.duration_ms {
                            fields.push(("Duration", format!("{duration} ms")));
                        }
                        if let Some(page_count) = attachment.page_count {
                            fields.push(("Pages", page_count.to_string()));
                        }
                        blocks.push(Self::details_block("attachment", "Attachment", &fields));
                    }
                    if truncated {
                        blocks.push(Self::markdown_block("read-status", "_Preview truncated._"));
                    }
                    if loaded_paths.is_empty() && !has_preview && !has_attachment {
                        blocks.push(Self::markdown_block(
                            "read-empty",
                            "### Read result\nNo file content returned.",
                        ));
                    }
                }
                ToolPayloadOutput::Glob { paths, .. } => {
                    let facts = raw
                        .payload
                        .as_ref()
                        .and_then(Value::as_object)
                        .map(FileSearchResultFacts::glob)
                        .unwrap_or_default();
                    let visible_paths = paths.iter().take(Self::GENERIC_MAX_ROWS);
                    let mut lines = vec![format!(
                        "### {}",
                        facts.count_text().unwrap_or_else(|| "Matches".into())
                    )];
                    lines.extend(visible_paths.map(|path| format!("- `{path}`")));
                    if paths.len() > Self::GENERIC_MAX_ROWS {
                        lines.push(format!(
                            "_Showing the first {} of {} paths._",
                            Self::GENERIC_MAX_ROWS,
                            paths.len()
                        ));
                    }
                    if facts.truncated {
                        lines.push("_Results truncated._".into());
                    }
                    blocks.push(Self::markdown_block("matches", lines.join("\n")));
                }
                ToolPayloadOutput::Grep {
                    results,
                    records,
                    note,
                    ..
                } => {
                    let facts = raw
                        .payload
                        .as_ref()
                        .and_then(Value::as_object)
                        .map(FileSearchResultFacts::grep)
                        .unwrap_or_default();
                    let structured = !records.is_empty();
                    let rows = if structured {
                        records
                            .iter()
                            .map(|record| {
                                use super::payload::GrepRecord;
                                match record {
                                    GrepRecord::Line {
                                        path,
                                        line,
                                        text,
                                        matched,
                                        text_truncated,
                                    } => vec![
                                        path.clone(),
                                        line.to_string(),
                                        if *matched { "match" } else { "context" }.into(),
                                        format!(
                                            "{text}{}",
                                            if *text_truncated {
                                                "… [line shortened]"
                                            } else {
                                                ""
                                            }
                                        ),
                                    ],
                                    GrepRecord::File { path } => vec![
                                        path.clone(),
                                        String::new(),
                                        "file".into(),
                                        String::new(),
                                    ],
                                    GrepRecord::Count {
                                        path,
                                        count,
                                        complete,
                                    } => vec![
                                        path.clone(),
                                        String::new(),
                                        "count".into(),
                                        format!(
                                            "{count}{}",
                                            if *complete { "" } else { "+ (partial)" }
                                        ),
                                    ],
                                }
                            })
                            .map(|row| row.into_iter().map(Value::String).collect())
                            .collect()
                    } else {
                        Self::grep_rows(results.as_slice())
                    };
                    if let Some(table) = Self::table_block(
                        "matches",
                        if structured {
                            vec!["Path", "Line", "Kind", "Match / count"]
                        } else {
                            vec!["Path", "Line", "Column", "Match"]
                        },
                        rows,
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "matches",
                            format!(
                                "### {}\n{}",
                                facts.count_text().unwrap_or_else(|| "Matches".into()),
                                if facts.scan_complete == Some(false) {
                                    "No matches in the searched portion; search is incomplete."
                                } else {
                                    "No lines matched."
                                },
                            ),
                        ));
                    }
                    let mut status_lines = Vec::new();
                    if !structured
                        && facts
                            .count
                            .is_some_and(|matches| matches > results.len() as u64)
                    {
                        status_lines.push(format!(
                            "_Showing {} of {} matches._",
                            results.len(),
                            facts.count.unwrap_or_default()
                        ));
                    }
                    if facts.truncated {
                        status_lines.push("_Results truncated._".to_owned());
                    }
                    if let Some(note) = note {
                        status_lines.push(note);
                    }
                    if !status_lines.is_empty() {
                        blocks.push(Self::markdown_block(
                            "matches-status",
                            status_lines.join("\n"),
                        ));
                    }
                }
                ToolPayloadOutput::ToolSearch { results } => {
                    let values = results
                        .iter()
                        .map(|result| format!("`{result}`"))
                        .collect::<Vec<_>>();
                    if let Some(block) = Self::list_block("tools", "Available tools", &values) {
                        blocks.push(block);
                    } else {
                        blocks.push(Self::markdown_block("tools", "No matching tools."));
                    }
                }
                ToolPayloadOutput::AskUser { answers, timed_out } => {
                    let rows = answers
                        .iter()
                        .map(|(question, values)| {
                            vec![
                                Value::String(question.clone()),
                                Value::String(if values.is_empty() {
                                    "—".to_owned()
                                } else {
                                    Self::bounded_generic_text(values.join(", ").as_str())
                                }),
                            ]
                        })
                        .collect::<Vec<_>>();
                    if let Some(table) =
                        Self::table_block("answers", vec!["Question", "Answer"], rows)
                    {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "answers",
                            "### Answers\nNo answers were recorded.",
                        ));
                    }
                    if timed_out {
                        blocks.push(Self::markdown_block(
                            "answers-status",
                            "_The request timed out._",
                        ));
                    }
                }
                ToolPayloadOutput::Shell {
                    action,
                    output_resource,
                    terminal,
                    dropped_bytes,
                    shell,
                    background,
                    ready,
                    process_id,
                    status,
                    output,
                    description,
                    events,
                    processes,
                    last_seq,
                    next_event_offset,
                    has_more,
                    dropped_lines,
                    exit_code,
                    completion_reason,
                } => {
                    if output_resource.is_none() {
                        if let Some(screen) = terminal {
                            blocks.push(ViewBlock::Log {
                                id: Some("terminal-screen".into()),
                                stream: agena_domain::CommandOutputStream::Stdout,
                                text: Self::bounded_human_text(&screen.text),
                            });
                        } else if matches!(
                            action.as_str(),
                            "open" | "read" | "wait" | "write" | "resize" | "signal"
                        ) {
                            if background {
                                blocks.extend(Self::event_log_blocks(&events));
                            }
                            if let Some(output) = output.filter(|text| !text.is_empty()) {
                                blocks.push(ViewBlock::Log {
                                    id: Some("terminal-output".into()),
                                    stream: agena_domain::CommandOutputStream::Stdout,
                                    text: Self::bounded_human_text(
                                        &super::terminal_tool::display_output(&output),
                                    ),
                                });
                            }
                        } else if matches!(action.as_str(), "run" | "exec" | "spawn" | "watch") {
                            let event_stdout = events
                                .iter()
                                .filter(|event| {
                                    matches!(event.stream, agena_domain::ProcessStream::Stdout)
                                })
                                .map(|event| event.line.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            let stdout = output
                                .map(|output| Self::bounded_human_text(&output))
                                .unwrap_or_else(|| {
                                    if !raw.text_content().is_empty() {
                                        Self::bounded_human_text(raw.text_content())
                                    } else {
                                        Self::bounded_human_text(event_stdout.as_str())
                                    }
                                });
                            let command = command
                                .filter(|command| !command.trim().is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("shell {action}"));
                            let stderr = events
                                .iter()
                                .filter(|event| {
                                    matches!(event.stream, agena_domain::ProcessStream::Stderr)
                                })
                                .map(|event| event.line.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            blocks.push(ViewBlock::Command {
                                id: Some("command".into()),
                                command,
                                cwd: cwd.map(str::to_owned),
                                exit_code,
                                stdout,
                                stderr: Self::bounded_human_text(stderr.as_str()),
                            });
                        } else {
                            blocks.extend(Self::event_log_blocks(&events));
                            if blocks
                                .iter()
                                .all(|block| block.block_id() != Some("stdout"))
                                && let Some(output) = output
                                && !output.trim().is_empty()
                            {
                                blocks.push(ViewBlock::Log {
                                    id: Some("stdout".into()),
                                    stream: agena_domain::CommandOutputStream::Stdout,
                                    text: Self::bounded_human_text(output.as_str()),
                                });
                            }
                        }
                    }
                    let mut fields = vec![("Action", action.clone())];
                    if let Some(resource) = output_resource {
                        blocks.push(ViewBlock::Content {
                            id: "output".into(),
                            resource,
                            format: agena_domain::ContentFormat::Plain,
                        });
                    }
                    if let Some(reason) = completion_reason {
                        fields.push(("Completion", reason));
                    }
                    if dropped_bytes > 0 {
                        fields.push(("Dropped bytes", dropped_bytes.to_string()));
                    }
                    if let Some(metadata) = raw
                        .payload
                        .as_ref()
                        .and_then(|payload| payload.get("metadata"))
                    {
                        for (label, flag, count) in [
                            (
                                "Stdout capture",
                                "stdout_capture_truncated",
                                "stdout_observed_bytes",
                            ),
                            (
                                "Stderr capture",
                                "stderr_capture_truncated",
                                "stderr_observed_bytes",
                            ),
                        ] {
                            if metadata[flag].as_str() == Some("true") {
                                let description = metadata[count].as_str().map_or_else(
                                    || "truncated".into(),
                                    |count| format!("truncated · {count} bytes observed"),
                                );
                                fields.push((label, description));
                            }
                        }
                    }
                    if let Some(shell) = shell {
                        fields.push(("Shell", shell.to_string()));
                    }
                    if ready {
                        fields.push(("Service", "ready; process may continue running".to_owned()));
                    }
                    if background {
                        fields.push(("Background", "yes".to_owned()));
                    }
                    if let Some(status) = status {
                        fields.push(("Status", status.to_string()));
                    }
                    if let Some(process_id) = process_id {
                        fields.push(("Process", process_id));
                    }
                    if next_event_offset != 0 {
                        fields.push((
                            "Continue event bytes",
                            format!("since_seq={last_seq}, event_offset={next_event_offset}"),
                        ));
                    }
                    if last_seq > 0 {
                        fields.push(("Last event", last_seq.to_string()));
                    }
                    if let Some(description) = description {
                        fields.push(("Description", description));
                    }
                    if has_more {
                        fields.push(("Events", "more available".into()));
                    }
                    if dropped_lines > 0 {
                        fields.push(("Dropped lines", dropped_lines.to_string()));
                    }
                    if fields.iter().any(|(_, value)| !value.trim().is_empty()) {
                        blocks.push(Self::details_block("process-meta", "Process", &fields));
                    }
                    if let Some(table) = Self::table_block(
                        "processes",
                        vec!["ID", "Status", "Command", "Exit", "Buffered", "Dropped"],
                        Self::process_rows(&processes),
                    ) {
                        blocks.push(table);
                    } else if action == "list"
                        || (action == "logs"
                            && !blocks
                                .iter()
                                .any(|block| matches!(block, ViewBlock::Log { .. })))
                    {
                        blocks.push(Self::markdown_block(
                            "processes",
                            match action.as_str() {
                                "list" => "### Processes\nNo active processes.",
                                "logs" => "### Processes\nNo process events returned.",
                                "stop" => "### Processes\nNo process record returned.",
                                _ => unreachable!(),
                            },
                        ));
                    }
                }
                ToolPayloadOutput::Monitor {
                    action,
                    monitor_id,
                    status,
                    output,
                    processes,
                    last_seq,
                    exit_code,
                    completion_reason,
                } => {
                    if let Some(output) = output.filter(|output| !output.trim().is_empty()) {
                        blocks.push(ViewBlock::Log {
                            id: Some("monitor-output".into()),
                            stream: agena_domain::CommandOutputStream::Stdout,
                            text: Self::bounded_human_text(output.as_str()),
                        });
                    } else if !raw.text_content().trim().is_empty() {
                        blocks.push(ViewBlock::Log {
                            id: Some("monitor-output".into()),
                            stream: agena_domain::CommandOutputStream::Stdout,
                            text: Self::bounded_human_text(raw.text_content()),
                        });
                    }
                    let mut fields = vec![("Action", action)];
                    if let Some(monitor_id) = monitor_id {
                        fields.push(("Monitor", monitor_id));
                    }
                    if let Some(status) = status {
                        fields.push(("Status", status.to_string()));
                    }
                    if last_seq > 0 {
                        fields.push(("Last event", last_seq.to_string()));
                    }
                    if let Some(completion_reason) = completion_reason {
                        fields.push(("Completion", completion_reason));
                    }
                    if let Some(exit_code) = exit_code {
                        fields.push(("Exit", exit_code.to_string()));
                    }
                    if let Some(block) =
                        Self::details_block_if_nonempty("monitor-meta", "Monitor", &fields)
                    {
                        blocks.push(block);
                    }
                    if let Some(table) = Self::table_block(
                        "processes",
                        vec!["ID", "Status", "Command", "Exit", "Buffered", "Dropped"],
                        Self::process_rows(&processes),
                    ) {
                        blocks.push(table);
                    }
                }
                ToolPayloadOutput::WebFetch {
                    url,
                    markdown,
                    summary,
                    truncated,
                    cached,
                    status,
                } => {
                    let mut lines = vec![format!("### [{url}]({url})")];
                    lines.push(format!("- **HTTP status**: `{status}`"));
                    lines.push(format!("- **Cached**: `{cached}`"));
                    if truncated {
                        lines.push("- **Source**: _truncated_".into());
                    }
                    if let Some(object) = raw.payload.as_ref().and_then(Value::as_object) {
                        let mut fields = vec![("Page ID", Self::object_text(object, "page_id"))];
                        fields.extend(Self::body_range_fields(object));
                        if let Some(block) = Self::details_block_if_nonempty(
                            "web-fetch-range",
                            "Page range",
                            &fields,
                        ) {
                            blocks.push(block);
                        }
                    }
                    if let Some(summary) = summary {
                        lines.push(String::new());
                        lines.push(Self::bounded_human_text(&summary));
                    }
                    if let Some(markdown) = markdown {
                        lines.push(String::new());
                        // The fetched document is already Markdown. Keep it in
                        // the Markdown block so headings, links, and lists stay
                        // readable in both TUI and Web.
                        lines.push(Self::bounded_human_text(&markdown));
                    }
                    blocks.push(Self::markdown_block("web-fetch", lines.join("\n")));
                }
                ToolPayloadOutput::WebSearch {
                    query,
                    backend,
                    results,
                } => {
                    blocks.push(Self::details_block(
                        "search-meta",
                        "Search",
                        &[("Query", query), ("Backend", backend)],
                    ));
                    let items: Vec<WebSearchResult> = results;
                    if items.is_empty() {
                        blocks.push(Self::markdown_block(
                            "search",
                            "### Search results\nNo web search results.",
                        ));
                    } else {
                        blocks.push(ViewBlock::SearchResults {
                            id: Some("search".into()),
                            total: Some(items.len() as u64),
                            items,
                        });
                    }
                }
                ToolPayloadOutput::CronCreate { id, next_fire_at } => {
                    blocks.push(Self::details_block(
                        "cron",
                        "Cron job created",
                        &[("ID", id), ("Next run", next_fire_at.unwrap_or_default())],
                    ));
                }
                ToolPayloadOutput::CronList { jobs } => {
                    if let Some(table) = Self::table_block(
                        "cron-jobs",
                        Self::cron_columns(),
                        Self::cron_job_rows(&jobs),
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block("cron-jobs", "No scheduled jobs."));
                    }
                }
                ToolPayloadOutput::CronDelete { id, removed } => {
                    blocks.push(Self::details_block(
                        "cron",
                        "Cron job deleted",
                        &[("ID", id), ("Removed", removed.to_string())],
                    ));
                }
                ToolPayloadOutput::CronUpdate { job } => {
                    blocks.push(Self::details_block(
                        "cron",
                        "Cron job updated",
                        &[
                            ("ID", job.id.clone()),
                            (
                                "Status",
                                if job.paused {
                                    "paused".into()
                                } else {
                                    "active".into()
                                },
                            ),
                        ],
                    ));
                    if let Some(table) = Self::table_block(
                        "cron-job",
                        Self::cron_columns(),
                        Self::cron_job_rows(&[job]),
                    ) {
                        blocks.push(table);
                    }
                }
                ToolPayloadOutput::CronPause { job } => {
                    blocks.push(Self::details_block(
                        "cron",
                        "Cron job paused",
                        &[("ID", job.id.clone())],
                    ));
                    if let Some(table) = Self::table_block(
                        "cron-job",
                        Self::cron_columns(),
                        Self::cron_job_rows(&[job]),
                    ) {
                        blocks.push(table);
                    }
                }
                ToolPayloadOutput::CronResume { job } => {
                    blocks.push(Self::details_block(
                        "cron",
                        "Cron job resumed",
                        &[("ID", job.id.clone())],
                    ));
                    if let Some(table) = Self::table_block(
                        "cron-job",
                        Self::cron_columns(),
                        Self::cron_job_rows(&[job]),
                    ) {
                        blocks.push(table);
                    }
                }
                ToolPayloadOutput::CronHistory { entries } => {
                    if let Some(table) = Self::table_block(
                        "cron-history",
                        vec![
                            "Job",
                            "Triggered",
                            "Status",
                            "Attempt",
                            "Delivery",
                            "Session",
                            "Issue",
                        ],
                        Self::cron_run_rows(&entries),
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block("cron-history", "No run history."));
                    }
                }
                ToolPayloadOutput::LspDefinition(result)
                | ToolPayloadOutput::LspImplementation(result)
                | ToolPayloadOutput::LspReferences(result) => {
                    blocks.extend(Self::lsp_location_blocks(
                        &agena_tool::normalized_tool_identity(tool_name),
                        result.locations,
                        result.total_locations,
                        result.truncated,
                    ))
                }
                ToolPayloadOutput::LspHover(result) => {
                    blocks.push(Self::markdown_block(
                        "hover",
                        result.contents.as_deref().map_or_else(
                            || "No hover information.".into(),
                            Self::bounded_human_text,
                        ),
                    ));
                    if result.truncated {
                        blocks.push(Self::markdown_block(
                            "lsp-hover-status",
                            "Hover information truncated.",
                        ));
                    }
                }
                ToolPayloadOutput::LspDiagnostics(result) => {
                    let entries = result
                        .entries
                        .into_iter()
                        .map(Value::String)
                        .collect::<Vec<_>>();
                    blocks.extend(Self::lsp_diagnostic_blocks(
                        "diagnostics",
                        &entries,
                        &result.state,
                        result.total_diagnostics,
                        result.truncated,
                    ));
                }
                ToolPayloadOutput::LspStart(_)
                | ToolPayloadOutput::LspStop(_)
                | ToolPayloadOutput::LspSymbols { .. }
                | ToolPayloadOutput::LspDiagnosticsMany { .. } => {
                    if let Some(payload) = raw.payload.as_ref() {
                        blocks.extend(Self::generic_payload_blocks(payload, "lsp-results", false));
                    }
                }
            }
        }

        if !discovery_text_projected {
            Self::append_unrendered_payload_text(&mut blocks, raw);
        }
        Self::raw_media_blocks(&mut blocks, raw);
        Self::raw_attachment_blocks(&mut blocks, raw);
        Self::raw_flags(&mut blocks, raw);
        blocks
    }
}

impl BuiltinHumanRenderer {
    fn compact_blocks(mut blocks: Vec<ViewBlock>) -> Vec<ViewBlock> {
        for block in &mut blocks {
            if let ViewBlock::Table { columns, rows, .. } = block {
                let keep = columns
                    .iter()
                    .enumerate()
                    .filter_map(|(index, label)| {
                        (!Self::technical_field(label)
                            && rows.iter().any(|row| {
                                row.get(index).is_some_and(|value| match value {
                                    Value::Null => false,
                                    Value::String(text) => !text.trim().is_empty(),
                                    Value::Array(items) => !items.is_empty(),
                                    Value::Object(fields) => !fields.is_empty(),
                                    _ => true,
                                })
                            }))
                        .then_some(index)
                    })
                    .collect::<Vec<_>>();
                *columns = keep.iter().map(|&index| columns[index].clone()).collect();
                for row in rows {
                    *row = keep
                        .iter()
                        .map(|&index| row.get(index).cloned().unwrap_or(Value::Null))
                        .collect();
                }
            }
        }
        blocks.retain(|block| match block {
            ViewBlock::Table { columns, rows, .. } => !columns.is_empty() && !rows.is_empty(),
            ViewBlock::Markdown { id: Some(id), text } if id == "provider-meta" => {
                // The operation title already names the provider action. Drop
                // only its empty metadata heading, after the specific result
                // has been classified and media blocks have been appended.
                // Removing it earlier would trigger the generic JSON fallback.
                let mut lines = text.lines().filter(|line| !line.trim().is_empty());
                !matches!(
                    (lines.next(), lines.next()),
                    (Some(title), None) if title.trim_start().starts_with("### ")
                )
            }
            _ => true,
        });
        blocks
    }
}

impl ToolHumanRenderer for BuiltinHumanRenderer {
    fn render_human(
        &self,
        _ctx: &RenderContext,
        raw: &RawOutput,
    ) -> Result<Vec<ViewBlock>, RenderError> {
        if agena_domain::is_inline_ui_prepare_tool(&self.tool_name)
            && Self::inline_reply_model(&self.tool_name, raw).is_some()
        {
            return Ok(vec![ViewBlock::Text {
                id: Some("inline-ui-prepared".into()),
                text: "Prepared rich content for a reference in the answer. No content is displayed by this tool call.".into(),
            }]);
        }
        if let Some(blocks) = Self::external_agent_blocks(raw) {
            return Ok(blocks);
        }
        let output = match ToolOutput::from_json_payload(raw.payload.as_ref()) {
            Ok(output) => output,
            Err(_) => return Ok(Self::compact_blocks(Self::fallback(raw))),
        };
        let blocks = Self::structured_blocks(
            &self.tool_name,
            raw,
            &output,
            self.command.as_deref(),
            self.cwd.as_deref(),
        );
        if blocks.is_empty() {
            return Ok(Self::compact_blocks(Self::fallback(raw)));
        }
        Ok(Self::compact_blocks(blocks))
    }
}

#[cfg(test)]
mod projection_regression_tests {
    use super::*;

    fn render(tool: &str, payload: Value) -> Vec<ViewBlock> {
        let raw = RawOutput {
            payload: Some(payload.clone()),
            ..Default::default()
        };
        let blocks = BuiltinHumanRenderer::new(tool)
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert_eq!(raw.payload, Some(payload));
        blocks
    }

    fn text_for<'a>(blocks: &'a [ViewBlock], id: &str) -> &'a str {
        blocks
            .iter()
            .find(|block| block.block_id() == Some(id))
            .and_then(ViewBlock::text_value)
            .unwrap()
    }

    #[test]
    fn generic_views_redact_depth_cutoffs_mixed_lists_and_table_cells() {
        let payload = json!({
            "details": {"outer": {"inner": {"authorization": "depth-canary", "label": "depth visible"}}},
            "rows": [
                {"details": "scalar row"},
                {"details": {"x-api-key": "table-canary", "label": "cell visible"}},
            ],
            "mixed": ["text", {"result": {"accessToken": "list-canary", "label": "list visible"}}],
            "settings": [{"path": null, "key": "providers.example.api_key", "value": "path-canary"}],
        });
        for payload in [payload.clone(), json!({"text": payload.to_string()})] {
            let encoded = serde_json::to_string(&render("plugin.operation", payload)).unwrap();
            for canary in ["depth-canary", "table-canary", "list-canary", "path-canary"] {
                assert!(!encoded.contains(canary), "{encoded}");
            }
            for label in [
                "depth visible",
                "cell visible",
                "list visible",
                "scalar row",
                "[redacted]",
            ] {
                assert!(encoded.contains(label), "{encoded}");
            }
        }

        let blocks = render(
            "web.fetch_many",
            json!({
                "results": [{"url": "https://example.test/", "error": {
                    "message": "fetch failed", "context": {"password": "typed-table-canary"}
                }}]
            }),
        );
        let encoded = serde_json::to_string(&blocks).unwrap();
        assert!(encoded.contains("fetch failed") && encoded.contains("[redacted]"));
        assert!(!encoded.contains("typed-table-canary"));
    }

    #[test]
    fn readable_web_and_browser_bodies_use_the_document_budget() {
        let body = format!("# Start\n{}\n## Last heading", "界".repeat(5_000));
        let page = json!({"markdown": body, "page_id": "page-1", "next_offset": 5024});
        let cases = [
            ("web.fetch", page.clone(), "web-fetch-content"),
            ("web.read", page.clone(), "web-fetch-content"),
            (
                "web.fetch_many",
                json!({"results": [{"page": page}]}),
                "web-batch-content-0",
            ),
            (
                "browser.snapshot",
                json!({"snapshot": {"text": body}}),
                "browser-text",
            ),
        ];
        for (tool, payload, id) in cases {
            let blocks = render(tool, payload);
            assert!(text_for(&blocks, id).ends_with(&body), "{tool}");
        }
    }

    #[test]
    fn page_view_truncation_keeps_the_producers_continuation_offset() {
        let body = format!("# First\n{}\n## Last", "界".repeat(16_000));
        let link = format!("https://example.test/{}", "x".repeat(1800));
        let blocks = render(
            "web.read",
            json!({
                "page_id": "page-1", "returned_chars": body.chars().count(), "next_offset": 17000,
                "truncated": false, "markdown": body, "links": [link],
                "text": format!("Page ID: page-1\n{body}"),
            }),
        );
        let preview = text_for(&blocks, "web-fetch-content");
        assert!(preview.starts_with("# First") && preview.ends_with("## Last"));
        assert!(preview.contains("middle truncated in this view"));
        assert!(text_for(&blocks, "web-fetch-meta").contains("**Next page offset**: 17000"));
        assert!(text_for(&blocks, "web-fetch-links").contains(&link));
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("output-text"))
        );

        let blocks = render(
            "memory.get",
            json!({
                "name": "memory-1", "body": body,
                "body_range": {"returned_chars": 16018, "next_offset": 17000},
            }),
        );
        assert!(text_for(&blocks, "memory-meta").contains("**Next page offset**: 17000"));
        assert!(text_for(&blocks, "memory-body").contains("middle truncated in this view"));
    }

    #[test]
    fn typed_lsp_views_report_hover_and_location_truncation() {
        let blocks = render(
            "lsp.hover",
            json!({"contents":"hover result","truncated":true}),
        );
        assert_eq!(text_for(&blocks, "hover"), "hover result");
        assert_eq!(
            text_for(&blocks, "lsp-hover-status"),
            "Hover information truncated."
        );
        for (tool, id, label) in [
            ("lsp.definition", "definitions-status", "Definitions"),
            (
                "lsp.implementation",
                "implementations-status",
                "Implementations",
            ),
            ("lsp.references", "references-status", "References"),
        ] {
            let blocks = render(
                tool,
                json!({
                    "locations":["sample.rs:7:1"],"total_locations":3,"truncated":true,
                }),
            );
            assert_eq!(
                text_for(&blocks, id),
                format!("{label} truncated. Showing 1 of 3.")
            );
        }
    }

    #[test]
    fn structured_realtime_transcripts_render_as_a_body() {
        for tool in ["chatgpt.realtime", "gemini.realtime"] {
            let blocks = render(
                tool,
                json!({"transcript":"Voice transcript","completed":true}),
            );
            assert_eq!(text_for(&blocks, "provider-transcript"), "Voice transcript");
        }
    }
}

#[cfg(test)]
mod attachment_output_tests {
    use super::*;

    #[test]
    fn generated_images_render_media_without_redundant_attachment_metadata() {
        let raw: RawOutput = serde_json::from_value(json!({
            "payload": {"text": "Generated image"},
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "image.png",
                "source": {"source": "local_path", "path": "/generated/image.png"},
                "size_bytes": 2401099,
            }],
        }))
        .unwrap();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, ViewBlock::Media { .. }))
                .count(),
            1,
        );
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert!(blocks.iter().any(|block| matches!(block,
            ViewBlock::Markdown { text, .. } if text.contains("Generated image")
        )));
        assert_eq!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .map(|text| text.matches("Generated image").count())
                .sum::<usize>(),
            1,
            "the text payload must not also appear in a Details/Text block",
        );
    }

    #[test]
    fn fallback_keeps_distinct_details_but_displays_its_text_only_once() {
        for payload in [
            json!("A rose in a vase"),
            json!({"text": "A rose in a vase"}),
        ] {
            let raw = RawOutput {
                payload: Some(payload),
                ..Default::default()
            };
            let blocks = BuiltinHumanRenderer::new("image_generation")
                .render_human(&RenderContext::default(), &raw)
                .unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].text_value(), Some("A rose in a vase"));
        }

        let raw = RawOutput {
            payload: Some(json!({
                "text": "A rose in a vase",
                "description": "The provider revised the lighting",
                "warning": "The requested dimensions were adjusted",
                "width": 1024,
                "revision": {"text": "A different, earlier description"},
            })),
            ..Default::default()
        };
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        let text = blocks
            .iter()
            .filter_map(ViewBlock::text_value)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.matches("A rose in a vase").count(), 1);
        assert!(text.contains("The provider revised the lighting"));
        assert!(text.contains("The requested dimensions were adjusted"));
        assert!(text.contains("1024"));
        assert!(text.contains("A different, earlier description"));
        assert_eq!(raw, original, "deduplication is presentation-only");
    }

    #[test]
    fn unavailable_attachments_keep_their_explanation() {
        let raw: RawOutput = serde_json::from_value(json!({
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "missing.png",
                "source": {"source": "unavailable", "reason": "Original bytes expired"},
            }],
        }))
        .unwrap();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(
            blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert!(blocks.iter().any(|block| matches!(block,
            ViewBlock::Markdown { text, .. } if text.contains("Original bytes expired")
        )));
    }
}

#[cfg(test)]
mod read_attachment_output_tests {
    use super::*;

    const PATH: &str = "ai-drawings/watercolor-cat.png";
    const HASH: &str = "732d6bec7729d4b2ca21b1c8e0cf68b4037177199c80ceb8232263555070ff28";

    fn read_media_result() -> RawOutput {
        serde_json::from_value(json!({
            "payload": {
                "read_info": {"path": PATH, "sha256": HASH, "delivery": "model_input"},
                "loaded_paths": [PATH],
                "attachment": {
                    "path": PATH, "kind": "image", "mime": "image/png",
                    "filename": "watercolor-cat.png", "size_bytes": 1690348,
                    "width": 1254, "height": 1254,
                },
            },
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "watercolor-cat.png",
                "size_bytes": 1690348, "sha256": HASH, "width": 1254, "height": 1254,
                "source": {"source": "url", "url": "agena:media:v1:7b7d"},
            }],
        }))
        .unwrap()
    }

    fn render(raw: &RawOutput) -> Vec<ViewBlock> {
        BuiltinHumanRenderer::new("fs.read_media")
            .render_human(&RenderContext::default(), raw)
            .unwrap()
    }

    fn has_read_metadata(blocks: &[ViewBlock]) -> bool {
        blocks
            .iter()
            .any(|block| block.block_id() == Some("attachment"))
    }

    #[test]
    fn matching_immutable_read_media_keeps_path_and_preview_without_metadata_list() {
        let mut raw = read_media_result();
        assert_eq!(
            render(&raw)
                .iter()
                .filter_map(ViewBlock::block_id)
                .collect::<Vec<_>>(),
            ["loaded-paths", "media"],
            "a normal immutable media read is one path and one preview",
        );
        // Other Read output remains useful even when its attachment facts are
        // represented by a media card instead of the old metadata list.
        let payload = raw.payload.as_mut().unwrap();
        payload["preview"] = json!("A separate readable note");
        payload["truncated"] = json!(true);
        let original = raw.clone();
        let blocks = render(&raw);
        assert!(!has_read_metadata(&blocks), "{blocks:?}");
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, ViewBlock::Media { .. }))
                .count(),
            1
        );
        let paths = blocks
            .iter()
            .find(|block| block.block_id() == Some("loaded-paths"))
            .and_then(ViewBlock::text_value)
            .unwrap();
        assert!(paths.contains(PATH));
        let text = blocks
            .iter()
            .filter_map(ViewBlock::text_value)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("A separate readable note"));
        assert!(text.contains("Preview truncated"));
        assert!(
            !text.contains("**MIME**") && !text.contains("**Size**") && !text.contains("**Width**")
        );
        assert_eq!(
            raw, original,
            "presentation never rewrites the stored result"
        );
    }

    #[test]
    fn read_metadata_keeps_distinct_or_unidentified_attachment_facts() {
        let mut cases = Vec::new();
        let mut raw = read_media_result();
        raw.attachments[0].sha256 = Some("a".repeat(64));
        cases.push(("different content", raw));
        let mut raw = read_media_result();
        raw.attachments[0].filename = Some("different.png".into());
        cases.push(("different filename", raw));
        let mut raw = read_media_result();
        raw.attachments[0].width = Some(1024);
        cases.push(("different dimensions", raw));
        let mut raw = read_media_result();
        raw.attachments[0].size_bytes = Some(42);
        cases.push(("different size", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["loaded_paths"] = json!([]);
        cases.push(("path is not shown elsewhere", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"]["path"] = json!("another/image.png");
        cases.push(("hash belongs to another read", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"]["sha256"] = Value::Null;
        cases.push(("no immutable identity", raw));
        for (reason, raw) in cases {
            let blocks = render(&raw);
            assert!(has_read_metadata(&blocks), "{reason}: {blocks:?}");
            assert!(
                blocks
                    .iter()
                    .any(|block| matches!(block, ViewBlock::Media { .. }))
            );
        }
    }

    #[test]
    fn unavailable_provider_only_and_descriptor_only_reads_keep_metadata() {
        for source in [
            AttachmentSource::Unavailable {
                reason: "Original bytes expired".into(),
            },
            AttachmentSource::FileId {
                file_id: "provider-file-123".into(),
            },
            AttachmentSource::ProviderData {
                route: "provider-only".into(),
                data: "AA==".into(),
            },
            AttachmentSource::Url {
                url: "unknown:provider-file-123".into(),
            },
            AttachmentSource::Base64 {
                data: String::new(),
            },
        ] {
            let mut raw = read_media_result();
            raw.attachments[0].source = source;
            let original = raw.clone();
            assert!(
                has_read_metadata(&render(&raw)),
                "{:?}",
                raw.attachments[0].source
            );
            assert_eq!(raw, original);
        }
        let mut raw = read_media_result();
        raw.attachments.clear();
        let blocks = render(&raw);
        assert!(has_read_metadata(&blocks));
        assert!(
            !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Media { .. }))
        );
    }

    #[test]
    fn local_read_media_card_requires_the_exact_visible_path() {
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"] = Value::Null;
        raw.attachments[0].sha256 = None;
        raw.attachments[0].source = AttachmentSource::LocalPath { path: PATH.into() };
        assert!(!has_read_metadata(&render(&raw)));
        raw.attachments[0].source = AttachmentSource::LocalPath {
            path: "another-directory/watercolor-cat.png".into(),
        };
        assert!(
            has_read_metadata(&render(&raw)),
            "a shared filename is not a shared path"
        );
    }
}

#[cfg(test)]
mod provider_metadata_tests {
    use super::*;

    #[test]
    fn provider_metadata_does_not_repeat_the_image_operation_title_without_facts() {
        let raw: RawOutput = serde_json::from_value(json!({
            "payload": {
                "provider": "chatgpt",
                "pending": false,
                "continuation_required": false,
                "response": {"response": {"data": [{"b64_json": "[saved as attachment]"}]}},
            },
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "image.png",
                "source": {"source": "local_path", "path": "/generated/image.png"},
                "size_bytes": 2401099,
            }],
        }))
        .unwrap();
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("chatgpt.image_generate")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(
            matches!(blocks.as_slice(), [ViewBlock::Media { .. }]),
            "the image must remain without a repeated title or generic payload fallback: {blocks:?}",
        );
        assert_eq!(raw, original, "the durable output is unchanged");

        // This rule belongs only to the generated provider metadata block;
        // a plugin's intentional standalone heading must retain its content.
        let custom =
            BuiltinHumanRenderer::compact_blocks(vec![BuiltinHumanRenderer::markdown_block(
                "custom-heading",
                "### A useful section",
            )]);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].text_value(), Some("### A useful section"));
    }

    #[test]
    fn provider_metadata_keeps_status_model_and_continuation_facts() {
        let raw = RawOutput {
            payload: Some(json!({
                "provider": "chatgpt",
                "model": "image-model-test",
                "status": "failed",
                "continuation_required": true,
            })),
            ..Default::default()
        };
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("chatgpt.image_generate")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        let metadata = blocks
            .iter()
            .find(|block| block.block_id() == Some("provider-meta"))
            .and_then(ViewBlock::text_value)
            .expect("provider metadata with useful fields remains visible");
        assert!(metadata.contains("**Status**: failed"));
        assert!(metadata.contains("**Model**: ` image-model-test `"));
        assert!(metadata.contains("**Continuation required**: true"));
        assert_eq!(raw, original, "the durable output is unchanged");
    }
}

#[cfg(test)]
mod terminal_output_tests {
    use super::*;

    fn result(resource: Option<agena_domain::ContentRef>) -> RawOutput {
        RawOutput {
            payload: Some(json!({
                "action": "open", "output_resource": resource,
                "output": "1\r\n2\r\n", "terminal": {
                    "rows": 24, "cols": 80, "cursor_row": 2, "cursor_col": 0,
                    "cursor_visible": true, "alternate_screen": false,
                    "bracketed_paste": false, "application_cursor": false,
                    "text": "1\n2", "truncated": false
                }
            })),
            ..Default::default()
        }
    }

    #[test]
    fn native_terminal_resource_replaces_inline_screen_and_raw_output() {
        let resource = agena_domain::ContentRef {
            resource_id: agena_domain::ContentId::new(),
            kind: agena_domain::ContentKind::Terminal,
        };
        let blocks = BuiltinHumanRenderer::new("shell.open")
            .render_human(&RenderContext::default(), &result(Some(resource.clone())))
            .unwrap();
        assert_eq!(blocks.iter().filter(|block| matches!(block, ViewBlock::Content { resource: value, .. } if value == &resource)).count(), 1);
        assert!(
            !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Log { .. } | ViewBlock::Command { .. }))
        );
    }

    #[test]
    fn inline_terminal_screen_does_not_repeat_escaped_crlf_output() {
        let blocks = BuiltinHumanRenderer::new("shell.open")
            .render_human(&RenderContext::default(), &result(None))
            .unwrap();
        let logs = blocks
            .iter()
            .filter_map(|block| match block {
                ViewBlock::Log { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(logs, vec!["1\n2"]);
    }
}

#[cfg(test)]
mod inline_ui_tests {
    use super::*;
    #[test]
    fn inline_ui_prepare_returns_a_body_reference_without_auto_displaying_ui() {
        let reference = "ui_123_0123456789abcdef0123456789abcdef";
        let document: Value =
            serde_json::from_str(include_str!("../../../../examples/inline-ui/reply.json"))
                .unwrap();
        let raw = RawOutput {
            payload: Some(
                json!({"inline_ui_prepared":{"reference":reference,"document":document}}),
            ),
            ..Default::default()
        };
        let model = BuiltinHumanRenderer::inline_reply_model("inline_ui.prepare", &raw).unwrap();
        let response: Value = serde_json::from_str(&model).unwrap();
        assert_eq!(response["embed"], format!("```inline-ui\n{reference}\n```"));
        assert!(!model.contains("[[inline-ui:"));
        assert!(!model.contains("\"document\""));
        assert!(!model.contains("\"published\""));
        let blocks = BuiltinHumanRenderer::new("inline_ui.prepare")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(matches!(blocks.as_slice(), [ViewBlock::Text { .. }]));
        assert!(BuiltinHumanRenderer::inline_reply_model("inline_ui.present", &raw).is_none());
    }
}

#[cfg(test)]
mod file_search_projection_tests {
    use super::*;

    fn render(tool_name: &str, payload: Value) -> (RawOutput, Vec<ViewBlock>) {
        let raw = RawOutput {
            payload: Some(payload),
            ..Default::default()
        };
        let blocks = BuiltinHumanRenderer::new(tool_name)
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        (raw, blocks)
    }

    #[test]
    fn grep_files_and_partial_counts_keep_records_and_shared_summary() {
        for (mode, records, expected) in [
            (
                "files",
                json!([{"kind":"file", "path":"C:/one:two.rs"}]),
                "1 matching file · truncated",
            ),
            (
                "count",
                json!([{"kind":"count", "path":"C:/one:two.rs", "count":90, "complete":false}]),
                "1 matching file · truncated",
            ),
        ] {
            let payload = json!({"mode":mode, "records":records, "scan_complete":false,
                "truncated":true, "note":"Search budget reached"});
            let original = payload.clone();
            let (raw, blocks) = render("fs.grep", payload);
            assert_eq!(
                BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
                expected
            );
            let rows = blocks
                .iter()
                .find_map(|block| match block {
                    ViewBlock::Table { rows, .. } => Some(rows),
                    _ => None,
                })
                .expect("structured records remain a table");
            assert_eq!(rows[0][0], json!("C:/one:two.rs"));
            if mode == "count" {
                assert!(rows[0].iter().any(|cell| cell == &json!("90+ (partial)")));
            }
            let status = blocks
                .iter()
                .find(|block| block.block_id() == Some("matches-status"))
                .and_then(ViewBlock::text_value)
                .unwrap();
            assert!(status.contains("Results truncated"));
            assert!(status.contains("Search budget reached"));
            assert_eq!(raw.payload, Some(original));
        }
    }

    #[test]
    fn incomplete_empty_search_and_context_lines_keep_distinct_meanings() {
        let (raw, blocks) = render("fs.grep", json!({"mode":"files", "scan_complete":false}));
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
            "0 matching files · incomplete"
        );
        assert!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .any(|text| text.contains("0 matching files")
                    && text.contains("search is incomplete"))
        );

        let (raw, blocks) = render(
            "fs.grep",
            json!({"records":[
                {"kind":"line", "path":"a.rs", "line":1, "text":"context", "matched":false},
                {"kind":"line", "path":"a.rs", "line":2, "text":"match", "matched":true}
            ]}),
        );
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
            "1 match"
        );
        let rows = blocks
            .iter()
            .find_map(|block| match block {
                ViewBlock::Table { rows, .. } => Some(rows),
                _ => None,
            })
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][2], json!("context"));
        assert_eq!(rows[1][2], json!("match"));
    }

    #[test]
    fn legacy_search_pagination_and_glob_limits_remain_visible() {
        let (_, blocks) = render(
            "fs.grep",
            json!({"matches":12,
            "results":["a.rs:1: result"], "truncated":true}),
        );
        assert!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .any(|text| text.contains("Showing 1 of 12 matches")
                    && text.contains("Results truncated"))
        );
        let (raw, blocks) = render(
            "fs.glob",
            json!({"count":12, "paths":["a.rs"], "truncated":true}),
        );
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.glob", &raw),
            "12 matches · truncated"
        );
        assert!(blocks.iter().filter_map(ViewBlock::text_value).any(|text| {
            text.contains("12 matches")
                && text.contains("a.rs")
                && text.contains("Results truncated")
        }));
    }
}

#[cfg(test)]
mod memory_contract_tests {
    use super::*;

    fn project(tool: &str, value: Value) -> Vec<ViewBlock> {
        BuiltinHumanRenderer::specific_memory_blocks(tool, value.as_object().unwrap())
    }

    #[test]
    fn memory_record_view_uses_lifecycle_metadata_and_omits_technical_revisions() {
        let sha256 = "ab".repeat(32);
        for tool in ["memory.get", "memory.write"] {
            let blocks = project(
                tool,
                json!({
                    "name": "report-style",
                    "body": "Lead with the conclusion.",
                    "metadata": {
                        "kind": "preference",
                        "scope": {"kind": "workspace"},
                        "status": "active"
                    },
                    "sha256": sha256,
                    "memory_type": "obsolete-type",
                    "content_hash": "obsolete-sha"
                }),
            );
            let display = serde_json::to_string(&blocks).unwrap();
            assert!(display.contains("preference"));
            assert!(display.contains("workspace"));
            assert!(display.contains("active"));
            assert!(!display.contains(&sha256));
            assert!(!display.contains("SHA-256"));
            assert!(!display.contains("obsolete-type"));
            assert!(!display.contains("obsolete-sha"));
        }
    }

    #[test]
    fn memory_tables_read_nested_metadata_and_search_excerpts() {
        let record = json!({
            "name": "report-style",
            "description": "Report preference",
            "metadata": {
                "kind": "preference",
                "scope": {"kind": "workspace"},
                "status": "active"
            },
            "excerpt": {
                "text": "Lead with the conclusion.",
                "start_line": 7,
                "end_line": 7
            },
            "read": {"name": "report-style"},
            "sha256": "current-sha"
        });
        for (tool, records) in [("memory.search", "results"), ("memory.list", "memories")] {
            let mut payload = json!({});
            payload[records] = json!([record.clone()]);
            let blocks = project(tool, payload);
            let (columns, rows) = blocks
                .iter()
                .find_map(|block| match block {
                    ViewBlock::Table { columns, rows, .. } => Some((columns, rows)),
                    _ => None,
                })
                .unwrap();
            let kind = columns.iter().position(|column| column == "Kind").unwrap();
            assert_eq!(rows[0][kind], json!("preference"));
            if tool == "memory.search" {
                let excerpt = columns
                    .iter()
                    .position(|column| column == "Excerpt")
                    .unwrap();
                assert_eq!(rows[0][excerpt], json!("Lead with the conclusion."));
            }
            assert!(!columns.iter().any(|column| column == "SHA-256"));
        }
    }

    #[test]
    fn memory_delete_view_uses_the_current_deleted_field() {
        let blocks = project(
            "memory.delete",
            json!({
                "name": "report-style",
                "deleted": true,
                "sha256": "deleted-sha",
                "removed": "obsolete-deletion-field"
            }),
        );
        let display = serde_json::to_string(&blocks).unwrap();
        assert!(display.contains("report-style"));
        assert!(display.contains("Deleted"));
        assert!(display.contains("true"));
        assert!(!display.contains("deleted-sha"));
        assert!(!display.contains("obsolete-deletion-field"));
    }
}
