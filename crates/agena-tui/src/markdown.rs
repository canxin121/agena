//! Compact CJK-friendly GFM Markdown helpers shared by TUI overlays and
//! transcript parsing.

use std::borrow::Cow;

use agena_tui_components::text::sanitize_terminal_text as sanitize_display_text;
use agena_tui_components::theme;
use comrak::nodes::{AlertType, AstNode, ListType, NodeValue};
use comrak::{Arena, Options, parse_document};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Wrap bare `file://` link destinations containing unescaped spaces or inner
/// parentheses in CommonMark `<...>` angle brackets so parsers do not fall back
/// to raw Markdown text. Skips fenced code blocks and inline code spans.
pub fn protect_file_link_destinations(markdown: &str) -> Cow<'_, str> {
    if !contains_ascii_case_insensitive(markdown, "file://") {
        return Cow::Borrowed(markdown);
    }

    let mut out = String::with_capacity(markdown.len() + 16);
    let mut fence: Option<(char, usize)> = None;
    let mut changed = false;

    for (index, line) in markdown.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if let Some((marker, len)) = fence {
            out.push_str(line);
            if is_closing_fence(line, marker, len) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(line) {
            fence = Some(opened);
            out.push_str(line);
            continue;
        }
        match protect_file_links_in_line(line) {
            Cow::Borrowed(unchanged) => out.push_str(unchanged),
            Cow::Owned(updated) => {
                changed = true;
                out.push_str(&updated);
            }
        }
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(markdown)
    }
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn starts_with_file_scheme(text: &str) -> bool {
    text.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

fn is_escaped(bytes: &[u8], index: usize) -> bool {
    let mut backslashes = 0_usize;
    let mut cursor = index;
    while cursor > 0 && bytes[cursor - 1] == b'\\' {
        backslashes += 1;
        cursor -= 1;
    }
    backslashes % 2 == 1
}

fn strip_blockquote_prefix(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut pos = 0_usize;
    while pos < bytes.len() {
        let start = pos;
        let mut spaces = 0_usize;
        while pos < bytes.len() && spaces < 3 && bytes[pos] == b' ' {
            pos += 1;
            spaces += 1;
        }
        if bytes.get(pos) != Some(&b'>') {
            pos = start;
            break;
        }
        pos += 1;
        if bytes
            .get(pos)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
        {
            pos += 1;
        }
    }
    &line[pos..]
}

fn opening_fence(line: &str) -> Option<(char, usize)> {
    let rest = strip_blockquote_prefix(line);
    let indent = rest.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let after_indent = &rest[indent..];
    let marker = after_indent.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let len = after_indent
        .chars()
        .take_while(|candidate| *candidate == marker)
        .count();
    if len < 3 {
        return None;
    }
    if marker == '`' && after_indent[len..].contains('`') {
        return None;
    }
    Some((marker, len))
}

fn is_closing_fence(line: &str, marker: char, min_len: usize) -> bool {
    let rest = strip_blockquote_prefix(line);
    let indent = rest.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return false;
    }
    let after_indent = &rest[indent..];
    let len = after_indent
        .chars()
        .take_while(|candidate| *candidate == marker)
        .count();
    len >= min_len && after_indent[len..].trim().is_empty()
}

fn split_trailing_quoted_title(trimmed: &str) -> (&str, &str) {
    let bytes = trimmed.as_bytes();
    let Some(&quote) = bytes.last() else {
        return (trimmed, "");
    };
    if !matches!(quote, b'"' | b'\'') || bytes.len() < 3 {
        return (trimmed, "");
    }
    let mut i = bytes.len() - 1;
    while i > 0 {
        i -= 1;
        if bytes[i] == quote && !is_escaped(bytes, i) {
            let mut ws_start = i;
            while ws_start > 0 && matches!(bytes[ws_start - 1], b' ' | b'\t') {
                ws_start -= 1;
            }
            if ws_start < i && ws_start > 0 {
                return (&trimmed[..ws_start], &trimmed[ws_start..]);
            }
            break;
        }
    }
    (trimmed, "")
}

