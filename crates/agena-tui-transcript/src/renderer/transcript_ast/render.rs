use super::*;
use agena_tui::i18n::I18n;
use agena_tui_components::text::{
    display_width, line_plain_text, spans_plain_text, truncate_line_display_width,
};

use crate::ui_text;

#[derive(Clone, Copy)]
struct MarkdownRenderContext<'a> {
    width: u16,
    i18n: &'a I18n,
}

/// Headings own the margin; their body aligns with the heading text. Only
/// actual sections add an inset, capped by the space left for terminal text.
#[derive(Default)]
pub(crate) struct MarkdownBlockLayout {
    body_indent: usize,
}

impl MarkdownBlockLayout {
    pub(crate) fn prefix<'a>(
        &mut self,
        prefix: &'a str,
        node: &MarkdownNode,
        width: u16,
    ) -> Cow<'a, str> {
        let available = usize::from(width).saturating_sub(UnicodeWidthStr::width(prefix));
        let max_indent: usize = match available {
            60.. => 6,
            32.. => 4,
            28.. => 2,
            _ => 0,
        };
        let indent = if let MarkdownNode::Heading { level, .. } = node {
            let heading_indent = usize::from(*level)
                .saturating_sub(2)
                .saturating_mul(2)
                .min(max_indent.saturating_sub(2));
            self.body_indent = heading_indent.saturating_add(2).min(max_indent);
            heading_indent
        } else {
            self.body_indent.min(max_indent)
        };
        if indent == 0 {
            Cow::Borrowed(prefix)
        } else {
            Cow::Owned(format!("{prefix}{}", " ".repeat(indent)))
        }
    }
}

/// Renders a parsed `MarkdownBlock` AST node into `RenderedLine` rows.
pub fn render_parsed_markdown_block(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    block: &MarkdownBlock,
    width: u16,
    i18n: &I18n,
) {
    render_markdown_node(out, prefix, &block.parsed, width, i18n);
}

/// Spend a row only where adjacent text would otherwise lose its boundary.
/// Headings attach to their body, lists attach to their introduction, and
/// framed content already provides a visible boundary of its own.
pub(crate) fn push_markdown_block_spacing(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    previous: Option<&MarkdownNode>,
    current: &MarkdownNode,
) {
    let Some(previous) = previous else {
        return;
    };
    let previous_is_prose = matches!(
        previous,
        MarkdownNode::Paragraph(_) | MarkdownNode::Subtext(_)
    );
    let previous_is_unframed = previous_is_prose
        || matches!(
            previous,
            MarkdownNode::List { .. }
                | MarkdownNode::Quote(_)
                | MarkdownNode::DescriptionList(_)
                | MarkdownNode::FootnoteDefinition { .. }
        );
    let needs_gap = match current {
        MarkdownNode::Heading { .. } => previous_is_unframed,
        MarkdownNode::Paragraph(_) | MarkdownNode::Subtext(_) => previous_is_unframed,
        _ => false,
    };
    if needs_gap {
        push_markdown_gap(out, prefix);
    }
}

fn push_markdown_gap(out: &mut Vec<RenderedLine>, prefix: &str) {
    if out
        .last()
        .is_some_and(|line| line.text.trim_end() != prefix.trim_end())
    {
        out.push(
            RenderedLine::rich(Line::from(prefix.to_owned()))
                .with_copy_projection(String::new(), UnicodeWidthStr::width(prefix)),
        );
    }
}

fn render_markdown_children(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    blocks: &[MarkdownNode],
    width: u16,
    i18n: &I18n,
) {
    let mut previous = None;
    let mut layout = MarkdownBlockLayout::default();
    for block in blocks {
        push_markdown_block_spacing(out, prefix, previous, block);
        let block_prefix = layout.prefix(prefix, block, width);
        render_markdown_node(out, &block_prefix, block, width, i18n);
        previous = Some(block);
    }
}

/// Prefix spans contain presentation gutters only. Tint container rails
/// without dimming the body or changing its copy projection.
fn style_container_rails(lines: &mut [RenderedLine], color: ratatui::style::Color) {
    for line in lines {
        if let Some(rich) = line.rich_line.as_mut()
            && let Some(prefix) = rich.spans.first_mut()
        {
            prefix.style = prefix.style.fg(color);
        }
    }
}

fn render_markdown_node(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    node: &MarkdownNode,
    width: u16,
    i18n: &I18n,
) {
    match node {
        MarkdownNode::Paragraph(inlines) => render_paragraph(out, prefix, inlines, width, i18n),
        MarkdownNode::Heading { level, content } => {
            render_heading(out, prefix, usize::from(*level), content, width, i18n);
        }
        MarkdownNode::Quote(blocks) => {
            let quote_prefix = format!("{prefix}┃ ");
            let start = out.len();
            render_markdown_children(out, &quote_prefix, blocks, width, i18n);
            style_container_rails(
                &mut out[start..],
                agena_tui_components::theme::muted_color(),
            );
        }
        MarkdownNode::Alert {
            kind,
            title,
            blocks,
        } => render_alert(out, prefix, *kind, title.as_deref(), blocks, width, i18n),
        MarkdownNode::Code {
            language,
            literal,
            fenced,
        } => {
            let language = if language.is_empty() {
                if *fenced { "text" } else { "indented" }
            } else {
                language.as_str()
            };
            let source = format!("```{language}\n{}\n```", literal.trim_end_matches('\n'));
            push_markdown_code_block(out, prefix, &source, width, i18n);
        }
        MarkdownNode::Diagram { language, literal } => {
            let start = out.len();
            render_diagram(out, prefix, language, literal, width, i18n);
            mark_rendered_semantic_unit(
                out,
                start,
                format!("```{language}\n{}\n```", literal.trim_end_matches('\n')),
            );
        }
        MarkdownNode::List { .. } => {
            render_list(out, prefix, node, 0, MarkdownRenderContext { width, i18n })
        }
        MarkdownNode::DescriptionList(items) => {
            for item in items {
                let term = inline_plain_text(&item.term);
                push_single_line(
                    out,
                    prefix,
                    &format!("◆ {term}"),
                    Style::default()
                        .fg(agena_tui_components::theme::accent_color())
                        .add_modifier(Modifier::BOLD),
                    width,
                );
                let detail_prefix = format!("{prefix}  │ ");
                render_markdown_children(out, &detail_prefix, &item.details, width, i18n);
            }
        }
        MarkdownNode::Table { alignments, rows } => {
            render_ast_table(out, prefix, alignments, rows, width, i18n)
        }
        MarkdownNode::ThematicBreak => push_markdown_rule(out, prefix, width),
        MarkdownNode::Math { literal, display } => {
            let source = if *display {
                format!("$$\n{literal}\n$$")
            } else {
                format!("${literal}$")
            };
            push_math_block(out, prefix, &source, width);
        }
        MarkdownNode::Image {
            url,
            title,
            alt,
            dimensions,
            link_url,
        } => {
            let start = out.len();
            render_image_block(
                out,
                prefix,
                alt,
                url,
                title,
                *dimensions,
                link_url.as_deref(),
                MarkdownRenderContext { width, i18n },
            );
            let target = if title.is_empty() {
                url.clone()
            } else {
                format!("{url} \"{title}\"")
            };
            let image = format!("![{alt}]({target})");
            mark_rendered_semantic_unit(
                out,
                start,
                link_url
                    .as_deref()
                    .map_or(image.clone(), |link| format!("[{image}]({link})")),
            );
        }
        MarkdownNode::FootnoteDefinition { name, blocks } => {
            push_single_line(
                out,
                prefix,
                &format!("[^{name}]"),
                Style::default()
                    .fg(agena_tui_components::theme::accent_color())
                    .add_modifier(Modifier::BOLD),
                width,
            );
            let footnote_prefix = format!("{prefix}  ");
            render_markdown_children(out, &footnote_prefix, blocks, width, i18n);
        }
        MarkdownNode::FrontMatter(front_matter) => {
            let source = format!("```yaml\n{}\n```", front_matter_body(front_matter));
            push_markdown_code_block(out, prefix, &source, width, i18n);
        }
        MarkdownNode::Html(html) => {
            let source = format!("```html\n{}\n```", html.trim_end_matches('\n'));
            push_markdown_code_block(out, prefix, &source, width, i18n);
        }
        MarkdownNode::Subtext(inlines) => {
            for mut line in
                rich_inline_lines(inlines, Style::default().add_modifier(Modifier::DIM), i18n)
            {
                line.spans.insert(0, Span::raw("⌞ "));
                push_wrapped_rich_line(out, prefix, prefix, line, width);
            }
        }
        MarkdownNode::Directive { info, blocks } => {
            push_single_line(
                out,
                prefix,
                &format!("╭─ {info}"),
                Style::default()
                    .fg(agena_tui_components::theme::accent_color())
                    .add_modifier(Modifier::BOLD),
                width,
            );
            let body_prefix = format!("{prefix}│ ");
            render_markdown_children(out, &body_prefix, blocks, width, i18n);
            push_single_line(
                out,
                prefix,
                "╰─",
                Style::default().fg(agena_tui_components::theme::muted_color()),
                width,
            );
        }
    }
}

