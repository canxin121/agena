//! Incremental, bounded terminal observations owned entirely by the TUI.
//! Escape sequences are interpreted into cells, never sent to the outer tty.

use crate::RenderedLine;
use crate::layout::{BODY_PREFIX, CONTENT_GUTTER, CONTENT_PREFIX};
use agena_domain::{ContentCursor, ContentPage, ContentPayload, ContentResource, ContentState};
use agena_tui_components::text::{line_plain_text, truncate_line_display_width};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::sync::Arc;

#[derive(Debug, Clone)]
/// Immutable source text and seed documents for client-local content rendering.
pub struct ContentFrame {
    /// Original text and authorized seed docs for client-local live projections.
    pub source_text: Arc<str>,
    pub inline_ui: Option<agena_domain::InlineUiReferences>,
    pub resource: ContentResource,
    pub lines: Vec<Line<'static>>,
    pub wrapped: Vec<bool>,
    pub terminal_size: Option<(u16, u16)>,
    pub gap: bool,
    pub windowed: bool,
    pub text: Arc<str>,
    pub document: Option<Arc<agena_domain::ContentDocument>>,
}

impl ContentFrame {
    pub(crate) fn truncation_notice(&self) -> Option<&'static str> {
        if self.gap {
            Some("content-gap")
        } else if self.windowed {
            Some("content-window")
        } else {
            None
        }
    }
}

/// Stateful view pairing inline UI references with an active cursor and content frame.
pub struct ContentView {
    inline_ui: Option<agena_domain::InlineUiReferences>,
    pub cursor: Option<ContentCursor>,
    pub frame: Option<Arc<ContentFrame>>,
    parser: vt100::Parser,
    gap: bool,
    windowed: bool,
    recovering: bool,
    retired_epochs: Vec<ContentCursor>,
    text: String,
    terminal_frame: Option<(ContentCursor, u16, u16, bool)>,
    document: Option<Arc<agena_domain::ContentDocument>>,
    document_cursor: Option<ContentCursor>,
    frame_has_more: bool,
}

impl Default for ContentView {
    fn default() -> Self {
        Self {
            inline_ui: None,
            cursor: None,
            frame: None,
            parser: vt100::Parser::new(16, 240, 2048),
            gap: false,
            windowed: false,
            recovering: false,
            retired_epochs: Vec::new(),
            text: String::new(),
            terminal_frame: None,
            document: None,
            document_cursor: None,
            frame_has_more: false,
        }
    }
}