fn wrap_bare_file_destination(raw_inner: &str) -> Option<String> {
    let trimmed = raw_inner.trim();
    if !starts_with_file_scheme(trimmed) {
        return None;
    }
    let (url_part, title_part) = split_trailing_quoted_title(trimmed);
    if !starts_with_file_scheme(url_part) {
        return None;
    }
    if !url_part
        .bytes()
        .any(|byte| matches!(byte, b' ' | b'\t' | b'(' | b')'))
    {
        return None;
    }
    if url_part
        .bytes()
        .any(|byte| matches!(byte, b'<' | b'>' | b'\r' | b'\n'))
    {
        return None;
    }
    Some(format!("<{url_part}>{title_part}"))
}

fn protect_reference_file_definition(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|byte| **byte == b' ').count();
    if indent > 3 || bytes.get(indent) != Some(&b'[') {
        return None;
    }
    let close_bracket = line[indent + 1..].find(']')? + indent + 1;
    if bytes.get(close_bracket + 1) != Some(&b':') {
        return None;
    }
    let mut dest_start = close_bracket + 2;
    while dest_start < bytes.len() && matches!(bytes[dest_start], b' ' | b'\t') {
        dest_start += 1;
    }
    let wrapped = wrap_bare_file_destination(&line[dest_start..])?;
    Some(format!("{}{}", &line[..dest_start], wrapped))
}