fn render_paragraph(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    inlines: &[MarkdownInline],
    width: u16,
    i18n: &I18n,
) {
    render_inline_flow(out, prefix, prefix, inlines, Style::default(), width, i18n);
}

/// Parse one compact Markdown inline field into a rich terminal line.
///
/// Activity titles and summaries are deliberately one-line producer fields,
/// so block Markdown is rejected here instead of being flattened into a
/// surprising headline. Callers can fall back to a plain span when this
/// returns `None`.
pub fn markdown_inline_line(source: &str, base_style: Style, i18n: &I18n) -> Option<Line<'static>> {
    let blocks = parse_markdown_document_shared(source);
    let [block] = blocks.as_slice() else {
        return None;
    };
    let MarkdownNode::Paragraph(inlines) = &block.parsed else {
        return None;
    };
    let mut lines = rich_inline_lines(inlines, base_style, i18n);
    (lines.len() == 1).then(|| lines.remove(0))
}

/// Render one inline flow with distinct first-line and continuation prefixes.
///
/// Lists and headings use this to place their marker on the row that actually
/// contains the surrounding text. Multi-row formula/image canvases use the
/// continuation prefix above and below that anchor, so structural markers are
/// never duplicated just because a graphic is taller than one terminal row.
fn render_inline_flow(
    out: &mut Vec<RenderedLine>,
    initial_prefix: &str,
    continuation_prefix: &str,
    inlines: &[MarkdownInline],
    style: Style,
    width: u16,
    i18n: &I18n,
) {
    if render_standalone_image_lines(
        out,
        initial_prefix,
        continuation_prefix,
        inlines,
        style,
        width,
        i18n,
    ) {
        return;
    }
    let rich_start = out.len();
    let sources = if layout_config().native_graphics && inlines_contain_rich_graphics(inlines) {
        let mut atoms = Vec::new();
        append_rich_inline_atoms(&mut atoms, inlines, style);
        atoms
            .into_iter()
            .filter_map(|atom| match atom {
                RichInlineAtom::Image { url, .. }
                    if url.starts_with("http://") || url.starts_with("https://") =>
                {
                    Some(url)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    if inlines_contain_rich_graphics(inlines)
        && push_rich_inline_graphics(
            out,
            initial_prefix,
            continuation_prefix,
            inlines,
            style,
            width,
            i18n,
        )
    {
        mark_rendered_semantic_unit(out, rich_start, inline_plain_text(inlines));
        if let Some(line) = out.get_mut(rich_start) {
            line.remote_image_sources = sources;
        }
        return;
    }
    let mut first = true;
    for line in rich_inline_lines(inlines, style, i18n) {
        let line_prefix = if first {
            initial_prefix
        } else {
            continuation_prefix
        };
        push_wrapped_rich_line(out, line_prefix, continuation_prefix, line, width);
        first = false;
    }
    if let Some(line) = out.get_mut(rich_start) {
        line.remote_image_sources = sources;
    }
}

fn render_standalone_image_lines(
    out: &mut Vec<RenderedLine>,
    initial_prefix: &str,
    continuation_prefix: &str,
    inlines: &[MarkdownInline],
    style: Style,
    width: u16,
    i18n: &I18n,
) -> bool {
    let is_break = |inline: &MarkdownInline| {
        matches!(
            inline,
            MarkdownInline::SoftBreak | MarkdownInline::HardBreak
        )
    };
    let mut cursor = 0;
    let mut pending = 0;
    let start = out.len();
    for line in inlines.split(is_break) {
        let end = cursor + line.len();
        if let Some(image) = standalone_inline_image(line) {
            let text_end = cursor.saturating_sub(1).max(pending);
            if pending < text_end {
                let first_prefix = if out.len() == start {
                    initial_prefix
                } else {
                    continuation_prefix
                };
                render_inline_flow(
                    out,
                    first_prefix,
                    continuation_prefix,
                    &inlines[pending..text_end],
                    style,
                    width,
                    i18n,
                );
            }
            let first_prefix = if out.len() == start {
                initial_prefix
            } else {
                continuation_prefix
            };
            render_first_list_block(out, first_prefix, continuation_prefix, &image, width, i18n);
            pending = (end + 1).min(inlines.len());
        }
        cursor = end + 1;
    }
    if pending == 0 {
        return false;
    }
    if pending < inlines.len() {
        render_inline_flow(
            out,
            continuation_prefix,
            continuation_prefix,
            &inlines[pending..],
            style,
            width,
            i18n,
        );
    }
    true
}

fn mark_rendered_semantic_unit(
    out: &mut [RenderedLine],
    start: usize,
    copy_text: impl Into<String>,
) {
    let copy_text: std::sync::Arc<str> = copy_text.into().into();
    for line in out.get_mut(start..).unwrap_or_default() {
        line.navigation_unit = Some(start);
        line.navigation_copy_text.clone_from(&copy_text);
        line.pointer_selection = TranscriptPointerSelection::SemanticUnit;
    }
}

fn render_heading(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    level: usize,
    inlines: &[MarkdownInline],
    width: u16,
    i18n: &I18n,
) {
    let marker = match level {
        1 => "▌",
        2 => "▎",
        3 => "▸",
        4 => "▹",
        5 => "◇",
        _ => "·",
    };
    let accent = agena_tui_components::theme::accent_color();
    let mut style = Style::default().add_modifier(Modifier::BOLD);
    if level == 1 {
        style = style.fg(accent);
    }
    let first_prefix = format!("{prefix}{marker} ");
    let continuation = format!("{prefix}{}", " ".repeat(UnicodeWidthStr::width(marker) + 1));
    let start = out.len();
    render_inline_flow(
        out,
        &first_prefix,
        &continuation,
        inlines,
        style,
        width,
        i18n,
    );
    style_container_rails(&mut out[start..], accent);
    // A short rule uses spare horizontal space on the title row, never a
    // second row or clipboard text. Wrapped/graphical headings stay intact.
    if level <= 2 && out.len() == start + 1 {
        let line = &mut out[start];
        let remaining =
            usize::from(width).saturating_sub(UnicodeWidthStr::width(line.text.as_str()));
        if remaining >= 6
            && line.math.is_empty()
            && let Some(rich) = line.rich_line.as_mut()
        {
            let rule = format!(
                "  {}",
                if level == 1 { "━" } else { "─" }.repeat((remaining - 2).min(12))
            );
            line.text.push_str(&rule);
            rich.spans.push(Span::styled(
                rule,
                Style::default().fg(agena_tui_components::theme::muted_color()),
            ));
        }
    }
}

/// Caption label for one inline image: the alt text when the author supplied
/// one, otherwise the localized placeholder.
fn image_placeholder_label(i18n: &I18n, alt: &str) -> String {
    if alt.is_empty() {
        ui_text::t(i18n, "transcript-image-placeholder")
    } else {
        alt.to_owned()
    }
}

#[derive(Debug)]
enum RichInlineAtom {
    Text(Span<'static>),
    Math(String),
    Image {
        url: String,
        alt: String,
        dimensions: MarkdownImageDimensions,
    },
}

fn push_rich_inline_graphics(
    out: &mut Vec<RenderedLine>,
    initial_prefix: &str,
    continuation_prefix: &str,
    inlines: &[MarkdownInline],
    base_style: Style,
    width: u16,
    i18n: &I18n,
) -> bool {
    let mut atoms = Vec::new();
    if !append_rich_inline_atoms(&mut atoms, inlines, base_style) {
        return false;
    }
    let prefix_width = u16::try_from(UnicodeWidthStr::width(initial_prefix)).unwrap_or(u16::MAX);
    let continuation_width =
        u16::try_from(UnicodeWidthStr::width(continuation_prefix)).unwrap_or(u16::MAX);
    // A native image occupies the same columns on every row. If a future
    // caller supplies unequal prefix widths, use the normal text fallback
    // rather than letting a continuation marker overlap the image.
    if continuation_width != prefix_width {
        return false;
    }
    let available = width.saturating_sub(prefix_width).max(1);
    if layout_config().native_graphics {
        let mut rendered = Vec::with_capacity(atoms.len());
        let mut total_width = 0_u16;
        let mut height = 1_u16;
        for atom in atoms {
            match atom {
                RichInlineAtom::Text(span) => {
                    let span_width = u16::try_from(UnicodeWidthStr::width(span.content.as_ref()))
                        .unwrap_or(u16::MAX);
                    total_width = total_width.saturating_add(span_width);
                    rendered.push((Some(span), None, span_width));
                }
                RichInlineAtom::Math(literal) => {
                    let Ok(artifact) = agena_tui_media::render_formula(&literal, false) else {
                        return false;
                    };
                    total_width = total_width.saturating_add(artifact.size.width);
                    height = height.max(artifact.size.height);
                    let size = artifact.size;
                    rendered.push((None, Some((artifact, size)), size.width));
                }
                RichInlineAtom::Image {
                    url,
                    alt,
                    dimensions,
                } => {
                    if let Ok(artifact) = render_markdown_image(&url) {
                        let size = fit_image_size(
                            artifact.image.width(),
                            artifact.image.height(),
                            dimensions,
                            available.min(12),
                            4,
                        );
                        total_width = total_width.saturating_add(size.width);
                        height = height.max(size.height);
                        rendered.push((None, Some((artifact, size)), size.width));
                    } else {
                        let label =
                            image_placeholder_label(i18n, bounded_image_preview(&alt).as_ref());
                        let source = markdown_image_source_label(&url, i18n);
                        let text = format!("🖼 {label} ({source})");
                        let span_width = u16::try_from(UnicodeWidthStr::width(text.as_str()))
                            .unwrap_or(u16::MAX);
                        total_width = total_width.saturating_add(span_width);
                        rendered.push((
                            Some(Span::styled(
                                text,
                                Style::default().fg(agena_tui_components::theme::info_color()),
                            )),
                            None,
                            span_width,
                        ));
                    }
                }
            }
        }
        if total_width > available {
            return false;
        }
        let vertical = InlineVerticalLayout::new(height);
        let start = out.len();
        for row in 0..vertical.height() {
            let row_prefix = if usize::from(row) == vertical.text_row() {
                initial_prefix
            } else {
                continuation_prefix
            };
            out.push(RenderedLine::plain(
                row_prefix.to_string(),
                Style::default(),
            ));
        }
        let mut spans = vec![Span::raw(initial_prefix.to_string())];
        let mut column = prefix_width;
        for (span, graphic, atom_width) in rendered {
            if let Some(span) = span {
                spans.push(span);
            } else if let Some((artifact, size)) = graphic {
                let placement_row = vertical.graphic_top_row(size.height);
                out[start + placement_row].math.push(MathLinePlacement {
                    column,
                    size,
                    artifact,
                });
                spans.push(Span::raw(" ".repeat(usize::from(atom_width))));
            }
            column = column.saturating_add(atom_width);
        }
        out[start + vertical.text_row()]
            .replace_content_preserving_math(RenderedLine::rich(Line::from(spans)));
        return true;
    }

    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    for atom in atoms {
        let block = match atom {
            RichInlineAtom::Text(span) => vec![vec![span]],
            RichInlineAtom::Math(literal) => unicode_formula(&literal, false)
                .into_iter()
                .map(|line| {
                    vec![Span::styled(
                        line,
                        Style::default().fg(agena_tui_components::theme::accent_color()),
                    )]
                })
                .collect(),
            RichInlineAtom::Image { url, alt, .. } => vec![vec![Span::styled(
                format!("🖼 {} ({url})", image_placeholder_label(i18n, alt.as_str())),
                Style::default().fg(agena_tui_components::theme::info_color()),
            )]],
        };
        append_bottom_aligned_rich(&mut rows, block);
    }
    if rows
        .iter()
        .any(|row| rich_spans_width(row) > usize::from(available))
    {
        return false;
    }
    // The Unicode renderer bottom-aligns surrounding text and formula blocks,
    // so the last row is its text anchor. Keep a list/heading marker there and
    // use only the continuation indentation on the taller formula rows.
    let text_row = rows.len().saturating_sub(1);
    for (index, mut row) in rows.into_iter().enumerate() {
        let row_prefix = if index == text_row {
            initial_prefix
        } else {
            continuation_prefix
        };
        row.insert(0, Span::raw(row_prefix.to_string()));
        out.push(RenderedLine::rich(Line::from(row)));
    }
    true
}

fn append_bottom_aligned_rich(
    rows: &mut Vec<Vec<Span<'static>>>,
    mut block: Vec<Vec<Span<'static>>>,
) {
    let row_width = rows.first().map_or(0, |row| rich_spans_width(row));
    let block_width = block
        .iter()
        .map(|row| rich_spans_width(row))
        .max()
        .unwrap_or(0);
    for row in &mut block {
        let padding = block_width.saturating_sub(rich_spans_width(row));
        if padding > 0 {
            row.push(Span::raw(" ".repeat(padding)));
        }
    }
    if rows.len() < block.len() {
        let mut padding = vec![vec![Span::raw(" ".repeat(row_width))]; block.len() - rows.len()];
        padding.append(rows);
        *rows = padding;
    } else if block.len() < rows.len() {
        let mut padding = vec![vec![Span::raw(" ".repeat(block_width))]; rows.len() - block.len()];
        padding.append(&mut block);
        block = padding;
    }
    for (row, addition) in rows.iter_mut().zip(block) {
        row.extend(addition);
    }
}

fn rich_spans_width(spans: &[Span<'_>]) -> usize {
    display_width(&spans_plain_text(spans))
}

fn append_rich_inline_atoms(
    atoms: &mut Vec<RichInlineAtom>,
    inlines: &[MarkdownInline],
    style: Style,
) -> bool {
    for inline in inlines {
        match inline {
            MarkdownInline::Text(text) | MarkdownInline::Emoji(text) => {
                atoms.push(RichInlineAtom::Text(Span::styled(text.clone(), style)));
            }
            MarkdownInline::Code(code) => atoms.push(RichInlineAtom::Text(Span::styled(
                code.clone(),
                inline_code_style(style, agena_tui_components::theme::active_palette()),
            ))),
            MarkdownInline::Emphasis(children) => {
                if !append_rich_inline_atoms(atoms, children, style.add_modifier(Modifier::ITALIC))
                {
                    return false;
                }
            }
            MarkdownInline::Strong(children) => {
                if !append_rich_inline_atoms(atoms, children, style.add_modifier(Modifier::BOLD)) {
                    return false;
                }
            }
            MarkdownInline::Strikethrough(children) => {
                if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style.add_modifier(Modifier::CROSSED_OUT),
                ) {
                    return false;
                }
            }
            MarkdownInline::Underline(children) | MarkdownInline::Insert(children) => {
                if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style.add_modifier(Modifier::UNDERLINED),
                ) {
                    return false;
                }
            }
            MarkdownInline::Highlight(children) => {
                if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style
                        .fg(agena_tui_components::theme::warning_color())
                        .add_modifier(Modifier::BOLD),
                ) {
                    return false;
                }
            }
            MarkdownInline::Superscript(children) => {
                if let Some(text) = positional_unicode(children, true) {
                    atoms.push(RichInlineAtom::Text(Span::styled(text, style)));
                } else if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style.add_modifier(Modifier::DIM),
                ) {
                    return false;
                }
            }
            MarkdownInline::Subscript(children) => {
                if let Some(text) = positional_unicode(children, false) {
                    atoms.push(RichInlineAtom::Text(Span::styled(text, style)));
                } else if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style.add_modifier(Modifier::DIM),
                ) {
                    return false;
                }
            }
            MarkdownInline::Spoiler(children) => {
                if !append_rich_inline_atoms(
                    atoms,
                    children,
                    style
                        .fg(agena_tui_components::theme::muted_color())
                        .add_modifier(Modifier::REVERSED),
                ) {
                    return false;
                }
            }
            MarkdownInline::Link { url, title, label } => {
                if !append_rich_inline_atoms(
                    atoms,
                    label,
                    style
                        .fg(agena_tui_components::theme::info_color())
                        .add_modifier(Modifier::UNDERLINED),
                ) {
                    return false;
                }
                atoms.push(RichInlineAtom::Text(Span::styled(
                    link_suffix(url, title, label),
                    Style::default().fg(agena_tui_components::theme::muted_color()),
                )));
            }
            MarkdownInline::WikiLink { url, label } => {
                if !append_rich_inline_atoms(
                    atoms,
                    label,
                    style
                        .fg(agena_tui_components::theme::info_color())
                        .add_modifier(Modifier::UNDERLINED),
                ) {
                    return false;
                }
                atoms.push(RichInlineAtom::Text(Span::styled(
                    link_suffix(url, "", label),
                    Style::default().fg(agena_tui_components::theme::muted_color()),
                )));
            }
            MarkdownInline::Image {
                url,
                alt,
                dimensions,
                ..
            } => atoms.push(RichInlineAtom::Image {
                url: url.clone(),
                alt: alt.clone(),
                dimensions: *dimensions,
            }),
            MarkdownInline::Math { literal, .. } => {
                atoms.push(RichInlineAtom::Math(literal.clone()));
            }
            MarkdownInline::FootnoteReference(name) => {
                atoms.push(RichInlineAtom::Text(Span::styled(
                    format!("[^{name}]"),
                    style
                        .fg(agena_tui_components::theme::accent_color())
                        .add_modifier(Modifier::BOLD),
                )))
            }
            MarkdownInline::Html(html) => {
                if html.to_ascii_lowercase().starts_with("<br") {
                    return false;
                }
            }
            MarkdownInline::SoftBreak => {
                atoms.push(RichInlineAtom::Text(Span::styled(" ", style)));
            }
            MarkdownInline::HardBreak => return false,
        }
    }
    true
}

fn render_list(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    node: &MarkdownNode,
    depth: usize,
    context: MarkdownRenderContext<'_>,
) {
    let MarkdownNode::List {
        ordered,
        start,
        delimiter,
        tight,
        items,
    } = node
    else {
        return;
    };
    let MarkdownRenderContext { width, i18n } = context;
    // A loose list with multi-block items needs an item boundary. Simple
    // bullet lists remain dense even when their source includes blank lines.
    let separate_items = !tight && items.iter().any(|item| item.blocks.len() > 1);
    let markers = items
        .iter()
        .enumerate()
        .map(|(offset, item)| {
            if let Some(checked) = item.checked {
                if checked {
                    "●".to_string()
                } else {
                    "○".to_string()
                }
            } else if *ordered {
                format!("{}{delimiter}", start.saturating_add(offset))
            } else {
                ["•", "◦", "▪"][depth.min(2)].to_string()
            }
        })
        .collect::<Vec<_>>();
    let marker_width = markers
        .iter()
        .map(|marker| UnicodeWidthStr::width(marker.as_str()))
        .max()
        .unwrap_or(1);
    let continuation = format!("{prefix}{}", " ".repeat(marker_width + 1));
    // Reuse the parent's hanging-indent columns for a visible nesting rail.
    // This makes levels readable without taking columns away from children.
    let nested_prefix = format!("{prefix}{}│ ", " ".repeat(marker_width.saturating_sub(1)));
    for (offset, (item, marker)) in items.iter().zip(&markers).enumerate() {
        if offset > 0 && separate_items {
            push_markdown_gap(out, prefix);
        }
        let padding =
            " ".repeat(marker_width.saturating_sub(UnicodeWidthStr::width(marker.as_str())));
        let first_prefix = format!("{prefix}{padding}{marker} ");
        let mut first = true;
        let mut previous = None;
        for block in &item.blocks {
            push_markdown_block_spacing(out, &continuation, previous, block);
            match block {
                MarkdownNode::Paragraph(inlines) if first => {
                    let start = out.len();
                    render_inline_flow(
                        out,
                        &first_prefix,
                        &continuation,
                        inlines,
                        Style::default(),
                        width,
                        i18n,
                    );
                    style_container_rails(
                        &mut out[start..],
                        agena_tui_components::theme::muted_color(),
                    );
                }
                MarkdownNode::List { .. } => {
                    render_list(out, &nested_prefix, block, depth.saturating_add(1), context)
                }
                _ if first => {
                    render_first_list_block(out, &first_prefix, &continuation, block, width, i18n)
                }
                _ => render_markdown_node(out, &continuation, block, width, i18n),
            }
            first = false;
            previous = Some(block);
        }
        if item.blocks.is_empty() {
            push_single_line(out, &first_prefix, "", Style::default(), width);
        }
    }
}

/// Render a non-paragraph first block with continuation indentation, then add
/// exactly one list marker. Existing block renderers deliberately accept one
/// repeated prefix (for quote rails, table indentation, code cards, and image
/// canvases); passing a bullet through that interface would duplicate it on
/// every physical row. Native graphics place the marker on their center row,
/// while ordinary block content uses its first row.
fn render_first_list_block(
    out: &mut Vec<RenderedLine>,
    initial_prefix: &str,
    continuation_prefix: &str,
    block: &MarkdownNode,
    width: u16,
    i18n: &I18n,
) {
    let start = out.len();
    render_markdown_node(out, continuation_prefix, block, width, i18n);
    let rendered = &out[start..];
    if rendered.is_empty() {
        return;
    }
    let marker_row = rendered
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            line.math
                .first()
                .map(|placement| row.saturating_add(usize::from(placement.size.height / 2)))
        })
        .filter(|row| *row < rendered.len())
        .unwrap_or(0);
    replace_rendered_line_prefix(
        &mut out[start + marker_row],
        continuation_prefix,
        initial_prefix,
    );
}

