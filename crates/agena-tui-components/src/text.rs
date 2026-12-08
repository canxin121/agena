//! Text measurement and rendering helpers.

use std::borrow::Cow;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};
use textwrap::{Options as WrapOptions, WordSplitter, wrap};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::layout::wrapped_text_height;

/// Spec of a header row.
pub struct HeaderRowSpec<'a> {
    pub left: Cow<'a, str>,
    pub right: Option<Cow<'a, str>>,
    pub left_style: Style,
    pub right_style: Style,
}

/// Visible text and the right label's starting column relative to the row.
pub struct HeaderRowPlacement {
    pub left: String,
    pub right: String,
    pub right_column: u16,
}

impl HeaderRowPlacement {
    /// Renders the aligned left and right header strings separated by padding spaces.
    pub fn display_text(&self) -> String {
        if self.right.is_empty() {
            return self.left.clone();
        }
        let gap = usize::from(self.right_column).saturating_sub(display_width(&self.left));
        format!(
            "{}{}{right}",
            self.left,
            " ".repeat(gap),
            right = self.right
        )
    }
}

/// Computes a `HeaderRowPlacement` fitting `left` and `right` within `width` columns.
pub fn layout_header_row(left: &str, right: &str, width: u16) -> HeaderRowPlacement {
    let left = sanitize_single_line_text(left);
    let right = sanitize_single_line_text(right);
    if right.trim().is_empty() {
        return HeaderRowPlacement {
            left: truncate_display_text(&left, usize::from(width)),
            right: String::new(),
            right_column: width,
        };
    }

    let width = usize::from(width);
    let right_budget = if width < 52 {
        (width / 2).max(8)
    } else {
        (width * 2 / 5).max(16)
    }
    .min(width);
    let right = truncate_display_text(&right, right_budget);
    let right_column = width.saturating_sub(display_width(&right));
    let left_column_width = right_column.saturating_sub(1);
    let left_budget = left_column_width
        .saturating_sub(1)
        .max(1)
        .min(left_column_width);
    HeaderRowPlacement {
        left: truncate_display_text(&left, left_budget),
        right,
        right_column: right_column as u16,
    }
}

/// Spec of wrapped text.
pub struct WrappedTextSpec<'a> {
    pub text: Cow<'a, str>,
    pub style: Style,
}

/// Renders a left/right aligned header row into `area`.
pub fn render_header_row(frame: &mut Frame, area: Rect, spec: &HeaderRowSpec<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let placement = layout_header_row(&spec.left, spec.right.as_deref().unwrap_or(""), area.width);
    if !placement.left.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(placement.left, spec.left_style)),
            Rect {
                width: placement.right_column,
                ..area
            },
        );
    }
    if !placement.right.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(placement.right, spec.right_style)),
            Rect {
                x: area.x.saturating_add(placement.right_column),
                width: area.width.saturating_sub(placement.right_column),
                ..area
            },
        );
    }
}

/// Wraps a `WrappedTextSpec` into styled `Line` rows for `width`.
pub fn build_wrapped_text_lines(spec: &WrappedTextSpec<'_>, width: u16) -> Vec<Line<'static>> {
    let normalized = trim_empty_line_edges(spec.text.as_ref());
    if normalized.is_empty() {
        return Vec::new();
    }
    let available = width.max(1) as usize;
    let options = WrapOptions::new(available)
        .break_words(false)
        .word_splitter(WordSplitter::NoHyphenation);

    normalized
        .split('\n')
        .flat_map(|line| {
            let wrapped = wrap(line, options.clone());
            if wrapped.is_empty() {
                vec![Line::from(Span::styled(String::new(), spec.style))]
            } else {
                wrapped
                    .into_iter()
                    .map(|segment| Line::from(Span::styled(segment.into_owned(), spec.style)))
                    .collect::<Vec<_>>()
            }
        })
        .collect()
}

/// Renders wrapped text from `spec` into `area`.
pub fn render_wrapped_text(frame: &mut Frame, area: Rect, spec: &WrappedTextSpec<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines = build_wrapped_text_lines(spec, area.width);
    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        area,
    );
}