fn protect_file_links_in_line(line: &str) -> Cow<'_, str> {
    if !contains_ascii_case_insensitive(line, "file://") {
        return Cow::Borrowed(line);
    }
    if let Some(updated) = protect_reference_file_definition(line) {
        return Cow::Owned(updated);
    }

    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len() + 8);
    let mut i = 0_usize;
    let mut code_span_len = 0_usize;
    let mut changed = false;

    while i < bytes.len() {
        if bytes[i] == b'`' && !is_escaped(bytes, i) {
            let run = bytes[i..].iter().take_while(|byte| **byte == b'`').count();
            if code_span_len == run {
                code_span_len = 0;
            } else if code_span_len == 0 {
                code_span_len = run;
            }
            out.push_str(&line[i..i + run]);
            i += run;
            continue;
        }

        if code_span_len == 0
            && bytes[i] == b']'
            && bytes.get(i + 1) == Some(&b'(')
            && !is_escaped(bytes, i)
        {
            let dest_start = i + 2;
            if starts_with_file_scheme(&line[dest_start..]) {
                let mut depth = 1_usize;
                let mut j = dest_start;
                while j < bytes.len() && depth > 0 {
                    if bytes[j] == b'\\' {
                        j = (j + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[j] == b'(' {
                        depth += 1;
                    } else if bytes[j] == b')' {
                        depth -= 1;
                    }
                    j += 1;
                }
                if depth == 0 {
                    let close_idx = j - 1;
                    if let Some(wrapped) = wrap_bare_file_destination(&line[dest_start..close_idx])
                    {
                        out.push_str("](");
                        out.push_str(&wrapped);
                        out.push(')');
                        changed = true;
                        i = close_idx + 1;
                        continue;
                    }
                }
            }
        }

        let ch = line[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(line)
    }
}

/// Render Markdown into sanitized, styled terminal lines for compact TUI
/// surfaces (user input prompts, permission prompts, fallback plan views).
pub fn render_compact_markdown_lines(markdown: &str) -> Vec<Line<'static>> {
    let markdown = markdown.trim();
    if markdown.is_empty() {
        return vec![Line::from("")];
    }

    let sanitized = sanitize_display_text(markdown);
    let protected = protect_file_link_destinations(&sanitized);
    let arena = Arena::new();
    let mut options = Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    options.extension.alerts = true;
    options.extension.cjk_friendly_emphasis = true;
    options.parse.smart = true;
    options.parse.relaxed_tasklist_matching = true;

    let root = parse_document(&arena, protected.as_ref(), &options);
    let mut out = Vec::new();
    render_block_children(root, "", &mut out);
    if out.is_empty() {
        out.push(Line::from(sanitized));
    }
    out
}

fn inline_code_style(style: Style) -> Style {
    let palette = theme::active_palette();
    let style = style.fg(palette.code_fg).bg(palette.code_bg);
    if palette.code_bg == Color::Reset {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

fn push_prefixed_line(out: &mut Vec<Line<'static>>, prefix: &str, mut spans: Vec<Span<'static>>) {
    if !prefix.is_empty() {
        spans.insert(
            0,
            Span::styled(prefix.to_owned(), Style::default().fg(theme::muted_color())),
        );
    }
    out.push(Line::from(spans));
}

fn render_block_children<'a>(parent: &'a AstNode<'a>, prefix: &str, out: &mut Vec<Line<'static>>) {
    let mut first = true;
    for child in parent.children() {
        if !first {
            let needs_gap = matches!(
                child.data().value,
                NodeValue::Paragraph
                    | NodeValue::Heading(_)
                    | NodeValue::CodeBlock(_)
                    | NodeValue::BlockQuote
                    | NodeValue::Alert(_)
                    | NodeValue::Table(_)
            );
            if needs_gap && out.last().is_some_and(|line| !line.spans.is_empty()) {
                push_prefixed_line(out, prefix, Vec::new());
            }
        }
        first = false;
        render_block_node(child, prefix, out);
    }
}

fn render_block_node<'a>(node: &'a AstNode<'a>, prefix: &str, out: &mut Vec<Line<'static>>) {
    match &node.data().value {
        NodeValue::Paragraph => {
            for row in collect_inline_rows(node, Style::default()) {
                push_prefixed_line(out, prefix, row);
            }
        }
        NodeValue::Heading(heading) => {
            let heading_style = Style::default()
                .fg(theme::accent_color())
                .add_modifier(Modifier::BOLD);
            let marker = match heading.level {
                1 => "▌ ",
                2 => "▎ ",
                _ => "▸ ",
            };
            for (idx, mut row) in collect_inline_rows(node, heading_style)
                .into_iter()
                .enumerate()
            {
                if idx == 0 {
                    row.insert(0, Span::styled(marker.to_owned(), heading_style));
                }
                push_prefixed_line(out, prefix, row);
            }
        }
        NodeValue::BlockQuote => {
            let quote_prefix = format!("{prefix}┃ ");
            render_block_children(node, &quote_prefix, out);
        }
        NodeValue::Alert(alert) => {
            let (label, color) = match alert.alert_type {
                AlertType::Note => ("NOTE", theme::info_color()),
                AlertType::Tip => ("TIP", theme::success_color()),
                AlertType::Important => ("IMPORTANT", theme::accent_color()),
                AlertType::Warning => ("WARNING", theme::warning_color()),
                AlertType::Caution => ("CAUTION", theme::danger_color()),
            };
            let title = alert
                .title
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(label);
            let quote_prefix = format!("{prefix}┃ ");
            push_prefixed_line(
                out,
                &quote_prefix,
                vec![Span::styled(
                    sanitize_display_text(title),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )],
            );
            render_block_children(node, &quote_prefix, out);
        }
        NodeValue::CodeBlock(code) => {
            let lang = code.info.split_whitespace().next().unwrap_or("");
            if !lang.is_empty() {
                push_prefixed_line(
                    out,
                    prefix,
                    vec![Span::styled(
                        format!("─── {} ", sanitize_display_text(lang)),
                        Style::default().fg(theme::muted_color()),
                    )],
                );
            }
            let code_style = inline_code_style(Style::default());
            for line in code.literal.trim_end_matches('\n').split('\n') {
                push_prefixed_line(
                    out,
                    prefix,
                    vec![Span::styled(
                        format!("  {}", sanitize_display_text(line)),
                        code_style,
                    )],
                );
            }
        }
        NodeValue::List(list) => {
            let mut ordinal = list.start;
            for item in node.children() {
                let marker = match &item.data().value {
                    NodeValue::TaskItem(task) => {
                        if task.symbol.is_some() {
                            "☑ ".to_owned()
                        } else {
                            "☐ ".to_owned()
                        }
                    }
                    _ => match list.list_type {
                        ListType::Bullet => "• ".to_owned(),
                        ListType::Ordered => {
                            let current = ordinal;
                            ordinal += 1;
                            format!("{current}. ")
                        }
                    },
                };
                render_list_item(item, prefix, &marker, out);
            }
        }
        NodeValue::Table(_) => {
            for row in node.children() {
                let is_header = matches!(row.data().value, NodeValue::TableRow(true));
                let base_style = if is_header {
                    Style::default()
                        .fg(theme::accent_color())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let mut spans = Vec::new();
                for (cell_idx, cell) in row.children().enumerate() {
                    if cell_idx > 0 {
                        spans.push(Span::styled(
                            " │ ".to_owned(),
                            Style::default().fg(theme::muted_color()),
                        ));
                    }
                    for row_spans in collect_inline_rows(cell, base_style) {
                        spans.extend(row_spans);
                    }
                }
                push_prefixed_line(out, prefix, spans);
            }
        }
        NodeValue::ThematicBreak => {
            push_prefixed_line(
                out,
                prefix,
                vec![Span::styled(
                    "────────────────".to_owned(),
                    Style::default().fg(theme::muted_color()),
                )],
            );
        }
        _ => {
            let rows = collect_inline_rows(node, Style::default());
            for row in rows {
                if !row.is_empty() {
                    push_prefixed_line(out, prefix, row);
                }
            }
        }
    }
}

fn render_list_item<'a>(
    item: &'a AstNode<'a>,
    prefix: &str,
    marker: &str,
    out: &mut Vec<Line<'static>>,
) {
    let continuation = format!("{prefix}{}", " ".repeat(marker.chars().count()));
    let mut first_block = true;
    for child in item.children() {
        if first_block && matches!(child.data().value, NodeValue::Paragraph) {
            let rows = collect_inline_rows(child, Style::default());
            for (row_idx, mut row) in rows.into_iter().enumerate() {
                if row_idx == 0 {
                    row.insert(
                        0,
                        Span::styled(
                            marker.to_owned(),
                            Style::default().fg(theme::accent_color()),
                        ),
                    );
                    push_prefixed_line(out, prefix, row);
                } else {
                    push_prefixed_line(out, &continuation, row);
                }
            }
        } else {
            render_block_node(child, &continuation, out);
        }
        first_block = false;
    }
}

fn collect_inline_rows<'a>(node: &'a AstNode<'a>, style: Style) -> Vec<Vec<Span<'static>>> {
    let mut rows = vec![Vec::new()];
    append_inline_nodes(node, style, &mut rows);
    rows
}

fn plain_text_of_inlines<'a>(node: &'a AstNode<'a>) -> String {
    let mut text = String::new();
    for child in node.children() {
        match &child.data().value {
            NodeValue::Text(value) => text.push_str(value),
            NodeValue::Code(code) => text.push_str(&code.literal),
            NodeValue::SoftBreak => text.push(' '),
            NodeValue::LineBreak => text.push('\n'),
            _ => text.push_str(&plain_text_of_inlines(child)),
        }
    }
    text
}

