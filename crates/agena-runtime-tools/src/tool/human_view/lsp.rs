use agena_domain::ViewBlock;
use serde_json::{Map, Value, json};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    fn diagnostic_rows(values: &[Value]) -> Vec<Vec<Value>> {
        Self::limited_rows(values, |value| Some(Self::diagnostic_row(value)))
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

    fn diagnostic_object_parts(object: &Map<String, Value>) -> (String, String, String) {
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

        if let Some(line) = line {
            let suffix =
                column.map_or_else(|| line.to_string(), |column| format!("{line}:{column}"));
            if location.is_empty() {
                location = format!("line {suffix}");
            } else if !location.ends_with(&format!(":{suffix}")) {
                if let Some(column) = column.filter(|_| location.ends_with(&format!(":{line}"))) {
                    location.push_str(&format!(":{column}"));
                } else {
                    location.push_str(&format!(":{suffix}"));
                }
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
        locations: &[Value],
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
        let status = Self::lsp_count_status(
            id,
            title,
            locations.len().min(Self::GENERIC_MAX_ROWS),
            total.max(locations.len()),
            truncated,
        );
        let locations = locations
            .iter()
            .take(Self::GENERIC_MAX_ROWS)
            .map(|location| Self::inline_code(&Self::generic_field_value(location)))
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
        let status = Self::lsp_count_status(
            id,
            "Diagnostics",
            entries.len().min(Self::GENERIC_MAX_ROWS),
            total.max(entries.len()),
            truncated,
        );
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

    pub(super) fn specific_lsp_blocks(key: &str, object: &Map<String, Value>) -> Vec<ViewBlock> {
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
                let locations =
                    Self::object_array(object, "locations").map_or(&[][..], Vec::as_slice);
                blocks.extend(Self::lsp_location_blocks(
                    key,
                    locations,
                    Self::object_count(object, "total_locations"),
                    object.get("truncated").and_then(Value::as_bool) == Some(true),
                ));
            }
            "lsp.symbols" => {
                let symbols = Self::object_array(object, "symbols").map_or(&[][..], Vec::as_slice);
                let rows = Self::limited_rows(symbols, |symbol| {
                    let symbol = symbol.as_object()?;
                    Some(vec![
                        json!(Self::object_text(symbol, "name")),
                        json!(Self::object_text(symbol, "kind")),
                        json!(Self::diagnostic_object_parts(symbol).0),
                        json!(Self::object_text(symbol, "container")),
                    ])
                });
                let status = Self::lsp_count_status(
                    "lsp-symbols",
                    "Symbols",
                    symbols.len().min(Self::GENERIC_MAX_ROWS),
                    Self::object_count(object, "total_symbols").max(symbols.len()),
                    object.get("truncated") == Some(&Value::Bool(true)),
                );
                blocks.extend(Self::table_block(
                    "lsp-symbols",
                    vec!["Name", "Kind", "Location", "Container"],
                    rows,
                ));
                if blocks.is_empty() && status.is_none() {
                    blocks.push(Self::markdown_block("lsp-symbols", "No symbols found."));
                }
                blocks.extend(status);
            }
            "lsp.diagnostics_many" => {
                blocks.extend(Self::diagnostics_file_blocks(
                    "lsp-diagnostics-many",
                    object,
                ));
                if object.get("truncated") == Some(&Value::Bool(true)) {
                    blocks.push(Self::markdown_block(
                        "lsp-diagnostics-many-status",
                        "Some file diagnostics were omitted.",
                    ));
                }
            }
            "lsp.hover" => {
                if let Some(contents) = object.get("contents") {
                    if let Some(text) = contents.as_str().filter(|text| !text.trim().is_empty()) {
                        blocks.push(Self::markdown_block("hover", Self::bounded_markdown(text)));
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
                if let Some(error) = object.get("error").filter(|error| !error.is_null()) {
                    blocks.push(Self::details_block(
                        "lsp-diagnostic-error",
                        "Diagnostics unavailable",
                        &[("Reason", Self::readable_problem(error))],
                    ));
                }
                let entries = Self::diagnostic_entries(object);
                if !entries.is_empty() || blocks.is_empty() {
                    blocks.extend(Self::lsp_diagnostic_blocks(
                        "diagnostics",
                        entries,
                        object
                            .get("state")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown"),
                        Self::object_count(object, "total_diagnostics"),
                        object.get("truncated") == Some(&Value::Bool(true)),
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn diagnostic_entries(object: &Map<String, Value>) -> &[Value] {
        ["diagnostics", "entries"]
            .iter()
            .find_map(|key| Self::object_array(object, key).filter(|entries| !entries.is_empty()))
            .map_or(&[], Vec::as_slice)
    }

    fn diagnostics_file_blocks(id: &str, report: &Map<String, Value>) -> Vec<ViewBlock> {
        let Some(files) = Self::object_array(report, "files") else {
            return Vec::new();
        };
        let mut blocks = Vec::new();
        let mut shown = 0;
        for (index, file) in files.iter().take(Self::GENERIC_MAX_ROWS).enumerate() {
            if blocks.len() >= Self::MAX_DOCUMENT_BLOCKS - 4 {
                break;
            }
            let Some(file) = file.as_object() else {
                continue;
            };
            shown += 1;
            let file_id = format!("{id}-{index}");
            let title =
                Self::object_string(file, "file").unwrap_or_else(|| format!("File {}", index + 1));
            let count = Self::object_count(file, "total_diagnostics");
            let state = Self::object_string(file, "state").unwrap_or_else(|| "unknown".into());
            let count_text = if count == 0 && state != "current" {
                String::new()
            } else {
                file.get("total_diagnostics")
                    .map(Self::generic_field_value)
                    .unwrap_or_default()
            };
            blocks.push(Self::details_block(
                &file_id,
                &title,
                &[
                    ("State", Self::humanize_key(&state)),
                    ("Diagnostics", count_text),
                    (
                        "Issue",
                        file.get("error")
                            .filter(|error| !error.is_null())
                            .map(Self::readable_problem)
                            .unwrap_or_default(),
                    ),
                ],
            ));
            let entries = Self::diagnostic_entries(file);
            if !entries.is_empty() || count > 0 || file.get("truncated") == Some(&Value::Bool(true))
            {
                blocks.extend(Self::lsp_diagnostic_blocks(
                    &format!("{file_id}-entries"),
                    entries,
                    &state,
                    count,
                    file.get("truncated") == Some(&Value::Bool(true)),
                ));
            }
        }
        blocks.extend(Self::omitted_rows(id, files.len(), shown));
        let omitted = Self::object_count(report, "omitted_files");
        if omitted > 0 {
            blocks.push(Self::markdown_block(
                format!("{id}-omitted-files"),
                format!(
                    "{omitted} {} omitted from validation.",
                    if omitted == 1 { "file" } else { "files" }
                ),
            ));
        }
        blocks
    }

    pub(super) fn append_post_edit_validation(
        blocks: &mut Vec<ViewBlock>,
        object: &Map<String, Value>,
    ) {
        if let Some(report) = object
            .get(crate::tool::POST_EDIT_VALIDATION)
            .and_then(Value::as_object)
            && Self::object_array(report, "files").is_some_and(|files| !files.is_empty())
        {
            blocks.push(Self::markdown_block(
                "post-edit-validation",
                "### Post-edit diagnostics",
            ));
            blocks.extend(Self::diagnostics_file_blocks("post-edit-file", report));
        }
    }
}
