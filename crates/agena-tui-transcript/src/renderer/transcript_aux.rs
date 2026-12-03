use super::{DiffPatch, DiffRowKind};

pub(crate) const DIFF_PREVIEW_ROWS: usize = 200;

pub(crate) fn push_diff_preview_notice(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    omitted: usize,
    width: u16,
    i18n: &I18n,
) {
    let notice = i18n.text_args(
        "message-tool-output-collapsed",
        &agena_tui::fl_args!("lines" => omitted as i64),
    );
    let notice = crate::sanitize_terminal_text(notice.trim());
    let width_cells = usize::from(width);
    let prefix_width = UnicodeWidthStr::width(prefix);
    let prefix = if prefix_width + "/pager".len() <= width_cells {
        prefix
    } else {
        ""
    };
    let available = width_cells.saturating_sub(UnicodeWidthStr::width(prefix));
    let separator = if UnicodeWidthStr::width(notice.as_str()) + " · /pager".width() <= available {
        " · "
    } else {
        "\n"
    };
    let start = out.len();
    super::push_wrapped_line(
        out,
        prefix,
        prefix,
        &format!("{notice}{separator}/pager"),
        Style::default().fg(agena_tui_components::theme::muted_color()),
        width,
    );
    for line in &mut out[start..] {
        line.copy_text.clear();
    }
}