/// Joins non-empty trimmed segments with an inline separator.
pub fn join_inline_segments<I, S>(segments: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    segments
        .into_iter()
        .filter_map(|segment| {
            let segment = segment.as_ref().trim();
            (!segment.is_empty()).then(|| segment.to_string())
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Formats a `key=value` inline status segment.
pub fn format_key_value_segment(key: &str, value: &str) -> String {
    format!("{key}={value}")
}

/// Truncates `text` to `max_width` display columns using the default ellipsis suffix.
pub fn truncate_display_text(text: &str, max_width: usize) -> String {
    truncate_display_text_with_suffix(text, max_width, "...")
}

/// Truncate and left-align text in a column of exactly `width` cells.
pub fn format_display_column(text: &str, width: usize, suffix: &str) -> String {
    let text = truncate_display_text_with_suffix(text, width, suffix);
    let padding = width.saturating_sub(display_width(&text));
    format!("{text}{}", " ".repeat(padding))
}

/// Formats a row into fixed-width terminal columns after applying a caller's
/// display-text normalization policy.
pub fn format_fixed_columns<F>(columns: &[(&str, usize)], width: u16, mut normalize: F) -> String
where
    F: FnMut(&str) -> String,
{
    let mut output = String::new();
    let mut remaining = usize::from(width);
    for (index, (text, size)) in columns.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        if index > 0 {
            output.push_str(" ".repeat(remaining.min(2)).as_str());
            if remaining <= 2 {
                break;
            }
            remaining -= 2;
        }
        let size = (*size).min(remaining);
        output.push_str(&format_display_column(&normalize(text), size, "..."));
        remaining -= size;
    }
    output
}

/// Truncate a path-like label in the middle so both its root/context and its
/// distinguishing tail remain visible.
pub fn truncate_display_text_middle(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if clip_display_prefix(text, max_width).len() == text.len() {
        return text.to_string();
    }
    let content_budget = max_width - 1;
    let prefix_budget = content_budget / 2;
    let suffix_budget = content_budget - prefix_budget;
    let prefix = clip_display_prefix(text, prefix_budget);
    let tail = clip_display_tail(&text[prefix.len()..], suffix_budget);
    format!("{prefix}…{tail}")
}

/// Keep the longest fitting tail, reserving space for `prefix` when eliding text.
pub fn truncate_display_text_tail(text: &str, max_width: usize, prefix: &str) -> String {
    if max_width == 0 {
        return String::new();
    }
    if clip_display_prefix(text, max_width).len() == text.len() {
        return text.to_string();
    }
    let width = display_width(prefix);
    if width >= max_width {
        return clip_display_width(prefix, max_width);
    }
    [prefix, clip_display_tail(text, max_width - width)].concat()
}

/// Elide the end with a single-cell ellipsis, dropping trailing whitespace
/// before the marker when the text is truncated.
pub fn truncate_display_text_ellipsis(text: &str, max_width: usize) -> String {
    let (visible, suffix) = display_text_parts(text, max_width, "…");
    let visible = if suffix.is_empty() {
        visible
    } else {
        trim_grapheme_whitespace(visible)
    };
    [visible, suffix].concat()
}

/// Truncates `text` to `max_width` display columns, appending `suffix` when truncated.
pub fn truncate_display_text_with_suffix(text: &str, max_width: usize, suffix: &str) -> String {
    let (visible, suffix) = display_text_parts(text, max_width, suffix);
    [visible, suffix].concat()
}

/// Clip a styled line to `max_width` cells, returning whether text was omitted.
/// The optional suffix takes the last visible grapheme's style or the line's
/// style when no text fits. Graphemes that span styles use their leading style.
pub fn truncate_line_display_width(
    mut line: Line<'static>,
    max_width: usize,
    suffix: Option<&str>,
) -> (Line<'static>, bool) {
    let text = spans_plain_text(&line.spans);
    let (visible, suffix) = display_text_parts(&text, max_width, suffix.unwrap_or(""));
    let truncated = visible.len() < text.len();
    if !truncated && line.spans.len() <= 1 {
        return (line, false);
    }

    let mut spans = Vec::new();
    let visible = if suffix.is_empty() {
        visible
    } else {
        trim_grapheme_whitespace(visible)
    };
    let mut previous_span = None;
    for grapheme in styled_graphemes(visible, &line.spans) {
        if suffix.is_empty() && previous_span != Some(grapheme.span_index) {
            spans.push(Span::styled(grapheme.text.to_owned(), grapheme.style));
        } else {
            push_styled_text(&mut spans, grapheme.text, grapheme.style);
        }
        previous_span = Some(grapheme.span_index);
    }
    if !suffix.is_empty() {
        let style = spans.last().map_or(line.style, |span| span.style);
        push_styled_text(&mut spans, suffix, style);
    }
    line.spans = spans;
    (line, truncated)
}

fn display_text_parts<'a>(text: &'a str, max_width: usize, suffix: &'a str) -> (&'a str, &'a str) {
    let visible = clip_display_prefix(text, max_width);
    if visible.len() == text.len() || suffix.is_empty() {
        return (visible, "");
    }
    let suffix_width = display_width(suffix);
    if suffix_width >= max_width {
        return ("", clip_display_prefix(suffix, max_width));
    }
    (
        clip_display_prefix(visible, max_width - suffix_width),
        suffix,
    )
}

fn trim_grapheme_whitespace(text: &str) -> &str {
    let end = text
        .grapheme_indices(true)
        .rfind(|(_, grapheme)| !grapheme.chars().all(char::is_whitespace))
        .map_or(0, |(offset, grapheme)| offset + grapheme.len());
    &text[..end]
}

/// Trims leading and trailing blank lines from multiline `text`.
pub fn trim_empty_line_edges(text: &str) -> String {
    let lines = text.split('\n').collect::<Vec<_>>();
    let Some(first_non_empty) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return String::new();
    };
    let last_non_empty = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .unwrap_or(first_non_empty);
    lines[first_non_empty..=last_non_empty].join("\n")
}

