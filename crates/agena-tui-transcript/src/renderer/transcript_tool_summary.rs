pub(crate) fn first_non_empty_preview_line(text: &str) -> Option<String> {
    sanitize_terminal_text(text)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

pub(crate) fn push_section_heading(
    out: &mut Vec<RenderedLine>,
    heading: &str,
    style: Style,
    width: u16,
) {
    push_wrapped_line(out, "", "", heading, style, width);
}

pub(crate) fn push_label_value(
    out: &mut Vec<RenderedLine>,
    label: &str,
    value: &str,
    style: Style,
    width: u16,
) {
    let continuation = " ".repeat(display_width(label));
    push_wrapped_line(out, label, continuation.as_str(), value, style, width);
}

/// One collapsed run of activities, rendered from the shared fold vocabulary.
/// Server-projected folds and the client's visible-budget collapse must look
/// and copy identically.
pub(crate) fn fold_marker_summary(i18n: &I18n, hidden_count: usize) -> String {
    i18n.text_args(
        "message-activity-run-collapsed",
        &agena_tui::fl_args!("count" => hidden_count as i64, "load" => super::COLLAPSED_ACTIVITY_VISIBLE_COUNT as i64),
    )
}

/// Push the collapsed-run marker row and return the text it carries, which is
/// also the row's copy projection.
pub(crate) fn push_fold_marker_row(
    out: &mut Vec<RenderedLine>,
    i18n: &I18n,
    hidden_count: usize,
    width: u16,
) -> String {
    let summary = fold_marker_summary(i18n, hidden_count);
    push_single_line(
        out,
        "",
        summary.as_str(),
        Style::default().fg(agena_tui_components::theme::muted_color()),
        width,
    );
    summary
}

pub(crate) fn push_single_line(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    text: &str,
    style: Style,
    width: u16,
) {
    let available_width = width.max(1) as usize;
    let prefix_width = display_width(prefix);
    if prefix_width >= available_width {
        out.push(
            RenderedLine::plain(truncate_display_width(prefix, available_width), style)
                .with_copy_projection(String::new(), available_width),
        );
        return;
    }
    let body = truncate_display_width(text, available_width.saturating_sub(prefix_width));
    out.push(
        RenderedLine::plain(format!("{prefix}{body}"), style)
            .with_copy_projection(body, prefix_width),
    );
}

pub(crate) fn push_expanded_tool_text(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    text: &str,
    style: Style,
    width: u16,
) {
    push_multiline(out, prefix, text, style, width);
}

pub(crate) fn push_expanded_markdown(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    text: &str,
    width: u16,
    i18n: &I18n,
) {
    push_markdown_document(out, prefix, text, width, i18n);
}

pub(crate) fn tool_status_color(status: PartExecutionStatusResource) -> Color {
    match status {
        PartExecutionStatusResource::Pending | PartExecutionStatusResource::InProgress => {
            agena_tui_components::theme::special_color()
        }
        PartExecutionStatusResource::Completed => agena_tui_components::theme::success_color(),
        PartExecutionStatusResource::PolicyDenied => agena_tui_components::theme::warning_color(),
        PartExecutionStatusResource::UserDeclined => agena_tui_components::theme::muted_color(),
        PartExecutionStatusResource::CapabilityUnavailable
        | PartExecutionStatusResource::ToolUnavailable => {
            agena_tui_components::theme::warning_color()
        }
        PartExecutionStatusResource::Failed => agena_tui_components::theme::danger_color(),
        PartExecutionStatusResource::Cancelled => agena_tui_components::theme::muted_color(),
    }
}

pub(crate) fn activity_status_icon(status: PartExecutionStatusResource) -> &'static str {
    match status {
        PartExecutionStatusResource::Pending => "○",
        PartExecutionStatusResource::InProgress => transcript_spinner_placeholder(),
        PartExecutionStatusResource::Completed => "●",
        PartExecutionStatusResource::PolicyDenied => "⊘",
        PartExecutionStatusResource::UserDeclined => "–",
        PartExecutionStatusResource::CapabilityUnavailable
        | PartExecutionStatusResource::ToolUnavailable => "◇",
        PartExecutionStatusResource::Failed => "×",
        PartExecutionStatusResource::Cancelled => "–",
    }
}