/// Paint from the parsed patch and return the number of source rows still
/// hidden, including a partially painted row when it reaches the budget.
pub(crate) fn push_diff_patch(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    patch: &DiffPatch,
    width: u16,
    i18n: &I18n,
    row_limit: usize,
) -> usize {
    let palette = agena_tui_components::theme::active_palette();
    let width = usize::from(width).max(1);
    let prefix = if width > UnicodeWidthStr::width(prefix) {
        prefix
    } else {
        ""
    };
    let prefix_width = UnicodeWidthStr::width(prefix);
    let available = width - prefix_width;
    let first_row = out.len();
    let mut omitted = patch.files.iter().map(|file| file.rows.len() + 1).sum();
    let remaining = |out: &[RenderedLine]| row_limit.saturating_sub(out.len() - first_row);
    for file in &patch.files {
        if remaining(out) == 0 {
            break;
        }
        let path = if !file.old_path.is_empty() && file.old_path != file.path {
            format!("{} → {}", file.old_path, file.path)
        } else if file.path.is_empty() {
            ui_text::t(i18n, "transcript-diff-changes")
        } else {
            file.path.clone()
        };
        let visible_path = diff_row_prefix(&path, remaining(out), available);
        let title = [
            Span::styled(
                format!("{} ", file.change.unwrap_or('M')),
                Style::default().fg(palette.muted),
            ),
            Span::styled(
                visible_path.to_owned(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  +{}", file.additions),
                Style::default().fg(palette.success),
            ),
            Span::styled(
                format!(" −{}", file.deletions),
                Style::default().fg(palette.danger),
            ),
        ];
        let title_copy = format!(
            "{} {path}  +{} −{}",
            file.change.unwrap_or('M'),
            file.additions,
            file.deletions
        );
        if !push_diff_row(out, prefix, &title, &title_copy, available, remaining(out))
            || visible_path.len() < path.len()
        {
            return omitted;
        }
        omitted -= 1;

        let digits = file.last_line.max(1).to_string().len();
        let gutter = (digits + 2).min(available.saturating_sub(1));
        let body_width = available - gutter;
        let mut highlight_bytes = remaining(out).saturating_mul(body_width).saturating_mul(4);
        let mut highlighted = std::path::Path::new(&file.path)
            .extension()
            .and_then(|value| value.to_str())
            .map(|language| {
                let source = file
                    .rows
                    .iter()
                    .take(remaining(out))
                    .filter(|row| !matches!(row.kind, DiffRowKind::Hunk | DiffRowKind::Note))
                    .map(|row| &patch.source[row.text.clone()])
                    .take_while(|text| {
                        let Some(left) = highlight_bytes.checked_sub(text.len()) else {
                            return false;
                        };
                        highlight_bytes = left;
                        true
                    })
                    .collect::<Vec<_>>();
                syntax_highlight_lines(language, &source, palette).into_iter()
            })
            .into_iter()
            .flatten();

        for row in &file.rows {
            let budget = remaining(out);
            if budget == 0 {
                return omitted;
            }
            let source = &patch.source[row.text.clone()];
            if matches!(row.kind, DiffRowKind::Hunk | DiffRowKind::Note) {
                let visible = diff_row_prefix(source, budget, available);
                let spans = [Span::styled(
                    visible.to_owned(),
                    Style::default().fg(palette.muted),
                )];
                if !push_diff_row(out, prefix, &spans, source, available, budget)
                    || visible.len() < source.len()
                {
                    return omitted;
                }
                omitted -= 1;
                continue;
            }
            let (marker, color) = match row.kind {
                DiffRowKind::Added => ("+", palette.success),
                DiffRowKind::Removed => ("-", palette.danger),
                _ => (" ", palette.muted),
            };
            let background = if row.kind == DiffRowKind::Context {
                palette.code_bg
            } else {
                diff_background(palette.code_bg, color)
            };
            let visible = diff_row_prefix(source, budget, body_width);
            let mut spans = highlighted
                .next()
                .filter(|_| visible.len() == source.len())
                .unwrap_or_else(|| {
                    vec![Span::styled(
                        visible.replace('\t', "    "),
                        Style::default().fg(palette.code_fg),
                    )]
                });
            for span in &mut spans {
                span.style = span.style.bg(background);
            }
            let number = if row.kind == DiffRowKind::Removed {
                row.old_line
            } else {
                row.new_line
            }
            .unwrap_or(0);
            let navigation_unit = out.len();
            let navigation_text =
                RenderedLine::shared_navigation_text(&format!("{marker}{source}"));
            let wrapped = wrap_rich_line(&spans, body_width, body_width);
            let clipped = wrapped.len() > budget || visible.len() < source.len();
            for (index, body) in wrapped.into_iter().take(budget).enumerate() {
                let body_text = body
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let mut line = vec![Span::raw(prefix.to_owned())];
                if gutter > 0 {
                    let label = if index == 0 {
                        format!("{number:>digits$} ")
                    } else {
                        " ".repeat(digits + 1)
                    };
                    line.push(Span::styled(
                        truncate_display_width(&label, gutter - 1),
                        Style::default().fg(palette.muted).bg(background),
                    ));
                    line.push(Span::styled(
                        if index == 0 { marker } else { " " },
                        Style::default().fg(color).bg(background),
                    ));
                }
                line.extend(body.spans);
                let padding = body_width.saturating_sub(UnicodeWidthStr::width(body_text.as_str()));
                line.push(Span::styled(
                    " ".repeat(padding),
                    Style::default().bg(background),
                ));
                out.push(
                    RenderedLine::rich(Line::from(line))
                        .with_copy_projection(
                            if index == 0 {
                                format!("{marker}{body_text}")
                            } else {
                                body_text
                            },
                            prefix_width + gutter.saturating_sub(1),
                        )
                        .with_shared_navigation_unit(navigation_unit, navigation_text.clone()),
                );
            }
            if clipped {
                return omitted;
            }
            omitted -= 1;
        }
    }
    omitted
}

fn diff_row_prefix(source: &str, remaining_rows: usize, row_width: usize) -> &str {
    let max_chars = remaining_rows.saturating_mul(row_width);
    if source.len() <= max_chars {
        source
    } else {
        agena_tui_components::text::clip_grapheme_chars(source, max_chars)
    }
}

fn push_diff_row(
    out: &mut Vec<RenderedLine>,
    prefix: &str,
    spans: &[Span<'static>],
    source: &str,
    width: usize,
    row_limit: usize,
) -> bool {
    let navigation_unit = out.len();
    let navigation_text = RenderedLine::shared_navigation_text(source);
    let wrapped = wrap_rich_line(spans, width, width);
    let complete = wrapped.len() <= row_limit;
    for line in wrapped.into_iter().take(row_limit) {
        let copy = agena_tui_components::text::line_plain_text(&line);
        let mut spans = vec![Span::raw(prefix.to_owned())];
        spans.extend(line.spans);
        out.push(
            RenderedLine::rich(Line::from(spans))
                .with_copy_projection(copy, UnicodeWidthStr::width(prefix))
                .with_shared_navigation_unit(navigation_unit, navigation_text.clone()),
        );
    }
    complete
}

fn diff_background(
    base: ratatui::style::Color,
    accent: ratatui::style::Color,
) -> ratatui::style::Color {
    use ratatui::style::Color;
    match (base, accent) {
        (Color::Rgb(r, g, b), Color::Rgb(ar, ag, ab)) => {
            let blend = |value: u8, accent: u8| ((value as u16 * 9 + accent as u16) / 10) as u8;
            Color::Rgb(blend(r, ar), blend(g, ag), blend(b, ab))
        }
        _ => base,
    }
}

pub(crate) fn tool_api_display_name(name: &str) -> Option<&'static str> {
    match name {
        "tools_list" => Some("tools.list"),
        "tools_search" => Some("tools.search"),
        "tools_help" => Some("tools.help"),
        "tools_tags" => Some("tools.tags"),
        "tools_call" => Some("tools.call"),
        _ => None,
    }
}
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use super::{I18n, RenderedLine, syntax_highlight_lines, truncate_display_width, wrap_rich_line};
use crate::ui_text;