/// Extracts unstyled plain text from a ratatui `Line`.
pub fn line_plain_text(line: &Line<'_>) -> String {
    spans_plain_text(&line.spans).into_owned()
}

/// Concatenates the text content of a slice of ratatui `Span`s.
pub fn spans_plain_text<'a>(spans: &'a [Span<'_>]) -> Cow<'a, str> {
    match spans {
        [] => Cow::Borrowed(""),
        [span] => Cow::Borrowed(span.content.as_ref()),
        _ => Cow::Owned(spans.iter().map(|span| span.content.as_ref()).collect()),
    }
}

/// Single grapheme cluster paired with its byte offset, display width, and `Style`.
pub struct StyledGrapheme<'a> {
    pub offset: usize,
    pub text: &'a str,
    pub span_index: usize,
    pub style: Style,
}

/// Segment flattened span text (or a grapheme-aligned prefix of it) and use
/// the style at the start of each grapheme. Ratatui segments every span on its
/// own, so a grapheme must be emitted under a single style.
pub fn styled_graphemes<'a>(
    text: &'a str,
    spans: &'a [Span<'_>],
) -> impl Iterator<Item = StyledGrapheme<'a>> {
    let mut span_ends = spans
        .iter()
        .enumerate()
        .scan(0, |end, (index, span)| {
            *end += span.content.len();
            Some((*end, index, span.style))
        })
        .peekable();
    text.grapheme_indices(true).map(move |(offset, grapheme)| {
        while span_ends.peek().is_some_and(|(end, _, _)| *end <= offset) {
            span_ends.next();
        }
        let (_, span_index, style) = span_ends.peek().copied().unwrap_or_default();
        StyledGrapheme {
            offset,
            text: grapheme,
            span_index,
            style,
        }
    })
}

/// Append text to a row, coalescing adjacent runs with the same style.
pub fn push_styled_text(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if let Some(last) = spans.last_mut().filter(|span| span.style == style) {
        last.content.to_mut().push_str(text);
    } else {
        spans.push(Span::styled(text.to_owned(), style));
    }
}

/// Restyle whole graphemes that overlap a display-cell range. Returns the
/// line's display width for callers that also draw a selection past its end.
pub fn style_line_cells(
    mut line: Line<'static>,
    range: std::ops::Range<usize>,
    style: impl Fn(Style) -> Style,
) -> (Line<'static>, usize) {
    let mut column = 0;
    let mut spans = Vec::new();
    let text = spans_plain_text(&line.spans);
    for grapheme in styled_graphemes(&text, &line.spans) {
        let base = grapheme.style;
        let end = column + grapheme_display_width(grapheme.text);
        let selected = range.start < range.end && column < range.end && end > range.start;
        push_styled_text(
            &mut spans,
            grapheme.text,
            if selected { style(base) } else { base },
        );
        column = end;
    }
    line.spans = spans;
    (line, column)
}

