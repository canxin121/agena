//! Text projections shared by typed block rendering and clipboard output.

use super::I18n;
use crate::ui_text;
use agena_domain::{CommandOutputStream, FileChangeKind, FileChangeRecord, ViewBlock};
use serde_json::Value;

pub(crate) fn operation_block_copy_text(block: &ViewBlock, i18n: &I18n) -> String {
    match block {
        ViewBlock::Content { .. } => String::new(),
        ViewBlock::ShellProcess { process_id, .. } => format!("Shell process · {process_id}"),
        ViewBlock::MonitorSubscription {
            subscription_id, ..
        } => {
            format!("Monitor subscription · {subscription_id}")
        }
        ViewBlock::AgentSession { session_id, .. } => format!("Agent session · #{session_id}"),
        ViewBlock::BrowserPage { page_id, .. } => format!("Browser page · {page_id}"),
        ViewBlock::Progress {
            phase,
            completed,
            total,
            unit,
            ..
        } => format!(
            "{}: {}{}{}",
            phase,
            completed,
            total.map(|total| format!("/{total}")).unwrap_or_default(),
            unit.as_ref()
                .map(|unit| format!(" {unit}"))
                .unwrap_or_default()
        ),
        ViewBlock::Text { text, .. }
        | ViewBlock::Markdown { text, .. }
        | ViewBlock::Diff { diff: text, .. } => text.clone(),
        ViewBlock::Command {
            command,
            cwd,
            exit_code,
            stdout,
            stderr,
            ..
        } => {
            let mut parts = vec![format!("$ {command}")];
            parts.extend(command_cwd_line(cwd.as_deref(), i18n));
            if !stdout.trim().is_empty() {
                parts.push(stdout.trim().to_string());
            }
            if !stderr.trim().is_empty() {
                parts.push(stream_label(&CommandOutputStream::Stderr).to_owned());
                parts.push(stderr.trim().to_string());
            }
            if let Some(exit_code) = exit_code {
                parts.push(ui_text::operation_command_exit_line(i18n, *exit_code));
            }
            parts.join("\n")
        }
        ViewBlock::SearchResults { items, .. } => {
            let mut out = vec![ui_text::operation_search_heading(i18n, None)];
            for result in items {
                out.push(result.title.clone());
                out.push(result.url.clone());
                if let Some(snippet) = &result.snippet
                    && !snippet.trim().is_empty()
                {
                    out.push(snippet.clone());
                }
            }
            out.join("\n")
        }
        ViewBlock::FileChanges { changes, .. } => changes
            .iter()
            .map(|change| file_change_list_item_text(change, i18n))
            .collect::<Vec<_>>()
            .join("\n"),
        ViewBlock::Media { artifact, .. } => artifact
            .name
            .clone()
            .unwrap_or_else(|| artifact.uri.clone()),
        ViewBlock::Json { value, .. } => literal_json(value),
        ViewBlock::Table { columns, rows, .. } => table_markdown(columns, rows),
        ViewBlock::Log { stream, text, .. } => format!("{}\n{text}", stream_label(stream)),
        ViewBlock::Custom {
            kind,
            schema,
            presentation,
            ..
        } => {
            let label = match kind.as_str() {
                "mcp_app" => {
                    "MCP app · Open this conversation in the web app to use it.".to_owned()
                }
                "" => "Custom block".to_owned(),
                kind => format!("Custom block · {kind}"),
            };
            if !presentation.is_empty() {
                let fields = presentation
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("{label}\n{fields}")
            } else if schema.is_null() || kind == "mcp_app" {
                label
            } else {
                format!("{label}\n{}", literal_json(schema))
            }
        }
    }
}

pub(crate) fn literal_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("JSON is serializable")
}

pub(crate) fn command_cwd_line(cwd: Option<&str>, i18n: &I18n) -> Option<String> {
    let cwd = cwd.filter(|cwd| !cwd.trim().is_empty())?;
    Some(format!("{}: {cwd}", i18n.text("timeline-label-cwd")))
}

pub(crate) fn stream_label(stream: &CommandOutputStream) -> &'static str {
    match stream {
        CommandOutputStream::Stdout => "[stdout]",
        CommandOutputStream::Stderr => "[stderr]",
    }
}

pub(crate) fn table_markdown(columns: &[String], rows: &[Vec<Value>]) -> String {
    let headings = columns
        .iter()
        .map(|column| markdown_cell(column))
        .collect::<Vec<_>>();
    let separator = vec!["---"; headings.len()].join(" | ");
    let mut table = format!("| {} |\n| {separator} |\n", headings.join(" | "));
    for row in rows {
        let cells = row
            .iter()
            .map(|cell| match cell {
                Value::String(text) => markdown_cell(text),
                Value::Null => "—".to_owned(),
                other => markdown_cell(&other.to_string()),
            })
            .collect::<Vec<_>>()
            .join(" | ");
        table.push_str(&format!("| {cells} |\n"));
    }
    table
}

fn markdown_cell(text: &str) -> String {
    text.replace('\n', " ").replace('|', "\\|")
}

pub(crate) fn file_change_list_item_text(change: &FileChangeRecord, i18n: &I18n) -> String {
    let (marker, label) = match change.kind {
        FileChangeKind::Added => ("A", "file-change-added"),
        FileChangeKind::Updated => ("M", "file-change-updated"),
        FileChangeKind::Deleted => ("D", "file-change-deleted"),
        FileChangeKind::Moved => ("R", "file-change-moved"),
    };
    let path = change
        .from_path
        .as_ref()
        .map(|from| format!("{from} → {}", change.path))
        .unwrap_or_else(|| change.path.clone());
    format!("{marker} {path} ({})", i18n.text(label))
}