enum ActivitySummary<'a> {
    Markdown(&'a str),
    Literal(&'a str),
    Actionable(&'a str),
}

/// Render the shared one-line Activity chrome with a literal title and
/// Markdown-aware summary. Status belongs to the icon, title carries heading emphasis,
/// and the compact summary stays visually subordinate instead of tinting and
/// bolding the entire row as one undifferentiated string.
pub(crate) fn push_activity_headline(
    out: &mut Vec<RenderedLine>,
    status: PartExecutionStatusResource,
    expanded: bool,
    toggleable: bool,
    title: &str,
    summary: &str,
    width: u16,
    i18n: &I18n,
) {
    push_activity_headline_content(
        out,
        status,
        expanded,
        toggleable,
        title,
        ActivitySummary::Markdown(summary),
        width,
        i18n,
    );
}

/// File and command names are literal identifiers, including Markdown syntax.
pub(crate) fn push_literal_activity_headline(
    out: &mut Vec<RenderedLine>,
    status: PartExecutionStatusResource,
    expanded: bool,
    toggleable: bool,
    title: &str,
    summary: &str,
    width: u16,
    i18n: &I18n,
) {
    push_activity_headline_content(
        out,
        status,
        expanded,
        toggleable,
        title,
        ActivitySummary::Literal(summary),
        width,
        i18n,
    );
}

pub(crate) fn push_actionable_activity_headline(
    out: &mut Vec<RenderedLine>,
    status: PartExecutionStatusResource,
    expanded: bool,
    title: &str,
    reason: &str,
    width: u16,
    i18n: &I18n,
) {
    push_activity_headline_content(
        out,
        status,
        expanded,
        true,
        title,
        ActivitySummary::Actionable(reason),
        width,
        i18n,
    );
}

fn push_activity_headline_content(
    out: &mut Vec<RenderedLine>,
    status: PartExecutionStatusResource,
    expanded: bool,
    toggleable: bool,
    title: &str,
    summary: ActivitySummary<'_>,
    width: u16,
    i18n: &I18n,
) {
    let disclosure = if toggleable && expanded { "▾" } else { "▸" };
    let icon = activity_status_icon(status);
    let chrome = format!("{disclosure} {icon} ");
    let content_width = usize::from(width).saturating_sub(display_width(&chrome));
    let summary_style = Style::default().fg(agena_tui_components::theme::muted_color());
    let actionable = matches!(summary, ActivitySummary::Actionable(_));
    let summary = match summary {
        ActivitySummary::Markdown(summary) => {
            let source = crate::part_headline::first_content_line(summary).unwrap_or_default();
            markdown_inline_line(&source, summary_style, i18n)
                .unwrap_or_else(|| Line::from(Span::styled(source, summary_style)))
        }
        ActivitySummary::Literal(summary) | ActivitySummary::Actionable(summary) => {
            let summary = if actionable {
                tool_output_preview_with_limits(summary, 1, usize::from(width).max(1)).text
            } else {
                sanitize_terminal_text(summary)
            };
            Line::from(Span::styled(
                summary.split_whitespace().collect::<Vec<_>>().join(" "),
                summary_style,
            ))
        }
    };
    let summary_text = summary
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let (bounded_title, bounded_summary) =
        bounded_title_summary_parts(title, &summary_text, content_width);
    let reason_on_next_line = actionable
        && !title.trim().is_empty()
        && !summary_text.is_empty()
        && normalized_tool_text(title) != normalized_tool_text(&summary_text)
        && (bounded_summary.is_empty()
            || display_width(title) + display_width(" · ") + display_width(&summary_text)
                > content_width);
    let (title, bounded_summary) = if reason_on_next_line {
        bounded_title_summary_parts(title, "", content_width)
    } else {
        (bounded_title, bounded_summary)
    };

    let title_style = Style::default().add_modifier(Modifier::BOLD);
    // Titles contain shell syntax and paths. Interpreting `$...$`, backticks
    // or underscores as prose changes the command the user sees and copies.
    let mut content_spans = vec![Span::styled(title.clone(), title_style)];
    if !bounded_summary.is_empty() {
        content_spans.push(Span::styled(" · ", summary_style));
        content_spans.extend(truncate_rich_line(summary, display_width(&bounded_summary)).spans);
    }
    let mut spans = vec![
        Span::styled(
            disclosure,
            Style::default().fg(agena_tui_components::theme::muted_color()),
        ),
        Span::raw(" "),
        Span::styled(icon, Style::default().fg(tool_status_color(status))),
        Span::raw(" "),
    ];
    spans.extend(content_spans);
    let line = truncate_rich_line(Line::from(spans), usize::from(width.max(1)));
    let visible = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let copy_text = visible.strip_prefix(&chrome).unwrap_or_default().to_owned();
    out.push(
        RenderedLine::rich(line)
            .with_copy_projection(copy_text, display_width(&chrome).min(usize::from(width))),
    );
    if reason_on_next_line {
        let width = usize::from(width).max(1);
        let prefix = if width > 4 {
            crate::layout::BODY_PREFIX
        } else {
            ""
        };
        let available = width - prefix.len();
        let reason = if available <= 3 {
            truncate_display_width(&summary_text, available)
        } else {
            truncate_display_text_ellipsis(&summary_text, available)
        };
        push_single_line(out, prefix, &reason, summary_style, width as u16);
    }
}

pub(crate) const fn transcript_spinner_placeholder() -> &'static str {
    "\u{e000}"
}

/// Returns the current Unix epoch time in milliseconds for spinner animation.
pub fn current_spinner_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

/// Selects the Unicode braille spinner frame for `elapsed_millis`.
pub fn spinner_frame(elapsed_millis: u128) -> &'static str {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[((elapsed_millis / 100) % FRAMES.len() as u128) as usize]
}

