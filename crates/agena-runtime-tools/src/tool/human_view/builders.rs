use std::collections::HashSet;
use std::io;

use agena_domain::ViewBlock;
use agena_domain::text::truncate_scalars_prefix;
use serde::Serialize;
use serde_json::Value;

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    pub(super) fn markdown_block(id: impl Into<String>, text: impl Into<String>) -> ViewBlock {
        ViewBlock::Markdown {
            id: Some(id.into()),
            text: text.into(),
        }
    }

    /// Render source/text previews with a fence that cannot be closed by the
    /// content itself. Tool output is untrusted user/workspace data; a fixed
    /// triple-backtick fence would turn a file containing ``` into malformed
    /// Markdown and could make the rest of the presentation look like code.
    pub(super) fn markdown_code_block(
        id: impl Into<String>,
        heading: &str,
        text: &str,
        language: Option<&str>,
    ) -> ViewBlock {
        let text = Self::bounded_human_text(text);
        let fence = ['`', '~']
            .into_iter()
            .map(|character| {
                (
                    text.split(|c| c != character)
                        .map(str::len)
                        .max()
                        .unwrap_or_default(),
                    character,
                )
            })
            .min_by_key(|(length, _)| *length)
            .map(|(length, character)| character.to_string().repeat(length.max(2) + 1))
            .expect("two fence characters");
        let language = language.unwrap_or_default();
        Self::markdown_block(
            id,
            format!(
                "### {}\n{fence}{language}\n{text}\n{fence}",
                Self::heading_text(heading)
            ),
        )
    }

    pub(super) fn source_language(path: &str) -> Option<&'static str> {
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

    pub(super) fn technical_field(label: &str) -> bool {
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

    pub(super) fn inline_code(value: &str) -> String {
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

    pub(super) fn details_block(
        id: impl Into<String>,
        title: &str,
        fields: &[(&str, String)],
    ) -> ViewBlock {
        let mut lines = vec![format!("### {}", Self::heading_text(title))];
        for (label, value) in fields {
            if !value.trim().is_empty() && !Self::technical_field(label) {
                lines.push(format!(
                    "- **{}**: {}",
                    Self::heading_text(label),
                    Self::detail_value(label, value)
                ));
            }
        }
        Self::markdown_block(id, lines.join("\n"))
    }

    pub(super) fn details_block_if_nonempty(
        id: impl Into<String>,
        title: &str,
        fields: &[(&str, String)],
    ) -> Option<ViewBlock> {
        fields
            .iter()
            .any(|(label, value)| !value.trim().is_empty() && !Self::technical_field(label))
            .then(|| Self::details_block(id, title, fields))
    }

    pub(super) fn list_block(
        id: impl Into<String>,
        title: &str,
        values: &[String],
    ) -> Option<ViewBlock> {
        if values.is_empty() {
            return None;
        }
        let mut lines = vec![format!("### {}", Self::heading_text(title))];
        lines.extend(values.iter().map(|value| format!("- {value}")));
        Some(Self::markdown_block(id, lines.join("\n")))
    }

    pub(super) fn table_block(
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

    pub(super) fn display_value(value: &Value) -> String {
        match value {
            Value::Null => String::new(),
            Value::String(value) => Self::redacted_display_text(value).into_owned(),
            _ => serde_json::to_string(&Self::redacted_setting_value(value, None))
                .unwrap_or_default(),
        }
    }

    pub(super) fn readable_problem(value: &Value) -> String {
        if let Value::Object(object) = value {
            if let Some(Value::Object(user)) = object.get("user") {
                for key in ["fallback", "message"] {
                    if let Some(Value::String(message)) = user.get(key)
                        && !message.trim().is_empty()
                    {
                        return Self::redacted_display_text(message).into_owned();
                    }
                }
            }
            for key in ["message", "detail", "fallback"] {
                if let Some(Value::String(message)) = object.get(key)
                    && !message.trim().is_empty()
                {
                    return Self::redacted_display_text(message).into_owned();
                }
            }
        }
        Self::display_value(value)
    }

    pub(super) fn heading_text(text: &str) -> String {
        let text = text.replace(['\r', '\n'], " ");
        let mut escaped = String::with_capacity(text.len());
        for c in text.chars() {
            if matches!(
                c,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|'
            ) {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        escaped
    }

    pub(super) fn omitted_rows(id: &str, total: usize, shown: usize) -> Option<ViewBlock> {
        (total > shown).then(|| {
            Self::markdown_block(
                format!("{id}-rows-omitted"),
                format!("_Showing the first {shown} of {total} rows._"),
            )
        })
    }

    /// Bound each producer before it copies large result arrays into cells.
    /// The document budget is also applied across tables during compaction.
    pub(super) fn limited_rows(
        values: &[Value],
        row: impl FnMut(&Value) -> Option<Vec<Value>>,
    ) -> Vec<Vec<Value>> {
        let mut remaining = Self::MAX_DOCUMENT_BYTES / 2;
        let mut rows = Vec::new();
        let mut omitted = values.len() > Self::GENERIC_MAX_ROWS;
        for row in values.iter().take(Self::GENERIC_MAX_ROWS).filter_map(row) {
            let Some(size) = serialized_size(&row, remaining) else {
                omitted = true;
                break;
            };
            remaining -= size;
            rows.push(row);
        }
        if omitted {
            if rows.len() == Self::GENERIC_MAX_ROWS {
                rows.pop();
            }
            rows.push(vec![Value::String(format!(
                "… showing {} of {} rows",
                rows.len(),
                values.len(),
            ))]);
        }
        rows
    }

    pub(super) fn scalar_table(
        id: impl Into<String>,
        title: &str,
        values: &[Value],
        columns: &[(&str, &str)],
    ) -> Option<ViewBlock> {
        if values.is_empty() {
            return None;
        }
        let rows = &values[..values.len().min(Self::GENERIC_MAX_ROWS)];
        if rows.iter().any(|value| !value.is_object()) {
            let mut body = format!("### {}", Self::heading_text(title));
            for value in rows {
                body.push_str(&format!(
                    "\n- {}",
                    Self::heading_text(&Self::generic_field_value(value))
                ));
                if body.len() > Self::HUMAN_TEXT_MAX_CHARS {
                    break;
                }
            }
            if values.len() > rows.len() {
                body.push_str(&format!(
                    "\n\n_Up to {} of {} items shown._",
                    rows.len(),
                    values.len()
                ));
            }
            return Some(Self::markdown_block(id, Self::bounded_markdown(&body)));
        }
        let rows = Self::limited_rows(values, |value| {
            let object = value.as_object()?;
            Some(
                columns
                    .iter()
                    .map(|(key, _)| Self::object_cell(object, key))
                    .collect(),
            )
        });
        Self::table_block(id, columns.iter().map(|(_, label)| *label).collect(), rows)
    }

    pub(super) fn bounded_markdown(value: &str) -> String {
        let limit = Self::HUMAN_TEXT_MAX_CHARS;
        if !truncate_scalars_prefix(value, limit).truncated {
            return value.to_owned();
        }
        let mut head = truncate_scalars_prefix(value, limit / 2).text;
        let tail_offset = value
            .char_indices()
            .rev()
            .nth(limit / 2)
            .map_or(0, |(index, ch)| index + ch.len_utf8());
        let mut tail = &value[tail_offset..];

        // Avoid partial Markdown table rows and partial fence delimiters.
        let last_line = head.rsplit('\n').next().unwrap_or_default();
        if last_line.contains('|') || fence_marker(last_line).is_some() {
            head = &head[..head.len() - last_line.len()];
        }
        let skipped_line = value[..tail_offset].rsplit('\n').next().unwrap_or_default();
        let first_line = tail.split('\n').next().unwrap_or_default();
        if !skipped_line.is_empty()
            && (skipped_line.contains('|')
                || first_line.contains('|')
                || fence_marker(skipped_line).is_some())
        {
            tail = tail.split_once('\n').map_or("", |(_, tail)| tail);
        }
        let head_fence = open_fence(head);
        let tail_start = value.len() - tail.len();
        let tail_fence = open_fence(&value[..tail_start]);
        if tail_fence.is_none() && tail.lines().next().is_some_and(|line| line.contains('|')) {
            // Tail rows without the original table header are dropped as a unit.
            while tail.lines().next().is_some_and(|line| line.contains('|')) {
                tail = tail.split_once('\n').map_or("", |(_, rest)| rest);
            }
        }
        let mut result = head.trim_end_matches('\n').to_owned();
        if let Some((marker, _)) = head_fence {
            result.push('\n');
            result.push_str(marker);
        }
        result.push_str("\n\n… [middle truncated in this view] …\n\n");
        if let Some((marker, info)) = tail_fence {
            result.push_str(marker);
            result.push_str(info);
            result.push('\n');
        }
        result.push_str(tail);
        if let Some((marker, _)) = open_fence(&result) {
            let marker = marker.to_owned();
            result.push('\n');
            result.push_str(&marker);
        }
        result
    }

    pub(super) fn compact_blocks(blocks: Vec<ViewBlock>) -> Vec<ViewBlock> {
        let mut projection = Projection::default();
        let mut ids = HashSet::new();
        let reserved = blocks
            .iter()
            .filter_map(ViewBlock::block_id)
            .map(str::to_owned)
            .collect::<HashSet<_>>();
        for mut block in blocks {
            if let ViewBlock::Table { columns, rows, .. } = &mut block {
                Self::compact_table(columns, rows);
                if columns.is_empty() || rows.is_empty() {
                    continue;
                }
            }
            if block.block_id() == Some("provider-meta")
                && block.text_value().is_some_and(|text| {
                    text.starts_with("### ")
                        && text.lines().filter(|line| !line.trim().is_empty()).count() == 1
                })
            {
                continue;
            }
            if let Some(id) = block.block_id()
                && !ids.insert(id.to_owned())
            {
                let unique = (2..)
                    .map(|index| format!("{id}-{index}"))
                    .find(|candidate| {
                        !reserved.contains(candidate) && ids.insert(candidate.clone())
                    })
                    .expect("finite block IDs");
                block.set_block_id(unique);
            }
            projection.push(block);
        }
        projection.finish()
    }

    fn compact_table(columns: &mut Vec<String>, rows: &mut [Vec<Value>]) {
        let keep = columns
            .iter()
            .enumerate()
            .map(|(index, label)| {
                !Self::technical_field(label)
                    && rows.iter().any(|row| {
                        row.get(index).is_some_and(|value| match value {
                            Value::Null => false,
                            Value::String(text) => !text.trim().is_empty(),
                            Value::Array(items) => !items.is_empty(),
                            Value::Object(fields) => !fields.is_empty(),
                            _ => true,
                        })
                    })
            })
            .collect::<Vec<_>>();
        if keep.iter().all(|keep| *keep) {
            return;
        }
        let mut retained = keep.iter();
        columns.retain(|_| retained.next() == Some(&true));
        for row in rows {
            row.resize_with(keep.len(), || Value::Null);
            let mut retained = keep.iter();
            row.retain(|_| retained.next() == Some(&true));
        }
    }
}

fn fence_marker(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let character = trimmed.chars().next()?;
    if !matches!(character, '`' | '~') {
        return None;
    }
    let length = trimmed
        .bytes()
        .take_while(|byte| *byte == character as u8)
        .count();
    let (marker, info) = trimmed.split_at(length);
    (length >= 3 && (character == '~' || !info.contains('`'))).then_some((marker, info))
}

fn open_fence(text: &str) -> Option<(&str, &str)> {
    let mut open: Option<(&str, &str)> = None;
    for line in text.lines() {
        if let Some((marker, info)) = fence_marker(line) {
            if let Some((previous, _)) = open {
                if marker.starts_with(previous) && info.trim().is_empty() {
                    open = None;
                }
            } else {
                open = Some((marker, info));
            }
        }
    }
    open
}

fn serialized_size(value: &(impl Serialize + ?Sized), limit: usize) -> Option<usize> {
    struct BudgetWriter(usize);
    impl io::Write for BudgetWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("projection budget"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = BudgetWriter(limit);
    serde_json::to_writer(&mut writer, value).ok()?;
    Some(limit - writer.0)
}

pub(super) struct Projection {
    blocks: Vec<ViewBlock>,
    bytes: usize,
    rows: usize,
    cells: usize,
    omitted: bool,
}

impl Default for Projection {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            bytes: BuiltinHumanRenderer::MAX_DOCUMENT_BYTES - 256,
            rows: 240,
            cells: 1_200,
            omitted: false,
        }
    }
}

impl Projection {
    pub(super) fn has_room(&mut self) -> bool {
        let room =
            self.blocks.len() < BuiltinHumanRenderer::MAX_DOCUMENT_BLOCKS - 1 && self.bytes > 128;
        self.omitted |= !room;
        room
    }

    fn available_rows(&self, columns: usize) -> usize {
        self.rows
            .min(self.cells / columns.max(1))
            .min(BuiltinHumanRenderer::GENERIC_MAX_ROWS)
    }

    pub(super) fn push_table_rows(
        &mut self,
        id: &str,
        columns: Vec<String>,
        rows: impl Iterator<Item = Vec<Value>>,
    ) -> usize {
        let mut remaining = self.table_body_bytes(&columns);
        let mut visible = Vec::new();
        for row in rows.take(self.available_rows(columns.len())) {
            let Some(bytes) = serialized_size(&row, remaining) else {
                self.omitted = true;
                break;
            };
            remaining = remaining.saturating_sub(bytes + 1);
            visible.push(row);
        }
        let shown = visible.len();
        if shown > 0 {
            self.push(ViewBlock::Table {
                id: Some(id.to_owned()),
                columns,
                rows: visible,
            });
        }
        shown
    }

    fn table_body_bytes(&self, columns: &[String]) -> usize {
        self.bytes
            .saturating_sub(serialized_size(columns, self.bytes).unwrap_or(self.bytes) + 256)
    }

    pub(super) fn push(&mut self, mut block: ViewBlock) {
        if !self.has_room() {
            return;
        }
        let mut rows_count = 0;
        let mut cells_count = 0;
        if let ViewBlock::Table { columns, rows, .. } = &mut block {
            let row_limit = self.available_rows(columns.len());
            let mut remaining = self.table_body_bytes(columns);
            let shown = rows
                .iter()
                .take(row_limit)
                .take_while(|row| {
                    if let Some(bytes) = serialized_size(row, remaining) {
                        remaining = remaining.saturating_sub(bytes + 1);
                        true
                    } else {
                        false
                    }
                })
                .count();
            self.omitted |= shown < rows.len();
            rows.truncate(shown);
            if shown == 0 {
                return;
            }
            rows_count = shown;
            cells_count = shown * columns.len();
        } else if let ViewBlock::SearchResults { items, .. } = &mut block {
            let mut remaining = self.bytes.saturating_sub(256);
            let shown = items
                .iter()
                .take(self.available_rows(3))
                .take_while(|item| {
                    if let Some(bytes) = serialized_size(item, remaining) {
                        remaining = remaining.saturating_sub(bytes + 1);
                        true
                    } else {
                        false
                    }
                })
                .count();
            self.omitted |= shown < items.len();
            items.truncate(shown);
            if shown == 0 {
                return;
            }
            rows_count = shown;
            cells_count = shown * 3;
        }
        if let Some(bytes) = serialized_size(&block, self.bytes.saturating_sub(1)) {
            self.bytes -= bytes + 1;
            self.rows -= rows_count;
            self.cells -= cells_count;
            self.blocks.push(block);
        } else {
            self.omitted = true;
        }
    }

    pub(super) fn finish(mut self) -> Vec<ViewBlock> {
        if self.omitted
            && !self
                .blocks
                .iter()
                .any(|block| block.block_id() == Some("projection-limit"))
        {
            self.blocks.push(BuiltinHumanRenderer::markdown_block(
                "projection-limit",
                "_Some output was omitted from this view._",
            ));
        }
        self.blocks
    }
}