impl ContentView {
    /// Return false on an unexplained gap so the reader resumes from the
    /// last accepted cursor. Duplicate frames never append output twice.
    pub fn apply(&mut self, page: ContentPage) -> bool {
        if self
            .retired_epochs
            .iter()
            .any(|cursor| cursor.epoch == page.next_cursor.epoch)
        {
            return true;
        }
        let previous_epoch = self.frame.as_ref().map(|frame| frame.resource.cursor.epoch);
        let reset = self.recovering
            || self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.resource.cursor.epoch != page.next_cursor.epoch);
        if page.resource.cursor.epoch != page.next_cursor.epoch
            || page.resource.committed_cursor.epoch != page.next_cursor.epoch
            || page.next_cursor.sequence > page.resource.cursor.sequence
            || page.resource.committed_cursor.sequence > page.resource.cursor.sequence
            || self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.resource.resource_id != page.resource.resource_id)
            || page
                .chunks
                .windows(2)
                .any(|chunks| chunks[0].cursor.sequence >= chunks[1].cursor.sequence)
        {
            return false;
        }
        let mut expected = if reset {
            None
        } else {
            self.cursor.map(|cursor| cursor.sequence)
        };
        let mut terminal_frame = if reset { None } else { self.terminal_frame };
        let mut document = if reset { None } else { self.document.clone() };
        let mut document_cursor = if reset { None } else { self.document_cursor };
        for chunk in &page.chunks {
            if chunk.cursor.epoch != page.next_cursor.epoch
                || chunk.cursor.sequence > page.next_cursor.sequence
                || !page.resource.kind.accepts(chunk.payload.kind())
                || chunk.payload.validate().is_err()
            {
                return false;
            }
            if expected.is_some_and(|sequence| chunk.cursor.sequence <= sequence) {
                continue;
            }
            let start = if page.resource.kind == agena_domain::ContentKind::Text {
                let ContentPayload::Text { text } = &chunk.payload else {
                    return false;
                };
                let Some(start) = chunk.cursor.sequence.checked_sub(text.len() as u64) else {
                    return false;
                };
                if let Some(sequence) = expected.filter(|sequence| *sequence > start)
                    && !text.is_char_boundary((sequence - start) as usize)
                {
                    return false;
                }
                start
            } else {
                chunk.cursor.sequence.saturating_sub(1)
            };
            if expected.is_some_and(|sequence| start > sequence) && !page.gap {
                return false;
            }
            expected = Some(chunk.cursor.sequence);
            match &chunk.payload {
                ContentPayload::DocumentEvent { input, checkpoint } => {
                    if let Some(checkpoint) = checkpoint {
                        document = Some(Arc::new((**checkpoint).clone()));
                    } else if let agena_domain::ContentInput::Structured { event } = &**input {
                        let Some(next) = document
                            .as_ref()
                            .filter(|_| {
                                document_cursor.is_some_and(|cursor| {
                                    cursor.epoch == chunk.cursor.epoch
                                        && cursor.sequence + 1 == chunk.cursor.sequence
                                })
                            })
                            .and_then(|document| document.updated(event).ok())
                        else {
                            self.cursor = None;
                            self.recovering = true;
                            return false;
                        };
                        document = Some(Arc::new(next));
                    } else if document.is_none() {
                        document = Some(Arc::new(agena_domain::ContentDocument::default()));
                    }
                    document_cursor = Some(chunk.cursor);
                }
                ContentPayload::StructuredSnapshot { document: snapshot } => {
                    if snapshot.validate().is_err() {
                        return false;
                    }
                    document = Some(Arc::new(snapshot.clone()));
                    document_cursor = Some(chunk.cursor);
                }
                ContentPayload::Structured { base_cursor, event } => {
                    let Some(next) = document
                        .as_ref()
                        .filter(|_| document_cursor == Some(*base_cursor))
                        .and_then(|document| document.updated(event).ok())
                    else {
                        self.cursor = None;
                        self.recovering = true;
                        return false;
                    };
                    document = Some(Arc::new(next));
                    document_cursor = Some(chunk.cursor);
                }
                ContentPayload::Terminal { screen } => {
                    terminal_frame = Some((
                        chunk.cursor,
                        screen.rows,
                        screen.cols,
                        screen.alternate_screen,
                    ))
                }
                ContentPayload::TerminalPatch {
                    base_cursor,
                    screen,
                    ..
                } => {
                    if terminal_frame
                        != Some((
                            *base_cursor,
                            screen.rows,
                            screen.cols,
                            screen.alternate_screen,
                        ))
                    {
                        self.cursor = None;
                        self.recovering = true;
                        return false;
                    }
                    terminal_frame = Some((
                        chunk.cursor,
                        screen.rows,
                        screen.cols,
                        screen.alternate_screen,
                    ));
                }
                _ => {}
            }
        }
        if reset {
            let mut retired = std::mem::take(&mut self.retired_epochs);
            if let Some(epoch) = previous_epoch.filter(|epoch| *epoch != page.next_cursor.epoch) {
                retired.push(ContentCursor { epoch, sequence: 0 });
                if retired.len() > 16 {
                    retired.remove(0);
                }
            }
            *self = Self::default();
            self.retired_epochs = retired;
        }
        let mut content_changed = reset;
        if let Some(refs) = &page.inline_ui {
            content_changed |= self.inline_ui.is_none();
            let known = self.inline_ui.get_or_insert_with(Default::default);
            for (reference, document) in refs {
                if known.len() >= agena_domain::INLINE_UI_MAX_REFERENCES
                    && !known.contains_key(reference)
                {
                    break;
                }
                if agena_domain::inline_reference_tool_id(reference).is_some()
                    && document.validate().is_ok()
                    && known.get(reference) != Some(document)
                {
                    known.insert(reference.clone(), document.clone());
                    content_changed = true;
                }
            }
        }
        if self.cursor.is_none()
            && page.chunks.first().is_some_and(|chunk| {
                if let ContentPayload::Text { text } = &chunk.payload
                    && page.resource.kind == agena_domain::ContentKind::Text
                {
                    chunk.cursor.sequence > text.len() as u64
                } else {
                    chunk.cursor.sequence > 1
                }
            })
            && page.resource.kind != agena_domain::ContentKind::Structured
        {
            self.windowed = true;
        }
        let mut applied_sequence = self.cursor.map(|cursor| cursor.sequence);
        for chunk in &page.chunks {
            if applied_sequence.is_some_and(|sequence| chunk.cursor.sequence <= sequence) {
                continue;
            }
            content_changed = true;
            match &chunk.payload {
                ContentPayload::Text { text } => {
                    let text = if page.resource.kind == agena_domain::ContentKind::Text {
                        let start = chunk.cursor.sequence - text.len() as u64;
                        let skip = applied_sequence.unwrap_or(start).saturating_sub(start) as usize;
                        &text[skip..]
                    } else {
                        text.as_str()
                    };
                    self.text.push_str(text);
                    if page.resource.kind != agena_domain::ContentKind::Text {
                        self.parser.process(text.replace('\n', "\r\n").as_bytes());
                    }
                }
                ContentPayload::Log { text, stream } => {
                    let stderr = *stream == agena_domain::CommandOutputStream::Stderr;
                    if stderr {
                        self.parser.process(b"\x1b[31m");
                    }
                    if page.resource.kind == agena_domain::ContentKind::Terminal {
                        self.parser.process(text.as_bytes());
                    } else {
                        self.parser.process(text.replace('\n', "\r\n").as_bytes());
                    }
                    if stderr {
                        self.parser.process(b"\x1b[0m");
                    }
                }
                ContentPayload::DocumentEvent { input, .. } => match &**input {
                    agena_domain::ContentInput::Text { text } => {
                        self.text.push_str(text);
                        self.parser.process(text.replace('\n', "\r\n").as_bytes());
                    }
                    agena_domain::ContentInput::Log { text, stream } => {
                        if *stream == agena_domain::CommandOutputStream::Stderr {
                            self.parser.process(b"\x1b[31m");
                        }
                        self.parser.process(text.replace('\n', "\r\n").as_bytes());
                        if *stream == agena_domain::CommandOutputStream::Stderr {
                            self.parser.process(b"\x1b[0m");
                        }
                    }
                    _ => {}
                },
                ContentPayload::Structured { .. } | ContentPayload::StructuredSnapshot { .. } => {}
                ContentPayload::Terminal { screen } => {
                    self.parser
                        .screen_mut()
                        .set_size(screen.rows.max(1), screen.cols.max(1));
                    self.parser.process(screen.formatted().as_bytes());
                }
                ContentPayload::TerminalPatch {
                    screen,
                    rows_changed,
                    ..
                } => {
                    self.parser
                        .process(screen.formatted_patch(rows_changed).as_bytes());
                }
            }
            applied_sequence = Some(chunk.cursor.sequence);
        }
        self.gap |=
            page.gap || page.resource.dropped_bytes > 0 || page.resource.dropped_packets > 0;
        self.terminal_frame = terminal_frame;
        self.document = document;
        self.document_cursor = document_cursor;
        if self.text.len() > 512 * 1024 {
            let mut start = self.text.len() - 512 * 1024;
            while !self.text.is_char_boundary(start) {
                start += 1;
            }
            self.text.drain(..start);
            self.windowed = true;
        }
        if self
            .cursor
            .is_none_or(|cursor| cursor.sequence <= page.next_cursor.sequence)
        {
            self.cursor = Some(page.next_cursor);
        }
        let previous = self.frame.as_ref();
        let mut resource = if let Some(previous) =
            previous.filter(|frame| frame.resource.cursor.sequence > page.resource.cursor.sequence)
        {
            previous.resource.clone()
        } else {
            page.resource.clone()
        };
        if let Some(previous) = previous {
            resource.committed_cursor.sequence = resource
                .committed_cursor
                .sequence
                .max(previous.resource.committed_cursor.sequence)
                .max(page.resource.committed_cursor.sequence);
            resource.dropped_bytes = resource
                .dropped_bytes
                .max(previous.resource.dropped_bytes)
                .max(page.resource.dropped_bytes);
            resource.dropped_packets = resource
                .dropped_packets
                .max(previous.resource.dropped_packets)
                .max(page.resource.dropped_packets);
            resource.committed_dropped_bytes = resource
                .committed_dropped_bytes
                .max(previous.resource.committed_dropped_bytes)
                .max(page.resource.committed_dropped_bytes);
            resource.committed_dropped_packets = resource
                .committed_dropped_packets
                .max(previous.resource.committed_dropped_packets)
                .max(page.resource.committed_dropped_packets);
        }
        if let Some(previous) = previous
            && previous.resource.state != ContentState::Active
            && resource.state == ContentState::Active
            && previous.resource.cursor == resource.cursor
        {
            resource.state = previous.resource.state;
        }
        if !content_changed
            && self.frame_has_more == page.has_more
            && previous.is_some_and(|frame| {
                frame.resource == resource
                    && frame.gap == self.gap
                    && frame.windowed == self.windowed
            })
        {
            // Replay/heartbeat pages already passed all cursor and payload
            // validation. Keep the exact frame identity: making a fresh Arc
            // would invalidate Markdown layout despite no observable change.
            return true;
        }
        self.frame_has_more = page.has_more;
        let terminal = resource.kind == agena_domain::ContentKind::Terminal;
        let (lines, wrapped, omitted) = if resource.kind == agena_domain::ContentKind::Text {
            (Vec::new(), Vec::new(), false)
        } else {
            observation_lines(self.parser.screen_mut(), !terminal)
        };
        self.windowed |= omitted;
        let source_text: Arc<str> = if !content_changed && let Some(previous) = previous {
            previous.source_text.clone()
        } else {
            Arc::from(self.text.as_str())
        };
        let display_text = self.inline_ui.as_ref().map_or_else(
            || source_text.clone(),
            |refs| {
                Arc::from(agena_domain::expand_inline_references(
                    &self.text,
                    refs,
                    resource.state == ContentState::Active || page.has_more,
                ))
            },
        );
        self.frame = Some(Arc::new(ContentFrame {
            source_text,
            inline_ui: self.inline_ui.clone(),
            resource,
            lines,
            wrapped,
            terminal_size: terminal.then(|| self.parser.screen().size()),
            gap: self.gap,
            windowed: self.windowed,
            text: display_text,
            document: self.document.clone(),
        }));
        true
    }
}