/// Replaces live spinner placeholder markers in `line` with `frame`.
pub fn refresh_spinner_line(mut line: Line<'static>, frame: &str) -> Line<'static> {
    for span in &mut line.spans {
        if span.content.contains(transcript_spinner_placeholder()) {
            let mut refreshed = String::with_capacity(span.content.len());
            for character in span.content.chars() {
                if character == '\u{e000}' {
                    refreshed.push_str(frame);
                } else {
                    refreshed.push(character);
                }
            }
            span.content = refreshed.into();
        }
    }
    line
}

pub(crate) fn bounded_title_summary_parts(
    title: &str,
    summary: &str,
    max_width: usize,
) -> (String, String) {
    const SEPARATOR: &str = " · ";
    const MIN_TITLE_WIDTH: usize = 8;
    const MIN_SUMMARY_WIDTH: usize = 6;

    let title = sanitize_terminal_text(title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let summary = sanitize_terminal_text(summary)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if max_width == 0 {
        return (String::new(), String::new());
    }
    if title.is_empty() {
        return (
            truncate_display_text_ellipsis(&summary, max_width),
            String::new(),
        );
    }
    let separator_width = display_width(SEPARATOR);
    if summary.is_empty()
        || normalized_tool_text(&title) == normalized_tool_text(&summary)
        || max_width < MIN_TITLE_WIDTH + separator_width + MIN_SUMMARY_WIDTH
    {
        return (
            truncate_display_text_ellipsis(&title, max_width),
            String::new(),
        );
    }
    // Reserve useful subject text even when the title contains a long path or
    // command. Both pieces stay on one physical line at every disclosure state.
    let reserved_summary =
        display_width(&summary).min((max_width / 3).clamp(MIN_SUMMARY_WIDTH, 32));
    let title =
        truncate_display_text_ellipsis(&title, max_width - separator_width - reserved_summary);
    let summary_width = max_width - display_width(&title) - separator_width;
    (
        title,
        truncate_display_text_ellipsis(summary.as_str(), summary_width),
    )
}

fn wrapped_tool_name(invocation: &agena_domain::ToolInvocation) -> Option<&str> {
    (tool_api_display_name(&invocation.name) == Some("tools.call"))
        .then(|| invocation.input.get("tool")?.as_text())
        .flatten()
        .filter(|name| !name.trim().is_empty())
}

pub(crate) fn compact_tool_invocation_name(invocation: &agena_domain::ToolInvocation) -> String {
    compact_tool_name(wrapped_tool_name(invocation).unwrap_or(&invocation.name))
}

pub(crate) fn tool_invocation_input(
    invocation: &agena_domain::ToolInvocation,
) -> serde_json::Value {
    if wrapped_tool_name(invocation).is_some() {
        invocation
            .input
            .get("input")
            .filter(|input| matches!(input, agena_domain::StructuredValue::Object { .. }))
            .cloned()
            .map_or_else(|| serde_json::json!({}), serde_json::Value::from)
    } else {
        serde_json::Value::from(invocation.input.clone())
    }
}

pub(crate) fn compact_tool_name(name: &str) -> String {
    if let Some(display_name) = tool_api_display_name(name) {
        return display_name.to_owned();
    }
    if let Some(name) = agena_domain::ToolPermissionConfig::canonical_shell_tool_name(name.trim()) {
        return name.strip_prefix("agena.").unwrap_or(name).to_owned();
    }
    match name.trim() {
        "agena_web__fetch" | "web.fetch" | "web_fetch" | "fetch" => "web.fetch".to_string(),
        "agena_web__search" | "web.search" | "web_search" | "search" => "web.search".to_string(),
        "agena_fs_read" | "agena.fs.read" | "read" => "fs.read".to_string(),
        "agena_fs_glob" | "agena.fs.glob" | "glob" => "fs.glob".to_string(),
        "agena_fs_grep" | "agena.fs.grep" | "grep" => "fs.grep".to_string(),
        "agena_fs_apply_patch" | "agena.fs.apply_patch" | "apply_patch" => {
            "fs.apply_patch".to_string()
        }
        other => other.strip_prefix("agena.").unwrap_or(other).to_string(),
    }
}

pub(crate) fn concise_text(text: &str, max_width: usize) -> String {
    let normalized = sanitize_terminal_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_display_width(normalized.as_str(), max_width)
}

use super::transcript_ast::markdown_inline_line;
use super::{
    Color, I18n, Line, Modifier, RenderedLine, Span, Style, normalized_tool_text,
    push_markdown_document, push_multiline, push_wrapped_line, sanitize_terminal_text,
    tool_api_display_name, tool_output_preview_with_limits, truncate_display_width,
};
use crate::{PartExecutionStatusResource, truncate_rich_line};
use agena_tui_components::text::{display_width, truncate_display_text_ellipsis};

#[cfg(test)]
mod terminal_title_tests {
    use super::*;

    #[test]
    fn shell_headline_preserves_command_syntax() {
        let command =
            r#"Open interactive terminal · for i in $(seq 1 10); do echo "$i"; sleep 1; done"#;
        let mut lines = Vec::new();
        push_activity_headline(
            &mut lines,
            PartExecutionStatusResource::Completed,
            true,
            true,
            command,
            "",
            160,
            &I18n::english(),
        );
        assert!(lines[0].text.ends_with(command), "{}", lines[0].text);
        assert_eq!(lines[0].copy_text, command);
    }
}