fn append_inline_nodes<'a>(
    parent: &'a AstNode<'a>,
    style: Style,
    rows: &mut Vec<Vec<Span<'static>>>,
) {
    for child in parent.children() {
        match &child.data().value {
            NodeValue::Text(text) => {
                rows.last_mut()
                    .expect("inline rows never empty")
                    .push(Span::styled(sanitize_display_text(text), style));
            }
            NodeValue::Code(code) => {
                rows.last_mut()
                    .expect("inline rows never empty")
                    .push(Span::styled(
                        sanitize_display_text(&code.literal),
                        inline_code_style(style),
                    ));
            }
            NodeValue::Emph => {
                append_inline_nodes(child, style.add_modifier(Modifier::ITALIC), rows);
            }
            NodeValue::Strong => {
                append_inline_nodes(child, style.add_modifier(Modifier::BOLD), rows);
            }
            NodeValue::Strikethrough => {
                append_inline_nodes(child, style.add_modifier(Modifier::CROSSED_OUT), rows);
            }
            NodeValue::Link(link) => {
                let link_style = style
                    .fg(theme::info_color())
                    .add_modifier(Modifier::UNDERLINED);
                append_inline_nodes(child, link_style, rows);
                let label = plain_text_of_inlines(child);
                let url = link.url.trim();
                if !url.is_empty() && label.trim() != url {
                    rows.last_mut()
                        .expect("inline rows never empty")
                        .push(Span::styled(
                            format!(" ({})", sanitize_display_text(url)),
                            Style::default().fg(theme::muted_color()),
                        ));
                }
            }
            NodeValue::Image(image) => {
                let alt = plain_text_of_inlines(child);
                let label = if alt.trim().is_empty() {
                    image.url.as_str()
                } else {
                    alt.as_str()
                };
                rows.last_mut()
                    .expect("inline rows never empty")
                    .push(Span::styled(
                        format!("[img: {}]", sanitize_display_text(label)),
                        style.fg(theme::info_color()),
                    ));
            }
            NodeValue::SoftBreak => {
                rows.last_mut()
                    .expect("inline rows never empty")
                    .push(Span::styled(" ".to_owned(), style));
            }
            NodeValue::LineBreak => rows.push(Vec::new()),
            NodeValue::HtmlInline(html)
                if html.trim().eq_ignore_ascii_case("<br>")
                    || html.trim().eq_ignore_ascii_case("<br/>")
                    || html.trim().eq_ignore_ascii_case("<br />") =>
            {
                rows.push(Vec::new());
            }
            _ => append_inline_nodes(child, style, rows),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_file_link_destinations_handles_spaces_parens_and_code() {
        assert_eq!(
            protect_file_link_destinations("[a.rs](file:///tmp/my dir/a.rs#L1)"),
            "[a.rs](<file:///tmp/my dir/a.rs#L1>)"
        );
        assert_eq!(
            protect_file_link_destinations("[a.rs](file:///tmp/my (dir)/a.rs#L1 \"Note\")"),
            "[a.rs](<file:///tmp/my (dir)/a.rs#L1> \"Note\")"
        );
        assert_eq!(
            protect_file_link_destinations("`[a.rs](file:///tmp/my dir/a.rs)`"),
            "`[a.rs](file:///tmp/my dir/a.rs)`"
        );
        assert_eq!(
            protect_file_link_destinations("```\n[a.rs](file:///tmp/my dir/a.rs)\n```"),
            "```\n[a.rs](file:///tmp/my dir/a.rs)\n```"
        );
        assert_eq!(
            protect_file_link_destinations("[a.rs](file:///tmp/a.rs \"Title\")"),
            "[a.rs](file:///tmp/a.rs \"Title\")"
        );
        assert_eq!(
            protect_file_link_destinations("[ref]: file:///tmp/my dir/a.rs"),
            "[ref]: <file:///tmp/my dir/a.rs>"
        );
    }

    #[test]
    fn compact_markdown_renders_cjk_bold_file_links_tasks_and_tables() {
        let lines = render_compact_markdown_lines(
            "**中文（括号）**测试 与 [stdio.rs](file:///tmp/my dir/stdio.rs#L5)\n\n- [x] 已完成\n- [ ] 待处理\n\n| 列A | 列B |\n| --- | --- |\n| `a` | **说明：**ok |",
        );
        let rendered = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("中文（括号）测试"), "{rendered}");
        assert!(!rendered.contains("**中文"), "{rendered}");
        assert!(
            rendered.contains("stdio.rs (file:///tmp/my dir/stdio.rs#L5)"),
            "{rendered}"
        );
        assert!(!rendered.contains("[stdio.rs]("), "{rendered}");
        assert!(rendered.contains("☑ 已完成"), "{rendered}");
        assert!(rendered.contains("☐ 待处理"), "{rendered}");
        assert!(rendered.contains("说明：ok"), "{rendered}");
        assert!(!rendered.contains("**说明"), "{rendered}");
    }
}
