use agena_domain::{RawOutput, ViewBlock};
use agena_tool::FileSearchResultFacts;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::tool::payload::ReadAttachmentOutput;

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    fn legacy_grep_row(record: &str) -> Vec<Value> {
        for (separator, _) in record.match_indices(':') {
            let (path, tail) = (&record[..separator], &record[separator + 1..]);
            let Some((line, text)) = tail.split_once(':') else {
                break;
            };
            if line.trim().parse::<u64>().is_err() {
                continue;
            }
            let (column, text) = text
                .split_once(':')
                .filter(|(column, _)| column.parse::<u64>().is_ok())
                .map_or((Value::Null, text), |(column, text)| (json!(column), text));
            return vec![
                json!(path.trim()),
                json!(line.trim()),
                column,
                json!(Self::bounded_generic_text(text.trim_start())),
            ];
        }
        vec![
            json!(Self::bounded_generic_text(record)),
            Value::Null,
            Value::Null,
            Value::Null,
        ]
    }

    fn grep_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let facts = FileSearchResultFacts::grep(object);
        let records = Self::object_array(object, "records").filter(|rows| !rows.is_empty());
        let results = Self::object_array(object, "results").map_or(&[][..], Vec::as_slice);
        let (columns, rows) = if let Some(records) = records {
            (
                vec!["Path", "Line", "Kind", "Match / count"],
                Self::limited_rows(records, |record| {
                    let path = record.get("path").map(Self::bounded_generic_value)?;
                    let row = match record.get("kind").and_then(Value::as_str)? {
                        "line" => {
                            let text = record["text"].as_str().unwrap_or_default();
                            let marker = if record["text_truncated"] == true {
                                "… [line shortened]"
                            } else {
                                ""
                            };
                            vec![
                                path,
                                json!(Self::generic_field_value(&record["line"])),
                                json!(if record["matched"] == true {
                                    "match"
                                } else {
                                    "context"
                                }),
                                json!(format!("{}{marker}", Self::bounded_generic_text(text))),
                            ]
                        }
                        "file" => vec![path, Value::Null, json!("file"), Value::Null],
                        "count" => vec![
                            path,
                            Value::Null,
                            json!("count"),
                            json!(format!(
                                "{}{}",
                                Self::generic_field_value(&record["count"]),
                                if record["complete"] == false {
                                    "+ (partial)"
                                } else {
                                    ""
                                }
                            )),
                        ],
                        _ => return None,
                    };
                    Some(row)
                }),
            )
        } else {
            (
                vec!["Path", "Line", "Column", "Match"],
                Self::limited_rows(results, |result| result.as_str().map(Self::legacy_grep_row)),
            )
        };
        let mut blocks = vec![
            Self::table_block("matches", columns, rows).unwrap_or_else(|| {
                let message = if facts.scan_complete == Some(false) {
                    "No matches in the searched portion; search is incomplete."
                } else {
                    "No lines matched."
                };
                Self::markdown_block(
                    "matches",
                    format!(
                        "### {}\n{message}",
                        facts.count_text().unwrap_or_else(|| "Matches".into()),
                    ),
                )
            }),
        ];
        let mut status = Vec::new();
        if records.is_none()
            && let Some(total) = facts.count.filter(|total| *total > results.len() as u64)
        {
            status.push(format!(
                "_Showing {} of {total} matches._",
                results.len().min(Self::GENERIC_MAX_ROWS)
            ));
        }
        if facts.truncated {
            status.push("_Results truncated._".to_owned());
        }
        if let Some(note) = Self::object_string(object, "note") {
            status.push(note);
        }
        if !status.is_empty() {
            blocks.push(Self::markdown_block("matches-status", status.join("\n")));
        }
        blocks
    }

    fn glob_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let facts = FileSearchResultFacts::glob(object);
        let paths = Self::object_array(object, "paths").map_or(&[][..], Vec::as_slice);
        // Direct worker results can carry typed fields. Persisted native
        // results also carry execution metadata as strings.
        let field = |key| object.get(key).or_else(|| object.get("metadata")?.get(key));
        let number = |key| {
            let value = field(key)?;
            value.as_u64().or_else(|| value.as_str()?.parse().ok())
        };
        let scan_complete = field("scan_complete")
            .and_then(|value| value.as_bool().or_else(|| value.as_str()?.parse().ok()));
        let stop_reason = field("stop_reason").and_then(Value::as_str);
        let next_offset = number("next_offset");
        let mut lines = vec!["### Matching paths".to_owned()];
        lines.extend(
            paths
                .iter()
                .take(Self::GENERIC_MAX_ROWS)
                .filter_map(Value::as_str)
                .map(|path| format!("- {}", Self::inline_code(&Self::bounded_generic_text(path)))),
        );
        if paths.is_empty() && facts.count.unwrap_or_default() == 0 {
            let first_page = number("offset").unwrap_or_default() == 0;
            let complete = scan_complete.unwrap_or(facts.count == Some(0) && !facts.truncated)
                && stop_reason.is_none()
                && next_offset.is_none();
            lines.push(if first_page && complete {
                "No paths matched.".to_owned()
            } else {
                "No paths on this page.".to_owned()
            });
        }
        let total = facts.count.unwrap_or_default().max(paths.len() as u64);
        let shown = paths.len().min(Self::GENERIC_MAX_ROWS);
        if (shown as u64) < total {
            lines.push(format!("_Showing {shown} of {total} paths._"));
        }
        if let Some(reason) = stop_reason {
            let reason = Self::inline_code(&Self::bounded_generic_text(reason));
            lines.push(format!("_Scan incomplete ({reason})._"));
        } else if scan_complete == Some(false) {
            lines.push("_Scan incomplete._".to_owned());
        } else if scan_complete == Some(true)
            && (!paths.is_empty() || number("offset").is_some_and(|offset| offset > 0))
        {
            lines.push("_Scan complete._".to_owned());
        } else if facts.truncated && scan_complete.is_none() {
            lines.push("_Results truncated._".to_owned());
        }
        if let Some(next) = next_offset {
            lines.push(format!(
                "More matches available. Continue with `offset={next}`."
            ));
        }
        vec![Self::markdown_block("matches", lines.join("\n"))]
    }

    fn patch_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        if !object.contains_key("changes") && object.contains_key("path") {
            return Self::file_mutation_blocks("patch-meta", "Patch", object, &[]);
        }
        let mut blocks = Vec::new();
        if let Some(changes) = Self::object_array(object, "changes") {
            let visible = changes
                .iter()
                .take(Self::GENERIC_MAX_ROWS)
                .filter_map(|value| agena_domain::FileChangeRecord::deserialize(value).ok())
                .collect::<Vec<_>>();
            if !visible.is_empty() {
                blocks.push(ViewBlock::FileChanges {
                    id: Some("changes".into()),
                    changes: visible,
                });
            }
            blocks.extend(Self::omitted_rows(
                "changes",
                changes.len(),
                Self::GENERIC_MAX_ROWS,
            ));
        }
        if let Some(diff) = object
            .get("diff")
            .and_then(Value::as_str)
            .filter(|diff| !diff.trim().is_empty())
        {
            blocks.push(ViewBlock::Diff {
                id: Some("diff".into()),
                diff: Self::bounded_human_text(diff),
                language: Some("diff".into()),
            });
        }
        if blocks.is_empty() {
            if let Some(progress) =
                Self::object_array(object, "progress").filter(|progress| !progress.is_empty())
            {
                blocks.push(Self::string_list_block(
                    "patch-meta",
                    "Patch progress",
                    Some(progress),
                    "",
                ));
            } else if object.contains_key("operation_id")
                || object.contains_key("changes")
                || object.contains_key("diff")
            {
                blocks.push(Self::markdown_block(
                    "patch-empty",
                    "No file changes returned.",
                ));
            }
        }
        blocks
    }

    fn read_blocks(object: &Map<String, Value>, raw: &RawOutput) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let paths = Self::object_array(object, "loaded_paths").map_or(&[][..], Vec::as_slice);
        let loaded_paths = paths
            .iter()
            .take(Self::GENERIC_MAX_ROWS)
            .filter_map(Value::as_str)
            .map(Self::bounded_generic_text)
            .collect::<Vec<_>>();
        if let Some(block) = Self::list_block(
            "loaded-paths",
            "Loaded paths",
            &loaded_paths
                .iter()
                .map(|path| Self::inline_code(path))
                .collect::<Vec<_>>(),
        ) {
            blocks.push(block);
        }
        blocks.extend(Self::omitted_rows(
            "loaded-paths",
            paths.len(),
            Self::GENERIC_MAX_ROWS,
        ));
        if let Some(preview) = object
            .get("preview")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
        {
            let language = loaded_paths
                .first()
                .and_then(|path| Self::source_language(path));
            blocks.push(Self::markdown_code_block(
                "preview", "Preview", preview, language,
            ));
        }
        if let Some(attachment) = object
            .get("attachment")
            .and_then(|value| ReadAttachmentOutput::deserialize(value).ok())
            && !Self::read_attachment_has_media_card(
                &attachment,
                object.get("read_info"),
                &loaded_paths,
                raw,
            )
        {
            let fields = [
                ("Path", attachment.path),
                ("Type", attachment.kind.to_string()),
                ("MIME", attachment.mime),
                ("Size", format!("{} bytes", attachment.size_bytes)),
                ("Filename", attachment.filename.unwrap_or_default()),
                (
                    "Width",
                    attachment.width.map(|n| n.to_string()).unwrap_or_default(),
                ),
                (
                    "Height",
                    attachment.height.map(|n| n.to_string()).unwrap_or_default(),
                ),
                (
                    "Duration",
                    attachment
                        .duration_ms
                        .map(|n| format!("{n} ms"))
                        .unwrap_or_default(),
                ),
                (
                    "Pages",
                    attachment
                        .page_count
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                ),
            ];
            blocks.push(Self::details_block("attachment", "Attachment", &fields));
        }
        if object.get("truncated") == Some(&Value::Bool(true)) {
            blocks.push(Self::markdown_block("read-status", "_Preview truncated._"));
        }
        if blocks.is_empty()
            && !raw.has_resources()
            && ["loaded_paths", "preview", "read_info"]
                .iter()
                .any(|key| object.contains_key(*key))
        {
            blocks.push(Self::markdown_block(
                "read-empty",
                "No file content returned.",
            ));
        }
        blocks
    }

    fn read_many_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let Some(files) = Self::object_array(object, "files") else {
            return Vec::new();
        };
        let mut blocks = Vec::new();
        let mut metadata = Vec::new();
        let mut preview_bytes = 0;
        let mut omitted_previews = 0;
        for (index, file) in files.iter().take(Self::GENERIC_MAX_ROWS).enumerate() {
            let Some(file) = file.as_object() else {
                continue;
            };
            let path = Self::object_text(file, "path");
            let clean = file.get("error").is_none_or(Value::is_null);
            let content = file
                .get("content")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty() && clean);
            if let Some(content) = content
                && preview_bytes < Self::MAX_DOCUMENT_BYTES / 2
                && blocks.len() < Self::MAX_DOCUMENT_BLOCKS / 2
            {
                let mut preview = Self::markdown_code_block(
                    format!("file-preview-{index}"),
                    &path,
                    content,
                    Self::source_language(&path),
                );
                if let ViewBlock::Markdown { text, .. } = &mut preview {
                    if file.get("truncated") == Some(&Value::Bool(true)) {
                        if let (Some(returned), Some(total)) = (
                            file.get("returned_bytes").and_then(Value::as_u64),
                            file.get("bytes").and_then(Value::as_u64),
                        ) {
                            text.push_str(&format!("\n\n_File preview truncated. Returned {returned} of {total} bytes._"));
                        } else {
                            text.push_str("\n\n_File preview truncated._");
                        }
                    }
                    preview_bytes += text.len();
                }
                blocks.push(preview);
            } else {
                omitted_previews += usize::from(content.is_some());
                metadata.push(vec![
                    json!(path),
                    json!(Self::object_text(file, "status")),
                    json!(Self::object_text(file, "bytes")),
                    json!(Self::object_text(file, "returned_bytes")),
                    json!(Self::object_text(file, "error")),
                ]);
            }
        }
        if let Some(table) = Self::table_block(
            "read-many-files",
            vec!["Path", "Status", "Bytes", "Returned", "Error"],
            metadata,
        ) {
            blocks.insert(0, table);
        }
        blocks.extend(Self::omitted_rows(
            "read-many",
            files.len(),
            Self::GENERIC_MAX_ROWS,
        ));
        if omitted_previews > 0 {
            blocks.push(Self::markdown_block(
                "read-many-preview-limit",
                format!("_File previews omitted from this view for {omitted_previews} paths._"),
            ));
        }
        if object.get("truncated") == Some(&Value::Bool(true)) {
            blocks.push(Self::markdown_block(
                "read-many-meta",
                "_Read limit reached; some file contents are omitted._",
            ));
        }
        if blocks.is_empty() {
            blocks.push(Self::markdown_block(
                "read-many-files",
                "No files returned.",
            ));
        }
        blocks
    }

    pub(super) fn specific_filesystem_blocks(
        key: &str,
        object: &Map<String, Value>,
        raw: &RawOutput,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "fs.read" | "fs.read_media" => return Self::read_blocks(object, raw),
            "fs.apply_patch" => return Self::patch_blocks(object),
            "fs.grep" => return Self::grep_blocks(object),
            "fs.glob" => return Self::glob_blocks(object),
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
            "fs.read_many" => return Self::read_many_blocks(object),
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

    fn file_mutation_blocks(
        id: &str,
        title: &str,
        object: &Map<String, Value>,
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
            if diff.is_empty() && object.get("diff_truncated") != Some(&Value::Bool(true)) {
                blocks.push(Self::markdown_block("diff-status", "No text changes."));
            } else if !diff.is_empty() {
                blocks.push(ViewBlock::Diff {
                    id: Some("diff".into()),
                    diff: Self::bounded_human_text(diff),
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
}