fn color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => Color::Rgb(red, green, blue),
    }
}

fn screen_lines(screen: &vt100::Screen) -> Vec<Line<'static>> {
    let (rows, cols) = screen.size();
    let mut lines = Vec::new();
    for row in 0..rows {
        let end = (0..cols)
            .rev()
            .find(|col| {
                screen.cell(row, *col).is_some_and(|cell| {
                    cell.has_contents() || cell.bgcolor() != vt100::Color::Default
                })
            })
            .map_or(0, |col| col + 1);
        let mut spans: Vec<Span<'static>> = Vec::new();
        for col in 0..end {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = Style::default()
                .fg(color(cell.fgcolor()))
                .bg(color(cell.bgcolor()));
            for (enabled, modifier) in [
                (cell.bold(), Modifier::BOLD),
                (cell.dim(), Modifier::DIM),
                (cell.italic(), Modifier::ITALIC),
                (cell.underline(), Modifier::UNDERLINED),
                (cell.inverse(), Modifier::REVERSED),
            ] {
                if enabled {
                    style = style.add_modifier(modifier);
                }
            }
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            if let Some(last) = spans.last_mut()
                && last.style == style
            {
                last.content.to_mut().push_str(text);
            } else {
                spans.push(Span::styled(text.to_owned(), style));
            }
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// Log history is a local, bounded observation window. Normal PTY screens
/// omit unused trailing rows in the transcript; alternate screens preserve
/// their full layout. Neither kind reflows terminal cells.
fn observation_lines(
    screen: &mut vt100::Screen,
    history: bool,
) -> (Vec<Line<'static>>, Vec<bool>, bool) {
    let rows = usize::from(screen.size().0);
    let mut lines = Vec::new();
    let mut wrapped = Vec::new();
    let mut omitted = false;
    if history {
        screen.set_scrollback(257);
        omitted = screen.scrollback() > 256;
        screen.set_scrollback(256);
        let mut offset = screen.scrollback();
        while offset > 0 {
            let take = rows.min(offset);
            lines.extend(screen_lines(screen).into_iter().take(take));
            wrapped.extend((0..take).map(|row| screen.row_wrapped(row as u16)));
            offset -= take;
            screen.set_scrollback(offset);
        }
    }
    lines.extend(screen_lines(screen));
    wrapped.extend((0..rows).map(|row| screen.row_wrapped(row as u16)));
    if history || !screen.alternate_screen() {
        while lines.last().is_some_and(|line| line.spans.is_empty()) {
            lines.pop();
            wrapped.pop();
        }
    }
    (lines, wrapped, omitted)
}

/// Renders a `ContentFrame` into `out` at the specified terminal `width`.
pub fn render_content(
    frame: Option<&ContentFrame>,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &agena_tui::i18n::I18n,
    connection_error: Option<&str>,
    format: agena_domain::ContentFormat,
) {
    let mut diff_rows = crate::renderer::DIFF_PREVIEW_ROWS;
    render_content_with_diff_limit(
        frame,
        out,
        width,
        i18n,
        connection_error,
        format,
        &mut diff_rows,
    );
}

pub(crate) fn render_content_with_diff_limit(
    frame: Option<&ContentFrame>,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &agena_tui::i18n::I18n,
    connection_error: Option<&str>,
    format: agena_domain::ContentFormat,
    diff_rows: &mut usize,
) {
    let Some(frame) = frame else {
        push_content_status(
            out,
            connection_error.unwrap_or(&i18n.text("content-loading")),
            Style::default().fg(if connection_error.is_some() {
                agena_tui_components::theme::danger_color()
            } else {
                agena_tui_components::theme::muted_color()
            }),
            width,
        );
        return;
    };
    let state = match frame.resource.state {
        ContentState::Active => "content-active",
        ContentState::Complete => "content-complete",
        ContentState::Interrupted => "content-interrupted",
    };
    let geometry = frame
        .terminal_size
        .map(|(rows, cols)| format!(" · {cols}×{rows}"))
        .unwrap_or_default();
    let width = width.max(1);
    let gutter = CONTENT_GUTTER.min(width - 1);
    let content_prefix = crate::truncate_display_width(CONTENT_PREFIX, usize::from(gutter));
    let gutter = usize::from(gutter);
    let body_width = width - gutter as u16;
    out.push(
        RenderedLine::dim(crate::truncate_display_width(
            &format!("{BODY_PREFIX}┌ {}{geometry}", i18n.text(state)),
            usize::from(width),
        ))
        .with_copy_projection("", 0),
    );
    if let Some(notice) = frame.truncation_notice() {
        let start = out.len();
        push_content_status(
            out,
            &i18n.text(notice),
            agena_tui_components::theme::muted_style(),
            width,
        );
        for row in &mut out[start..] {
            row.copy_text.clear();
        }
    }
    if let Some(document) = &frame.document {
        crate::renderer::render_content_document(document, out, width, i18n);
    }
    if frame.resource.kind == agena_domain::ContentKind::Text {
        let rows = match format {
            agena_domain::ContentFormat::Diff => {
                use crate::renderer::{DiffPatch, push_diff_patch, push_diff_preview_notice};
                let mut rows = Vec::new();
                let omitted = push_diff_patch(
                    &mut rows,
                    "",
                    &DiffPatch::parse(&frame.text),
                    body_width,
                    i18n,
                    *diff_rows,
                );
                *diff_rows = diff_rows.saturating_sub(rows.len());
                if omitted > 0 {
                    push_diff_preview_notice(&mut rows, "", omitted, body_width, i18n);
                }
                rows
            }
            agena_domain::ContentFormat::Markdown => {
                crate::renderer::render_markdown_document_with_i18n(&frame.text, body_width, i18n)
            }
            _ => crate::sanitize_terminal_text(&frame.text)
                .split('\n')
                .flat_map(|text| {
                    crate::wrap_rich_line(
                        &[Span::raw(text.to_owned())],
                        usize::from(body_width),
                        usize::from(body_width),
                    )
                    .into_iter()
                    .map(RenderedLine::rich)
                })
                .collect(),
        };
        let navigation_base = out.len();
        for mut row in rows {
            let mut spans = vec![Span::styled(
                content_prefix.clone(),
                Style::default().fg(agena_tui_components::theme::muted_color()),
            )];
            spans.extend(row.rich_line.take().map_or_else(
                || vec![Span::styled(row.text.clone(), row.style)],
                |line| line.spans,
            ));
            row.text.insert_str(0, &content_prefix);
            row.copy_column += gutter;
            if let Some(unit) = &mut row.navigation_unit {
                *unit += navigation_base;
            }
            for segment in &mut row.copy_segments {
                segment.display_column += gutter;
            }
            for placement in &mut row.math {
                placement.column = placement.column.saturating_add(gutter as u16);
            }
            row.rich_line = Some(Line::from(spans));
            out.push(row);
        }
    }
    let navigation_base = out.len();
    let mut group_start = 0;
    let mut group_text = String::new();
    let mut group_copy_text: Arc<str> = Arc::from("");
    for (index, line) in frame.lines.iter().enumerate() {
        if index == group_start {
            group_text.clear();
            for next in index..frame.lines.len() {
                for span in &frame.lines[next].spans {
                    group_text.push_str(&span.content);
                }
                if !frame.wrapped.get(next).copied().unwrap_or(false) {
                    break;
                }
            }
            group_copy_text = RenderedLine::shared_navigation_text(&group_text);
        }
        let available = usize::from(body_width);
        let rows = if frame.resource.kind == agena_domain::ContentKind::Terminal {
            vec![clip_terminal_row(line, available)]
        } else {
            crate::wrap_rich_line(&line.spans, available, available)
                .into_iter()
                .map(|line| {
                    let copy = line_plain_text(&line);
                    (line, copy)
                })
                .collect()
        };
        for (mut wrapped, copy) in rows {
            wrapped.spans.insert(
                0,
                Span::styled(
                    content_prefix.clone(),
                    Style::default().fg(agena_tui_components::theme::muted_color()),
                ),
            );
            out.push(
                RenderedLine::rich(wrapped)
                    .with_copy_projection(copy, gutter)
                    .with_shared_navigation_unit(
                        navigation_base + group_start,
                        group_copy_text.clone(),
                    ),
            );
        }
        if !frame.wrapped.get(index).copied().unwrap_or(false) {
            group_start = index + 1;
        }
    }
    if let Some(error) = connection_error.or(frame.resource.capture_error.as_deref()) {
        push_content_status(
            out,
            error,
            Style::default().fg(agena_tui_components::theme::danger_color()),
            width,
        );
    }
    out.push(
        RenderedLine::dim(crate::truncate_display_width("  └─", usize::from(width)))
            .with_copy_projection("", 0),
    );
}

pub(crate) fn content_status_text(text: &str) -> String {
    crate::sanitize_terminal_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn push_content_status(out: &mut Vec<RenderedLine>, text: &str, style: Style, width: u16) {
    let text = content_status_text(text);
    let gutter = CONTENT_GUTTER.min(width.saturating_sub(1));
    let prefix = crate::truncate_display_width(CONTENT_PREFIX, usize::from(gutter));
    let available = usize::from(width.saturating_sub(gutter).max(1));
    for row in crate::wrap_rich_line(&[Span::styled(text, style)], available, available) {
        let copy = row
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        let mut spans = vec![Span::styled(prefix.clone(), style)];
        spans.extend(row.spans);
        out.push(
            RenderedLine::rich(Line::from(spans)).with_copy_projection(copy, usize::from(gutter)),
        );
    }
}

fn clip_terminal_row(line: &Line<'static>, width: usize) -> (Line<'static>, String) {
    use agena_tui_components::text::display_width;

    // A PTY row keeps its cell geometry. Only the screen projection gets
    // padding and a marker when the right edge is outside the viewport.
    let clipped = display_width(&line_plain_text(line)) > width;
    let cell_width = width - usize::from(clipped);
    let mut visible = truncate_line_display_width(line.clone(), cell_width, None).0;
    let copy = line_plain_text(&visible);
    if clipped {
        let padding = cell_width - display_width(&copy);
        visible.spans.push(Span::styled(
            format!("{}›", " ".repeat(padding)),
            agena_tui_components::theme::muted_style(),
        ));
    }
    (visible, copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::{
        ContentChunk, ContentKind, TerminalAttributes, TerminalCellRun, TerminalSnapshot,
    };

    #[test]
    fn clipping_terminal_cells_preserves_line_and_grapheme_styles() {
        let leading_style = Style::default().fg(Color::Green);
        let line = Line::from(vec![Span::styled("👩", leading_style), Span::raw("‍💻xy")])
            .style(Style::default().bg(Color::Blue))
            .right_aligned();
        let (visible, copy) = clip_terminal_row(&line, 3);
        assert_eq!(visible.spans[0], Span::styled("👩‍💻", leading_style));
        assert_eq!(visible.spans[1].content, "›");
        assert_eq!(copy, "👩‍💻");
        assert_eq!(visible.style, line.style);
        assert_eq!(visible.alignment, line.alignment);
    }

    fn page(kind: ContentKind, sequence: u64, payload: ContentPayload) -> ContentPage {
        let cursor = ContentCursor {
            epoch: agena_domain::ContentEpoch::new().into(),
            sequence,
        };
        ContentPage {
            inline_ui: None,
            resource: ContentResource {
                resource_id: agena_domain::ContentId::new(),
                owner_session_id: 1,
                part_id: 1,
                kind,
                state: ContentState::Active,
                cursor,
                committed_cursor: cursor,
                total_bytes: None,
                dropped_bytes: 0,
                dropped_packets: 0,
                committed_dropped_bytes: 0,
                committed_dropped_packets: 0,
                retained_ranges: Vec::new(),
                capture_error: None,
            },
            chunks: vec![ContentChunk {
                cursor,
                captured_at_ms: 0,
                payload,
            }],
            next_cursor: cursor,
            has_more: false,
            gap: false,
        }
    }

    fn screen() -> TerminalSnapshot {
        TerminalSnapshot {
            rows: 24,
            cols: 80,
            cursor_row: 10,
            cursor_col: 0,
            cursor_visible: true,
            alternate_screen: false,
            bracketed_paste: false,
            application_cursor: false,
            cells: (0..10)
                .map(|row| TerminalCellRun {
                    row,
                    col: 0,
                    text: (row + 1).to_string(),
                    attributes: TerminalAttributes::default(),
                })
                .collect(),
        }
    }

    fn text(view: &ContentView) -> Vec<String> {
        view.frame
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn duplicate_text_and_terminal_pages_keep_frame_identity_and_metadata_changes_publish() {
        for (kind, sequence, payload) in [
            (
                ContentKind::Text,
                5,
                ContentPayload::Text {
                    text: "hello".into(),
                },
            ),
            (
                ContentKind::Terminal,
                1,
                ContentPayload::Terminal { screen: screen() },
            ),
        ] {
            let mut view = ContentView::default();
            let original = page(kind, sequence, payload);
            assert!(view.apply(original.clone()));
            let first = view.frame.clone().unwrap();
            assert!(Arc::ptr_eq(&first.source_text, &first.text));
            for _ in 0..10 {
                assert!(view.apply(original.clone()));
                assert!(Arc::ptr_eq(&first, view.frame.as_ref().unwrap()));
            }
            let mut completed = original.clone();
            completed.chunks.clear();
            completed.resource.state = ContentState::Complete;
            assert!(view.apply(completed.clone()));
            let final_frame = view.frame.clone().unwrap();
            assert!(!Arc::ptr_eq(&first, &final_frame));
            assert_eq!(final_frame.resource.state, ContentState::Complete);
            assert_eq!(final_frame.lines, first.lines);
            assert!(Arc::ptr_eq(&first.source_text, &final_frame.source_text));
            assert!(view.apply(completed));
            assert!(Arc::ptr_eq(&final_frame, view.frame.as_ref().unwrap()));
        }
    }

    #[test]
    fn document_frames_share_unchanged_documents_across_metadata_updates() {
        let mut view = ContentView::default();
        let first = page(
            ContentKind::Structured,
            1,
            ContentPayload::StructuredSnapshot {
                document: agena_domain::ContentDocument::default(),
            },
        );
        assert!(view.apply(first.clone()));
        let frame = view.frame.clone().unwrap();
        let document = frame.document.as_ref().unwrap().clone();
        assert!(view.apply(first.clone()));
        assert!(Arc::ptr_eq(&frame, view.frame.as_ref().unwrap()));
        let mut finished = first;
        finished.chunks.clear();
        finished.resource.state = ContentState::Complete;
        assert!(view.apply(finished));
        let final_frame = view.frame.as_ref().unwrap();
        assert!(!Arc::ptr_eq(&frame, final_frame));
        assert!(Arc::ptr_eq(
            &document,
            final_frame.document.as_ref().unwrap()
        ));
    }

    #[test]
    fn duplicate_payloads_still_validate_and_pagination_changes_are_observable() {
        let mut view = ContentView::default();
        let first = page(
            ContentKind::Terminal,
            1,
            ContentPayload::Terminal { screen: screen() },
        );
        assert!(view.apply(first.clone()));
        let snapshot = view.frame.clone().unwrap();
        let mut invalid = first.clone();
        invalid.chunks[0].cursor.epoch = agena_domain::ContentEpoch::new().into();
        assert!(!view.apply(invalid));
        assert!(Arc::ptr_eq(&snapshot, view.frame.as_ref().unwrap()));
        let mut next = first;
        next.has_more = true;
        assert!(view.apply(next));
        assert!(!Arc::ptr_eq(&snapshot, view.frame.as_ref().unwrap()));
    }

    #[test]
    fn terminal_reconnect_does_not_duplicate_output_or_unused_rows() {
        let mut view = ContentView::default();
        let first = page(
            ContentKind::Terminal,
            1,
            ContentPayload::Terminal { screen: screen() },
        );
        assert!(view.apply(first.clone()));
        assert_eq!(
            text(&view),
            (1..=10).map(|i| i.to_string()).collect::<Vec<_>>()
        );
        assert!(view.apply(first.clone()));
        let mut next = first.clone();
        next.next_cursor.sequence = 2;
        next.resource.cursor.sequence = 2;
        next.resource.committed_cursor.sequence = 2;
        next.chunks[0].cursor.sequence = 2;
        assert!(view.apply(next));
        // An old in-flight page must not roll the observation backwards.
        assert!(view.apply(first));
        assert_eq!(view.cursor.unwrap().sequence, 2);
        assert_eq!(text(&view).join("\n"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10");
    }

    #[test]
    fn terminal_patch_clears_rows_and_recovers_from_missing_base() {
        let mut view = ContentView::default();
        let first = page(
            ContentKind::Terminal,
            1,
            ContentPayload::Terminal { screen: screen() },
        );
        assert!(view.apply(first.clone()));
        let mut next = first.clone();
        next.next_cursor.sequence = 2;
        next.resource.cursor.sequence = 2;
        next.resource.committed_cursor.sequence = 2;
        next.chunks[0].cursor.sequence = 2;
        let mut patch = screen();
        patch.cells.clear();
        next.chunks[0].payload = ContentPayload::TerminalPatch {
            base_cursor: first.next_cursor,
            screen: patch,
            rows_changed: vec![9],
        };
        assert!(view.apply(next.clone()));
        assert_eq!(text(&view).len(), 9);
        let mut fresh = ContentView::default();
        assert!(!fresh.apply(next));
        assert!(fresh.cursor.is_none());
        assert!(fresh.apply(first));
        assert_eq!(text(&fresh).len(), 10);
    }

    #[test]
    fn alternate_screen_preserves_geometry_and_interior_blank_rows() {
        let mut view = ContentView::default();
        let mut snapshot = screen();
        snapshot.alternate_screen = true;
        snapshot.cells.retain(|run| run.row != 4);
        assert!(view.apply(page(
            ContentKind::Terminal,
            1,
            ContentPayload::Terminal { screen: snapshot }
        )));
        assert_eq!(text(&view).len(), 24);
        assert!(text(&view)[4].is_empty());
    }

    #[test]
    fn text_does_not_render_an_extra_emulator_row() {
        let mut view = ContentView::default();
        assert!(view.apply(page(
            ContentKind::Text,
            5,
            ContentPayload::Text {
                text: "hello".into()
            }
        )));
        let frame = view.frame.as_ref().unwrap();
        assert_eq!(frame.text.as_ref(), "hello");
        assert!(frame.lines.is_empty());
    }

    #[test]
    fn compact_content_gutter_keeps_table_copy_segments_on_their_display_cells() {
        use unicode_width::UnicodeWidthStr;

        let mut view = ContentView::default();
        let source = "| 项 | 值 |\n| --- | --- |\n| 说明 | 内容完整 |";
        assert!(view.apply(page(
            ContentKind::Text,
            source.len() as u64,
            ContentPayload::Text {
                text: source.into(),
            }
        )));
        for width in [24, 48, 80] {
            let mut lines = Vec::new();
            render_content(
                view.frame.as_deref(),
                &mut lines,
                width,
                &agena_tui::i18n::I18n::english(),
                None,
                agena_domain::ContentFormat::Markdown,
            );
            let mut segments = 0;
            for line in &lines {
                assert!(UnicodeWidthStr::width(line.text.as_str()) <= usize::from(width));
                for segment in &line.copy_segments {
                    let byte = line.text.find(&segment.text).unwrap();
                    assert_eq!(
                        UnicodeWidthStr::width(&line.text[..byte]),
                        segment.display_column
                    );
                    segments += 1;
                }
            }
            assert!(segments >= 4);
            assert!(lines[0].text.starts_with("  ┌"));
        }
    }

    #[test]
    fn log_scrollback_preserves_each_line_once_without_empty_screen_padding() {
        let mut view = ContentView::default();
        let output = (1..=60).map(|i| format!("{i}\n")).collect::<String>();
        assert!(view.apply(page(
            ContentKind::Log,
            1,
            ContentPayload::Log {
                stream: agena_domain::CommandOutputStream::Stdout,
                text: output,
            }
        )));
        assert_eq!(
            text(&view),
            (1..=60).map(|i| i.to_string()).collect::<Vec<_>>()
        );
    }
}