/// Extracts newline-joined plain text from a ratatui `Text`.
pub fn text_plain_text(text: &Text<'_>) -> String {
    text.lines
        .iter()
        .map(line_plain_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Computes the wrapped row height of a slice of styled `Line`s at `width`.
pub fn wrapped_lines_height(lines: &[Line<'_>], width: u16) -> u16 {
    lines
        .iter()
        .map(|line| wrapped_text_height(line_plain_text(line).as_str(), width))
        .fold(0_u16, u16::saturating_add)
        .max(1)
}

/// Computes the wrapped row height of a ratatui `Text` at `width`.
pub fn wrapped_text_height_for_text(text: &Text<'_>, width: u16) -> u16 {
    wrapped_lines_height(text.lines.as_slice(), width)
}

/// Computes bordered text height clamped between `min_body` and `max_body`.
pub fn bordered_text_height(text: &Text<'_>, width: u16, min_body: u16, max_body: u16) -> u16 {
    wrapped_text_height_for_text(text, width.saturating_sub(2))
        .clamp(min_body, max_body)
        .saturating_add(2)
}

/// Strip CSI, OSC and single-character terminal escapes without consuming a
/// partial UTF-8 character after a malformed sequence. Does not change text
/// layout or control-character policy; those belong to the display consumer.
pub fn strip_terminal_ansi_sequences(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] != 0x1b {
            let ch = text[index..].chars().next().unwrap_or_default();
            out.push(ch);
            index += ch.len_utf8();
            continue;
        }

        index += 1;
        if index >= bytes.len() {
            break;
        }

        match bytes[index] {
            b'[' => {
                index += 1;
                while index < bytes.len() {
                    let byte = bytes[index];
                    // Escape sequences may only contain ASCII parameter bytes.
                    // A non-ASCII byte means the sequence was truncated and the
                    // rest is real text: stop so it is emitted below and we
                    // never land mid-way through a multi-byte char.
                    if !byte.is_ascii() {
                        break;
                    }
                    index += 1;
                    if (0x40..=0x7e).contains(&byte) {
                        break;
                    }
                }
            }
            b']' => {
                // OSC control strings can contain UTF-8 payloads. Both
                // terminators are ASCII and leave the index at a boundary.
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        0x07 => {
                            index += 1;
                            break;
                        }
                        0x1b if bytes.get(index + 1) == Some(&b'\\') => {
                            index += 2;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            }
            _ => {
                // Single-char escape (e.g. ESC M). Skip it only when it is a
                // plain ASCII byte; a non-ASCII leading byte is the start of a
                // multi-byte char and must be emitted as text.
                if bytes[index].is_ascii() {
                    index += 1;
                }
            }
        }
    }

    out
}

/// Terminal-safe multiline display text. Preserve LF and tab for callers that
/// lay out paragraphs or expand tab stops; remove CR and bidi controls, and
/// replace other control characters with spaces. This never mutates source or
/// clipboard text. Editor storage applies its own explicit tab expansion.
pub fn sanitize_terminal_text(text: &str) -> String {
    let stripped = strip_terminal_ansi_sequences(text).replace('\r', "");
    stripped
        .chars()
        .filter_map(|ch| match ch {
            '\n' | '\t' => Some(ch),
            '\u{200e}' | '\u{200f}' => None,
            '\u{202a}'..='\u{202e}' => None,
            '\u{2066}'..='\u{2069}' => None,
            ch if ch.is_control() => Some(' '),
            _ => Some(ch),
        })
        .collect()
}

/// Terminal-safe display text for a single row without tab stops.
pub fn sanitize_single_line_text(text: &str) -> String {
    sanitize_terminal_text(text).replace(['\n', '\t'], " ")
}

/// Width used by Ratatui's terminal cells for one grapheme. Halfwidth katakana
/// voiced marks occupy a cell of their own on terminals, even when Unicode
/// segmentation groups them with their base.
pub fn grapheme_display_width(grapheme: &str) -> usize {
    let sound_marks = grapheme
        .chars()
        .filter(|ch| matches!(ch, '\u{ff9e}' | '\u{ff9f}'))
        .count();
    grapheme.width().saturating_add(sound_marks)
}

/// Computes the terminal cell display width of `text` across grapheme clusters.
pub fn display_width(text: &str) -> usize {
    text.graphemes(true).map(grapheme_display_width).sum()
}

/// Byte offset after the grapheme starting at `index`, a UTF-8 boundary.
pub fn next_grapheme_boundary(text: &str, index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    let grapheme = text[index..].graphemes(true).next().unwrap_or_default();
    index + grapheme.len()
}

/// Take a grapheme-aligned prefix within both display-cell and UTF-8 byte budgets.
pub fn clip_display_width_and_bytes(text: &str, max_width: usize, max_bytes: usize) -> &str {
    clip_grapheme_prefix(text, max_width, max_bytes, grapheme_display_width)
}

/// Take a grapheme-aligned prefix within a Unicode scalar count budget.
pub fn clip_grapheme_chars(text: &str, max_chars: usize) -> &str {
    clip_grapheme_prefix(text, max_chars, usize::MAX, |grapheme| {
        grapheme.chars().count()
    })
}

fn clip_grapheme_prefix(
    text: &str,
    mut remaining: usize,
    max_bytes: usize,
    measure: impl Fn(&str) -> usize,
) -> &str {
    if remaining == 0 || max_bytes == 0 {
        return "";
    }
    for (offset, grapheme) in text.grapheme_indices(true) {
        if offset + grapheme.len() > max_bytes {
            return &text[..offset];
        }
        let Some(next) = remaining.checked_sub(measure(grapheme)) else {
            return &text[..offset];
        };
        remaining = next;
    }
    text
}

fn clip_display_prefix(text: &str, max_width: usize) -> &str {
    clip_display_width_and_bytes(text, max_width, usize::MAX)
}

fn clip_display_tail(text: &str, mut remaining: usize) -> &str {
    if remaining == 0 {
        return "";
    }
    for (offset, grapheme) in text.grapheme_indices(true).rev() {
        let Some(next) = remaining.checked_sub(grapheme_display_width(grapheme)) else {
            return &text[offset + grapheme.len()..];
        };
        remaining = next;
    }
    text
}

/// Take a prefix that fits the display-column budget, without splitting a
/// grapheme (including combining marks and ZWJ emoji). The input is already
/// display text: sanitization and ellipsis policy belong to the caller.
pub fn clip_display_width(text: &str, max_width: usize) -> String {
    clip_display_prefix(text, max_width).to_owned()
}

/// Sanitize terminal text and hard-clip it to a display-column budget.
pub fn truncate_display_width(text: &str, max_width: usize) -> String {
    clip_display_width(&sanitize_terminal_text(text), max_width)
}

/// Copy complete graphemes overlapping a display-column range. Do not apply
/// display sanitization: the caller has already selected its copy projection.
pub fn display_cell_slice(text: &str, range: std::ops::Range<usize>) -> String {
    let mut column = 0_usize;
    text.graphemes(true)
        .filter(|grapheme| {
            let width = grapheme_display_width(grapheme);
            let start = column;
            let end = column.saturating_add(width);
            column = end;
            start < range.end && end > range.start
        })
        .collect()
}

#[cfg(test)]
mod terminal_text_tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, layout::Alignment, style::Color};

    #[test]
    fn display_sanitization_preserves_multiline_layout_and_unicode() {
        let text = "\u{1b}[31m中\u{1b}[0m\t🙂\r\nnext\u{7}\u{202e}";
        assert_eq!(sanitize_terminal_text(text), "中\t🙂\nnext ");
        assert_eq!(text, "\u{1b}[31m中\u{1b}[0m\t🙂\r\nnext\u{7}\u{202e}");
    }

    #[test]
    fn strips_osc_and_preserves_unicode_after_partial_escapes() {
        for terminator in ["\x07", "\x1b\\"] {
            let text = format!("前\x1b]0;窗口 👩‍💻{terminator}後");
            assert_eq!(strip_terminal_ansi_sequences(&text), "前後");
        }
        assert_eq!(strip_terminal_ansi_sequences("a\x1b]0;窗口"), "a");
        for text in ["\u{1b}[中", "\u{1b}中"] {
            assert_eq!(strip_terminal_ansi_sequences(text), "中");
        }
    }

    #[test]
    fn clipping_never_splits_wide_or_combining_graphemes() {
        assert_eq!(clip_display_width("中a", 1), "");
        assert_eq!(clip_display_width("中a", 2), "中");
        assert_eq!(clip_display_width("e\u{301}x", 1), "e\u{301}");
        assert_eq!(clip_display_width("👩\u{200d}💻x", 2), "👩\u{200d}💻");
        assert_eq!(clip_display_width("a", 0), "");
    }

    #[test]
    fn cell_slices_copy_whole_overlapping_graphemes() {
        assert_eq!(display_cell_slice("a中b", 2..3), "中");
        assert_eq!(display_cell_slice("a👩\u{200d}💻b", 2..3), "👩\u{200d}💻");
        assert_eq!(display_cell_slice("ae\u{301}b", 1..2), "e\u{301}");
    }

    #[test]
    fn display_elision_keeps_whole_graphemes_at_narrow_widths() {
        let text = "界e\u{301}👩‍💻";
        for (width, head, tail) in [(0, "", ""), (1, "…", "…"), (2, "…", "…"), (3, "界…", "…👩‍💻")]
        {
            assert_eq!(truncate_display_text_ellipsis(text, width), head);
            assert_eq!(truncate_display_text_tail(text, width, "…"), tail);
        }
        assert_eq!(
            truncate_display_text_tail("long/e\u{301}", 2, "…"),
            "…e\u{301}"
        );
        assert_eq!(truncate_display_text_tail("界", 2, "…"), "界");
        assert_eq!(truncate_display_text_tail("long", 2, "界:"), "界");
        assert_eq!(
            truncate_display_text_ellipsis("e\u{301} xyz", 3),
            "e\u{301}…"
        );
        assert_eq!(truncate_display_text_ellipsis("a ", 2), "a ");
    }

    #[test]
    fn rich_truncation_measures_graphemes_across_styles_and_preserves_line_metadata() {
        let leading_emoji_style = Style::default().fg(Color::Green);
        let leading_letter_style = Style::default().fg(Color::Yellow);
        let line = Line::from(vec![
            Span::raw("界"),
            Span::styled("e", leading_letter_style),
            Span::raw(""),
            Span::styled("\u{301}👩", leading_emoji_style),
            Span::raw("\u{200d}"),
            Span::styled("💻z", Style::default().fg(Color::Blue)),
        ])
        .style(Style::default().bg(Color::Red))
        .right_aligned();

        for (width, hard, elided) in [
            (0, "", ""),
            (1, "", "…"),
            (2, "界", "…"),
            (3, "界e\u{301}", "界…"),
            (4, "界e\u{301}", "界e\u{301}…"),
            (5, "界e\u{301}👩‍💻", "界e\u{301}…"),
            (6, "界e\u{301}👩‍💻z", "界e\u{301}👩‍💻z"),
        ] {
            for (suffix, expected) in [(None, hard), (Some("…"), elided)] {
                let (visible, clipped) = truncate_line_display_width(line.clone(), width, suffix);
                assert_eq!(line_plain_text(&visible), expected, "{width} {suffix:?}");
                assert_eq!(clipped, width < 6);
                assert_eq!(visible.style, line.style);
                assert_eq!(visible.alignment, Some(Alignment::Right));
            }
        }

        let (visible, _) = truncate_line_display_width(line, 6, None);
        let mut terminal = Terminal::new(TestBackend::new(6, 1)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new(visible), frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "界");
        assert_eq!(buffer[(2, 0)].symbol(), "e\u{301}");
        assert_eq!(buffer[(2, 0)].fg, Color::Yellow);
        assert_eq!(buffer[(3, 0)].symbol(), "👩‍💻");
        assert_eq!(buffer[(3, 0)].fg, Color::Green);
        assert_eq!(buffer[(5, 0)].symbol(), "z");
    }

    #[test]
    fn header_placement_projects_exactly_the_cells_drawn() {
        for (width, right, projected, right_column) in [
            (0, "界right", "", 0),
            (1, "界right", ".", 0),
            (2, "界right", "..", 0),
            (3, "界right", "...", 0),
            (3, "界", " 界", 1),
            (4, "界", ". 界", 2),
            (11, "👩‍💻", "title    👩‍💻", 9),
            (11, "界\tx", "title  界 x", 7),
            (11, " ", "title", 11),
        ] {
            let placement = layout_header_row("title", right, width);
            assert_eq!(placement.right_column, right_column);
            assert_eq!(placement.display_text(), projected);
            let mut terminal = Terminal::new(TestBackend::new(width + 2, 1)).unwrap();
            terminal
                .draw(|frame| {
                    render_header_row(
                        frame,
                        Rect::new(1, 0, width, 1),
                        &HeaderRowSpec {
                            left: "title".into(),
                            right: Some(right.into()),
                            left_style: Style::default().fg(Color::Yellow),
                            right_style: Style::default().fg(Color::Green),
                        },
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let mut x = 1;
            for grapheme in projected.graphemes(true) {
                assert_eq!(buffer[(x, 0)].symbol(), grapheme, "{width} {right} at {x}");
                x += grapheme_display_width(grapheme) as u16;
            }
            if !placement.right.is_empty() {
                assert_eq!(buffer[(right_column + 1, 0)].fg, Color::Green);
            }
            assert_eq!(buffer[(0, 0)].symbol(), " ");
            assert_eq!(buffer[(width + 1, 0)].symbol(), " ");
        }
    }
}