fn replace_rendered_line_prefix(line: &mut RenderedLine, old: &str, new: &str) {
    let Some(rest) = line.text.strip_prefix(old).map(str::to_string) else {
        return;
    };
    let replacement_spans = line.rich_line.as_ref().and_then(|rich| {
        let mut remaining = old.len();
        let mut spans = Vec::with_capacity(rich.spans.len().saturating_add(1));
        spans.push(Span::raw(new.to_string()));
        for span in &rich.spans {
            let content = span.content.as_ref();
            if remaining == 0 {
                spans.push(span.clone());
            } else if remaining >= content.len() {
                remaining -= content.len();
            } else {
                if !content.is_char_boundary(remaining) {
                    return None;
                }
                spans.push(Span::styled(content[remaining..].to_string(), span.style));
                remaining = 0;
            }
        }
        (remaining == 0).then_some(spans)
    });
    if line.rich_line.is_some() && replacement_spans.is_none() {
        return;
    }

    line.text = format!("{new}{rest}");
    if let (Some(rich), Some(spans)) = (line.rich_line.as_mut(), replacement_spans) {
        rich.spans = spans;
    }
}

fn render_alert(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    kind: MarkdownAlertKind,
    title: Option<&str>,
    blocks: &[MarkdownNode],
    width: u16,
    i18n: &I18n,
) {
    let (icon, default_title_key, color) = match kind {
        MarkdownAlertKind::Note => (
            "●",
            "transcript-alert-note",
            agena_tui_components::theme::info_color(),
        ),
        MarkdownAlertKind::Tip => (
            "◆",
            "transcript-alert-tip",
            agena_tui_components::theme::success_color(),
        ),
        MarkdownAlertKind::Important => (
            "!",
            "transcript-alert-important",
            agena_tui_components::theme::accent_color(),
        ),
        MarkdownAlertKind::Warning => (
            "▲",
            "transcript-alert-warning",
            agena_tui_components::theme::warning_color(),
        ),
        MarkdownAlertKind::Caution => (
            "■",
            "transcript-alert-caution",
            agena_tui_components::theme::danger_color(),
        ),
    };
    push_single_line(
        out,
        prefix,
        &format!("╭─ {icon} {}", alert_title(title, default_title_key, i18n)),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
        width,
    );
    let body_prefix = format!("{prefix}│ ");
    let start = out.len();
    render_markdown_children(out, &body_prefix, blocks, width, i18n);
    style_container_rails(&mut out[start..], color);
    push_single_line(out, prefix, "╰─", Style::default().fg(color), width);
}

/// Title of one Markdown alert: the author's own title when present, otherwise
/// the localized default for its kind.
fn alert_title(title: Option<&str>, default_key: &str, i18n: &I18n) -> String {
    title
        .map(str::to_owned)
        .unwrap_or_else(|| ui_text::t(i18n, default_key))
}

pub(super) fn is_diagram_language(language: &str) -> bool {
    matches!(
        language,
        "mermaid"
            | "plantuml"
            | "puml"
            | "dot"
            | "graphviz"
            | "d2"
            | "vega"
            | "vega-lite"
            | "svgbob"
            | "svg"
    )
}

fn render_diagram(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    language: &str,
    literal: &str,
    width: u16,
    i18n: &I18n,
) {
    let available = usize::from(width).saturating_sub(UnicodeWidthStr::width(prefix));
    let rendered = match language {
        "mermaid" => codex_mermaid::render_spans(literal, available)
            .map(|lines| {
                lines
                    .into_iter()
                    .map(|line| {
                        Line::from(
                            line.into_iter()
                                .map(|span| {
                                    let style = Style::default().fg(match span.role {
                                        codex_mermaid::Role::Node => {
                                            agena_tui_components::theme::accent_color()
                                        }
                                        codex_mermaid::Role::Edge => {
                                            agena_tui_components::theme::muted_color()
                                        }
                                        codex_mermaid::Role::Text => ratatui::style::Color::Reset,
                                    });
                                    Span::styled(span.text, style)
                                })
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .map_err(|error| error.to_string()),
        _ => Err(String::new()),
    };
    match rendered {
        Ok(lines) => {
            for line in lines {
                push_wrapped_rich_line(out, prefix, prefix, line, width);
            }
            return;
        }
        Err(reason) if !reason.is_empty() => {
            push_single_line(
                out,
                prefix,
                &i18n.text_args(
                    "transcript-rich-fallback",
                    &agena_tui::fl_args!("reason" => reason),
                ),
                Style::default().fg(agena_tui_components::theme::muted_color()),
                width,
            );
        }
        _ => {}
    }
    if language == "svg"
        && layout_config().native_graphics
        && let Ok(artifact) = render_markdown_svg(literal)
    {
        let prefix_width = u16::try_from(UnicodeWidthStr::width(prefix)).unwrap_or(u16::MAX);
        let available = width.saturating_sub(prefix_width).max(1);
        let size = fit_image_size(
            artifact.image.width(),
            artifact.image.height(),
            MarkdownImageDimensions::default(),
            available,
            24,
        );
        let (render_width, render_height) = (size.width, size.height);
        let column = prefix_width + available.saturating_sub(render_width) / 2;
        let start = out.len();
        for _ in 0..render_height {
            out.push(RenderedLine::plain(prefix.to_string(), Style::default()));
        }
        out[start].math.push(MathLinePlacement {
            column,
            artifact,
            size,
        });
        push_single_line(
            out,
            prefix,
            &i18n.text_args(
                "transcript-diagram-title",
                &agena_tui::fl_args!("label" => "SVG"),
            ),
            Style::default()
                .fg(agena_tui_components::theme::accent_color())
                .add_modifier(Modifier::BOLD),
            width,
        );
        return;
    }
    let label = match language {
        "puml" => "PlantUML",
        "dot" | "graphviz" => "Graphviz",
        "vega-lite" => "Vega-Lite",
        "svgbob" => "Svgbob",
        "svg" => "SVG",
        language => language,
    };
    push_single_line(
        out,
        prefix,
        &i18n.text_args(
            "transcript-diagram-title",
            &agena_tui::fl_args!("label" => label),
        ),
        Style::default()
            .fg(agena_tui_components::theme::accent_color())
            .add_modifier(Modifier::BOLD),
        width,
    );
    let source = format!("```{language}\n{}\n```", literal.trim_end_matches('\n'));
    push_markdown_code_block(out, prefix, &source, width, i18n);
}

fn render_ast_table(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    alignments: &[MarkdownAlignment],
    rows: &[MarkdownTableRow],
    width: u16,
    i18n: &I18n,
) {
    if rows.is_empty() {
        return;
    }
    let column_count = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    if column_count == 0 {
        return;
    }
    let separator_width = column_count.saturating_mul(3).saturating_add(1);
    let prefix_width = UnicodeWidthStr::width(prefix);
    let budget = usize::from(width)
        .saturating_sub(prefix_width)
        .saturating_sub(separator_width);
    // Size columns from the representation that is actually drawn. Rich
    // Markdown adds visible text that is absent from `inline_plain_text`, most
    // notably the destination suffix on links and wiki links. Measuring only
    // the label leaves unused terminal width and then wraps the suffix inside
    // an unnecessarily narrow cell.
    let natural_widths = (0..column_count)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.cells.get(column))
                .map(|cell| {
                    rich_inline_lines(cell, Style::default(), i18n)
                        .iter()
                        .map(|line| rich_spans_width(line.spans.as_slice()))
                        .max()
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    let widths = fit_table_column_widths(natural_widths.as_slice(), budget);
    if widths.len() != column_count {
        render_rich_table_fallback(out, prefix, rows, width, i18n);
        return;
    }
    let table_alignments = (0..column_count)
        .map(|index| {
            match alignments
                .get(index)
                .copied()
                .unwrap_or(MarkdownAlignment::None)
            {
                MarkdownAlignment::None | MarkdownAlignment::Left => TableColumnAlignment::Left,
                MarkdownAlignment::Center => TableColumnAlignment::Center,
                MarkdownAlignment::Right => TableColumnAlignment::Right,
            }
        })
        .collect::<Vec<_>>();
    let border_style = Style::default().fg(agena_tui_components::theme::muted_color());
    push_table_border(out, prefix, &widths, "┌", "┬", "┐", border_style);
    for (row_index, row) in rows.iter().enumerate() {
        let navigation_unit = out.len();
        render_rich_table_row(out, prefix, row, &widths, &table_alignments, width, i18n);
        let navigation_copy_text: std::sync::Arc<str> = row
            .cells
            .iter()
            .map(|cell| inline_plain_text(cell))
            .collect::<Vec<_>>()
            .join("\t")
            .into();
        for line in &mut out[navigation_unit..] {
            line.navigation_unit = Some(navigation_unit);
            line.navigation_copy_text.clone_from(&navigation_copy_text);
        }
        if row_index == 0 && rows.len() > 1 {
            push_table_border(out, prefix, &widths, "├", "┼", "┤", border_style);
        }
    }
    push_table_border(out, prefix, &widths, "└", "┴", "┘", border_style);
}

fn render_rich_table_row(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    row: &MarkdownTableRow,
    widths: &[usize],
    alignments: &[TableColumnAlignment],
    width: u16,
    i18n: &I18n,
) {
    let base = if row.header {
        Style::default()
            .fg(agena_tui_components::theme::accent_color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let cells = widths
        .iter()
        .enumerate()
        .map(|(index, cell_width)| {
            let logical_lines = row
                .cells
                .get(index)
                .map(|cell| rich_inline_lines(cell, base, i18n))
                .unwrap_or_default();
            let mut wrapped = logical_lines
                .into_iter()
                .flat_map(|line| wrap_rich_line(&line.spans, *cell_width, *cell_width))
                .collect::<Vec<_>>();
            if wrapped.is_empty() {
                wrapped.push(Line::default());
            }
            wrapped
        })
        .collect::<Vec<_>>();
    let row_height = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let border_style = Style::default().fg(agena_tui_components::theme::muted_color());
    for line_index in 0..row_height {
        let mut copy_cells = Vec::with_capacity(widths.len());
        let mut copy_segments = Vec::with_capacity(widths.len());
        let mut display_column = UnicodeWidthStr::width(prefix).saturating_add(1);
        let mut spans = vec![
            Span::raw(prefix.to_string()),
            Span::styled("│", border_style),
        ];
        for (column, cell_width) in widths.iter().enumerate() {
            spans.push(Span::raw(" "));
            display_column = display_column.saturating_add(1);
            let content_line = cells
                .get(column)
                .and_then(|lines| lines.get(line_index))
                .cloned()
                .unwrap_or_default();
            // Wrapping can leave a single wide grapheme in a narrower cell.
            // Use the visible replacement for both padding and pointer copy.
            let (content_line, _) =
                truncate_line_display_width(content_line, *cell_width, Some("…"));
            let copy_text = line_plain_text(&content_line);
            let content_width = display_width(&copy_text);
            copy_cells.push(copy_text.clone());
            let mut content = content_line.spans;
            let padding = cell_width.saturating_sub(content_width);
            let alignment = alignments
                .get(column)
                .copied()
                .unwrap_or(TableColumnAlignment::Left);
            let left = match alignment {
                TableColumnAlignment::Left => 0,
                TableColumnAlignment::Right => padding,
                TableColumnAlignment::Center => padding / 2,
            };
            let right = padding.saturating_sub(left);
            if left > 0 {
                spans.push(Span::raw(" ".repeat(left)));
            }
            display_column = display_column.saturating_add(left);
            if !copy_text.is_empty() {
                copy_segments.push(RenderedCopySegment {
                    display_column,
                    text: copy_text,
                    separator_before: if column == 0 {
                        String::new()
                    } else {
                        "\t".to_string()
                    },
                });
            }
            spans.append(&mut content);
            display_column = display_column.saturating_add(content_width);
            if right > 0 {
                spans.push(Span::raw(" ".repeat(right)));
            }
            display_column = display_column.saturating_add(right).saturating_add(2);
            spans.push(Span::raw(" "));
            spans.push(Span::styled("│", border_style));
        }
        let line = Line::from(spans);
        if display_width(&line_plain_text(&line)) <= usize::from(width) {
            out.push(
                RenderedLine::rich(line)
                    .with_copy_projection(
                        copy_cells.join("\t"),
                        UnicodeWidthStr::width(prefix).saturating_add(1),
                    )
                    .with_copy_segments(copy_segments),
            );
        }
    }
}

fn render_rich_table_fallback(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    rows: &[MarkdownTableRow],
    width: u16,
    i18n: &I18n,
) {
    let border_style = Style::default().fg(agena_tui_components::theme::muted_color());
    for row in rows {
        let navigation_unit = out.len();
        let base = if row.header {
            Style::default()
                .fg(agena_tui_components::theme::accent_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        // Every cell flows onto one horizontally rendered row
        // (`│ cell1 │ cell2 │ … │`) and wraps at the terminal edge, so a wide
        // table stays readable instead of stacking one cell per terminal row.
        // Cells keep their inline Markdown styling (bold, links, code, …).
        let mut spans = vec![Span::styled("│ ", border_style)];
        for (index, cell) in row.cells.iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled(" │ ", border_style));
            }
            for (line_index, line) in rich_inline_lines(cell, base, i18n).into_iter().enumerate() {
                if line_index > 0 {
                    spans.push(Span::raw(" "));
                }
                spans.extend(line.spans);
            }
        }
        spans.push(Span::styled(" │", border_style));
        push_wrapped_rich_line(out, prefix, prefix, Line::from(spans), width);
        let navigation_copy_text: std::sync::Arc<str> = row
            .cells
            .iter()
            .map(|cell| inline_plain_text(cell))
            .collect::<Vec<_>>()
            .join("\t")
            .into();
        for line in &mut out[navigation_unit..] {
            line.navigation_unit = Some(navigation_unit);
            line.navigation_copy_text.clone_from(&navigation_copy_text);
            // Mirror the full-grid projection: a free-form selection of a
            // fallback row copies tab-separated cells without the border rails.
            line.copy_text = navigation_copy_text.to_string();
            line.copy_column = UnicodeWidthStr::width(prefix).saturating_add(1);
            line.copy_segments.clear();
        }
    }
}

fn render_image_block(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    alt: &str,
    url: &str,
    title: &str,
    dimensions: MarkdownImageDimensions,
    link_url: Option<&str>,
    context: MarkdownRenderContext<'_>,
) {
    let MarkdownRenderContext { width, i18n } = context;
    let caption = markdown_image_caption(alt, title, url, i18n);
    if image_rendering_enabled()
        && let Ok(artifact) = render_markdown_image(url)
    {
        let prefix_width = u16::try_from(UnicodeWidthStr::width(prefix)).unwrap_or(u16::MAX);
        let available = width.saturating_sub(prefix_width).max(1);
        let size = fit_image_size(
            artifact.image.width(),
            artifact.image.height(),
            dimensions,
            available,
            24,
        );
        let (render_width, render_height) = (size.width, size.height);
        let column = prefix_width + available.saturating_sub(render_width) / 2;
        if layout_config().native_graphics {
            let start = out.len();
            for _ in 0..render_height {
                out.push(RenderedLine::plain(prefix.to_string(), Style::default()));
            }
            out[start].math.push(MathLinePlacement {
                column,
                artifact,
                size,
            });
        } else {
            let inset = format!("{prefix}{}", " ".repeat(usize::from(column - prefix_width)));
            for line in image_halfblock_lines_shared(&artifact, size) {
                let mut spans = vec![Span::raw(inset.clone())];
                spans.extend(line.spans);
                out.push(
                    RenderedLine::rich(Line::from(spans))
                        .with_copy_projection(String::new(), usize::from(column)),
                );
            }
        }
        push_single_line(
            out,
            prefix,
            &format!("🖼  {caption}"),
            Style::default().fg(agena_tui_components::theme::muted_color()),
            width,
        );
        if let Some(link_url) = link_url {
            push_image_source_line(out, prefix, "↗", link_url, width);
        }
        return;
    }

    // Remote images use an asynchronous bounded cache. Until a download
    // completes—or during a text-only export—retain an accessible
    // source preview without blocking terminal input.
    let image_line = out.len();
    push_wrapped_rich_line(
        out,
        prefix,
        prefix,
        Line::from(vec![
            Span::styled(
                "🖼  ",
                Style::default().fg(agena_tui_components::theme::accent_color()),
            ),
            Span::styled(caption, Style::default().add_modifier(Modifier::BOLD)),
        ]),
        width,
    );
    push_image_source_line(
        out,
        prefix,
        "↳",
        markdown_image_source_label(url, i18n).as_str(),
        width,
    );
    if let Some(link_url) = link_url {
        push_image_source_line(out, prefix, "↗", link_url, width);
    }
    if image_rendering_enabled()
        && (url.starts_with("http://") || url.starts_with("https://"))
        && let Some(line) = out.get_mut(image_line)
    {
        line.remote_image_sources.push(url.to_owned());
    }
}

fn push_image_source_line(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    marker: &str,
    target: &str,
    width: u16,
) {
    let source_prefix = format!("{prefix}   ");
    push_wrapped_rich_line(
        out,
        &source_prefix,
        &source_prefix,
        Line::from(Span::styled(
            format!("{marker} {}", bounded_image_preview(target)),
            Style::default()
                .fg(agena_tui_components::theme::info_color())
                .add_modifier(Modifier::UNDERLINED),
        )),
        width,
    );
}

/// Render an image attachment through the same bounded, workspace-confined
/// graphics pipeline used by Markdown images. Returning `false` means the
/// attachment is not an image or has no renderable source and should retain
/// the caller's ordinary attachment presentation.
pub fn render_attachment_image(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    item: &PartAttachment,
    width: u16,
    i18n: &I18n,
) -> bool {
    if item.kind != PartAttachmentKind::Image {
        return false;
    }
    let Some(source) = attachment_image_source(item) else {
        return false;
    };
    let alt = item
        .filename
        .as_deref()
        .or(item.title.as_deref())
        .unwrap_or_default();
    let alt = image_placeholder_label(i18n, alt);
    render_image_block(
        out,
        prefix,
        alt.as_str(),
        source.as_ref(),
        item.title.as_deref().unwrap_or_default(),
        MarkdownImageDimensions::default(),
        None,
        MarkdownRenderContext { width, i18n },
    );
    true
}

pub(super) fn attachment_image_source(item: &PartAttachment) -> Option<Cow<'_, str>> {
    match &item.source {
        PartAttachmentSource::Url { url }
        | PartAttachmentSource::DataUrl { url }
        | PartAttachmentSource::LocalPath { path: url } => Some(Cow::Borrowed(url.as_str())),
        PartAttachmentSource::Base64 { data } | PartAttachmentSource::ProviderData { data, .. } => {
            bounded_image_data_url(&item.mime, data)
                .ok()
                .map(Cow::Owned)
        }
        // Provider-hosted ids and degraded attachments have no bytes to render;
        // the caller keeps its ordinary text presentation for them.
        PartAttachmentSource::FileId { .. } | PartAttachmentSource::Unavailable { .. } => None,
    }
}

/// Caption of one Markdown image: the alt text, or the source's file name when
/// the alt text is empty, with the localized placeholder as the last resort.
pub(super) fn markdown_image_caption(alt: &str, title: &str, url: &str, i18n: &I18n) -> String {
    let alt = alt.trim();
    let title = title.trim();
    let label = if alt.is_empty() {
        markdown_image_filename(url).unwrap_or_default()
    } else {
        alt
    };
    let label = image_placeholder_label(i18n, bounded_image_preview(label).as_ref());
    if title.is_empty() || title == label {
        label
    } else {
        format!("{label} — {}", bounded_image_preview(title))
    }
}

fn markdown_image_filename(source: &str) -> Option<&str> {
    // Base64 may contain '/'. Its final payload segment is not a filename.
    if source.trim_start().starts_with("data:") {
        return None;
    }
    let source = source.split(['?', '#']).next().unwrap_or(source);
    source
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty() && !name.contains(':'))
}

/// Source line of one Markdown image: data URLs are described by the localized
/// embedded-image label instead of dumping their payload.
pub(super) fn markdown_image_source_label(source: &str, i18n: &I18n) -> String {
    if source.trim_start().starts_with("data:") {
        ui_text::t(i18n, "transcript-image-embedded")
    } else {
        bounded_image_preview(source).into_owned()
    }
}

fn bounded_image_preview(source: &str) -> Cow<'_, str> {
    const MAX_PREVIEW_BYTES: usize = 512;
    if source.len() <= MAX_PREVIEW_BYTES {
        return Cow::Borrowed(source);
    }
    let mut end = MAX_PREVIEW_BYTES;
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}…", &source[..end]))
}

pub(super) fn fit_image_size(
    image_width: u32,
    image_height: u32,
    dimensions: MarkdownImageDimensions,
    max_width: u16,
    max_height: u16,
) -> Size {
    let config = layout_config();
    let natural_width = u64::from(image_width.max(1));
    let natural_height = u64::from(image_height.max(1));
    let (mut pixel_width, mut pixel_height) = match (
        dimensions.width_px.map(u64::from),
        dimensions.height_px.map(u64::from),
    ) {
        // HTML can request both dimensions, but native terminal protocols do
        // not all interpret a conflicting rectangle identically. Treat it as
        // a bounding box and retain the source aspect ratio on every backend.
        (Some(width), Some(height)) => {
            fit_pixels_to_box(natural_width, natural_height, width.max(1), height.max(1))
        }
        (Some(width), None) => (
            width.max(1),
            natural_height
                .saturating_mul(width.max(1))
                .div_ceil(natural_width)
                .max(1),
        ),
        (None, Some(height)) => (
            natural_width
                .saturating_mul(height.max(1))
                .div_ceil(natural_height)
                .max(1),
            height.max(1),
        ),
        (None, None) => (natural_width, natural_height),
    };

    // Fit in pixel space before rounding to terminal cells. Scaling the
    // already-rounded cell rectangle compounds the independent horizontal and
    // vertical rounding errors and can visibly elongate an image, especially
    // for small images or narrow viewports.
    let cell_width = u64::from(config.cell_width.max(1));
    let cell_height = u64::from(config.cell_height.max(1));
    let max_pixel_width = u64::from(max_width.max(1)).saturating_mul(cell_width);
    let max_pixel_height = u64::from(max_height.max(1)).saturating_mul(cell_height);
    (pixel_width, pixel_height) =
        fit_pixels_to_box(pixel_width, pixel_height, max_pixel_width, max_pixel_height);

    Size::new(
        pixel_width
            .div_ceil(cell_width)
            .clamp(1, u64::from(max_width.max(1))) as u16,
        pixel_height
            .div_ceil(cell_height)
            .clamp(1, u64::from(max_height.max(1))) as u16,
    )
}

fn fit_pixels_to_box(
    mut width: u64,
    mut height: u64,
    max_width: u64,
    max_height: u64,
) -> (u64, u64) {
    width = width.max(1);
    height = height.max(1);
    let max_width = max_width.max(1);
    let max_height = max_height.max(1);
    if width > max_width {
        height = height.saturating_mul(max_width).div_ceil(width).max(1);
        width = max_width;
    }
    if height > max_height {
        width = width.saturating_mul(max_height).div_ceil(height).max(1);
        height = max_height;
    }
    (width, height)
}

fn front_matter_body(front_matter: &str) -> String {
    let mut lines = front_matter.trim_matches('\n').lines().collect::<Vec<_>>();
    if lines.first().is_some_and(|line| line.trim() == "---") {
        lines.remove(0);
    }
    if lines
        .last()
        .is_some_and(|line| matches!(line.trim(), "---" | "..."))
    {
        lines.pop();
    }
    lines.join("\n")
}

fn link_suffix(url: &str, title: &str, label: &[MarkdownInline]) -> String {
    let title = title.trim();
    if inline_plain_text(label).trim() == url.trim() {
        if title.is_empty() {
            String::new()
        } else {
            format!(" ({title})")
        }
    } else if title.is_empty() {
        format!(" ({url})")
    } else {
        format!(" ({url} — {title})")
    }
}

fn rich_inline_lines(
    inlines: &[MarkdownInline],
    base_style: Style,
    i18n: &I18n,
) -> Vec<Line<'static>> {
    let mut rows = vec![Vec::new()];
    append_inline_spans(&mut rows, inlines, base_style, i18n);
    rows.into_iter().map(Line::from).collect()
}

fn inline_code_style(style: Style, palette: agena_tui_components::ThemePalette) -> Style {
    let style = style.fg(palette.code_fg).bg(palette.code_bg);
    if palette.code_bg == ratatui::style::Color::Reset {
        // Without a detected background, keep a code cue in terminal colors.
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

fn append_inline_spans(
    rows: &mut Vec<Vec<Span<'static>>>,
    inlines: &[MarkdownInline],
    style: Style,
    i18n: &I18n,
) {
    for inline in inlines {
        match inline {
            MarkdownInline::Text(text) | MarkdownInline::Emoji(text) => {
                rows.last_mut()
                    .expect("inline rows are never empty")
                    .push(Span::styled(text.clone(), style));
            }
            MarkdownInline::Code(code) => rows
                .last_mut()
                .expect("inline rows are never empty")
                .push(Span::styled(
                    code.clone(),
                    inline_code_style(style, agena_tui_components::theme::active_palette()),
                )),
            MarkdownInline::Emphasis(children) => {
                append_inline_spans(rows, children, style.add_modifier(Modifier::ITALIC), i18n)
            }
            MarkdownInline::Strong(children) => {
                append_inline_spans(rows, children, style.add_modifier(Modifier::BOLD), i18n)
            }
            MarkdownInline::Strikethrough(children) => append_inline_spans(
                rows,
                children,
                style.add_modifier(Modifier::CROSSED_OUT),
                i18n,
            ),
            MarkdownInline::Underline(children) | MarkdownInline::Insert(children) => {
                append_inline_spans(
                    rows,
                    children,
                    style.add_modifier(Modifier::UNDERLINED),
                    i18n,
                )
            }
            MarkdownInline::Highlight(children) => append_inline_spans(
                rows,
                children,
                style
                    .fg(agena_tui_components::theme::warning_color())
                    .add_modifier(Modifier::BOLD),
                i18n,
            ),
            MarkdownInline::Superscript(children) => {
                if let Some(text) = positional_unicode(children, true) {
                    rows.last_mut()
                        .expect("inline rows are never empty")
                        .push(Span::styled(text, style));
                } else {
                    append_inline_spans(rows, children, style.add_modifier(Modifier::DIM), i18n);
                }
            }
            MarkdownInline::Subscript(children) => {
                if let Some(text) = positional_unicode(children, false) {
                    rows.last_mut()
                        .expect("inline rows are never empty")
                        .push(Span::styled(text, style));
                } else {
                    append_inline_spans(rows, children, style.add_modifier(Modifier::DIM), i18n);
                }
            }
            MarkdownInline::Spoiler(children) => append_inline_spans(
                rows,
                children,
                style
                    .fg(agena_tui_components::theme::muted_color())
                    .add_modifier(Modifier::REVERSED),
                i18n,
            ),
            MarkdownInline::Link { url, title, label } => {
                append_inline_spans(
                    rows,
                    label,
                    style
                        .fg(agena_tui_components::theme::info_color())
                        .add_modifier(Modifier::UNDERLINED),
                    i18n,
                );
                rows.last_mut()
                    .expect("inline rows are never empty")
                    .push(Span::styled(
                        link_suffix(url, title, label),
                        Style::default().fg(agena_tui_components::theme::muted_color()),
                    ));
            }
            MarkdownInline::WikiLink { url, label } => {
                append_inline_spans(
                    rows,
                    label,
                    style
                        .fg(agena_tui_components::theme::info_color())
                        .add_modifier(Modifier::UNDERLINED),
                    i18n,
                );
                rows.last_mut()
                    .expect("inline rows are never empty")
                    .push(Span::styled(
                        link_suffix(url, "", label),
                        Style::default().fg(agena_tui_components::theme::muted_color()),
                    ));
            }
            MarkdownInline::Image { url, alt, .. } => rows
                .last_mut()
                .expect("inline rows are never empty")
                .push(Span::styled(
                    format!(
                        "🖼 {} ({})",
                        image_placeholder_label(i18n, bounded_image_preview(alt).as_ref()),
                        markdown_image_source_label(url, i18n)
                    ),
                    style.fg(agena_tui_components::theme::info_color()),
                )),
            MarkdownInline::Math { literal, .. } => rows
                .last_mut()
                .expect("inline rows are never empty")
                .push(Span::styled(
                    unicode_formula(literal, false).join(" "),
                    style.fg(agena_tui_components::theme::accent_color()),
                )),
            MarkdownInline::FootnoteReference(name) => rows
                .last_mut()
                .expect("inline rows are never empty")
                .push(Span::styled(
                    format!("[^{name}]"),
                    style
                        .fg(agena_tui_components::theme::accent_color())
                        .add_modifier(Modifier::BOLD),
                )),
            MarkdownInline::Html(html) => {
                if html.trim().eq_ignore_ascii_case("<br>")
                    || html.trim().eq_ignore_ascii_case("<br/>")
                    || html.trim().eq_ignore_ascii_case("<br />")
                {
                    rows.push(Vec::new());
                }
            }
            MarkdownInline::SoftBreak => rows
                .last_mut()
                .expect("inline rows are never empty")
                .push(Span::styled(" ", style)),
            MarkdownInline::HardBreak => rows.push(Vec::new()),
        }
    }
}

fn positional_unicode(inlines: &[MarkdownInline], superscript: bool) -> Option<String> {
    let mut source = String::new();
    for inline in inlines {
        match inline {
            MarkdownInline::Text(text) | MarkdownInline::Emoji(text) => source.push_str(text),
            _ => return None,
        }
    }
    positional_unicode_text(&source, superscript)
}

fn inlines_contain_rich_graphics(inlines: &[MarkdownInline]) -> bool {
    inlines.iter().any(|inline| match inline {
        MarkdownInline::Math { .. } | MarkdownInline::Image { .. } => true,
        MarkdownInline::Emphasis(children)
        | MarkdownInline::Strong(children)
        | MarkdownInline::Strikethrough(children)
        | MarkdownInline::Underline(children)
        | MarkdownInline::Highlight(children)
        | MarkdownInline::Insert(children)
        | MarkdownInline::Superscript(children)
        | MarkdownInline::Subscript(children)
        | MarkdownInline::Spoiler(children)
        | MarkdownInline::Link {
            label: children, ..
        }
        | MarkdownInline::WikiLink {
            label: children, ..
        } => inlines_contain_rich_graphics(children),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_tui_components::{ColorScheme, ThemePalette};
    use ratatui::style::{Color, Modifier, Style};

    #[test]
    fn embedded_image_placeholders_never_display_base64_payloads() {
        let i18n = I18n::english();
        let source = format!("data:image/png;base64,{}", "abc/".repeat(256 * 1024));
        assert!(markdown_image_filename(&source).is_none());
        assert!(markdown_image_caption("", "", &source, &i18n).len() < 128);
        assert!(markdown_image_source_label(&source, &i18n).len() < 128);
        let mut rows = vec![Vec::new()];
        append_inline_spans(
            &mut rows,
            &[MarkdownInline::Image {
                url: source,
                title: String::new(),
                alt: "sample".into(),
                dimensions: Default::default(),
            }],
            Style::default(),
            &i18n,
        );
        let text = rows
            .into_iter()
            .flatten()
            .map(|span| span.content.into_owned())
            .collect::<String>();
        assert!(text.len() < 256);
        assert!(!text.contains("abc/"));
    }

    #[test]
    fn image_preview_limits_keep_utf8_boundaries() {
        let source = "界".repeat(1000);
        let preview = bounded_image_preview(&source);
        assert!(preview.len() <= 515);
        assert!(preview.ends_with('…'));
        assert!(preview.starts_with("界界"));
        assert!(matches!(
            bounded_image_preview("short.png"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn inline_code_stays_visible_on_light_dark_and_unknown_backgrounds() {
        for scheme in [ColorScheme::Dark, ColorScheme::Light] {
            let palette = ThemePalette::for_scheme(scheme);
            let style = inline_code_style(Style::default(), palette);
            assert_eq!(style.fg, Some(palette.code_fg));
            assert_eq!(style.bg, Some(palette.code_bg));
            assert!(!style.add_modifier.contains(Modifier::BOLD));
            let strong = inline_code_style(Style::default().add_modifier(Modifier::BOLD), palette);
            assert!(strong.add_modifier.contains(Modifier::BOLD));
        }
        let style = inline_code_style(Style::default(), ThemePalette::for_unknown_background());
        assert_eq!(style.fg, Some(Color::Reset));
        assert_eq!(style.bg, Some(Color::Reset));
        assert!(style.add_modifier.contains(Modifier::BOLD));
    }
}
