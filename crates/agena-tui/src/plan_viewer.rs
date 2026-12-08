//! A compact plan reader with one scroll owner and frame-local pointer targets.
use crate::{i18n::I18n, user_input::markdown_lines};
use agena_tui_components::theme::{danger_color, muted_style};
use agena_tui_components::{FramedSurfaceSpec, SurfaceMode, render_framed_surface};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use std::cell::{Cell, RefCell};

#[derive(Debug, Clone, PartialEq, Eq)]
/// Scrollable presentation state and rendered line cache for the plan viewer.
pub struct PlanViewerPresentation {
    scroll: Cell<u16>,
    max_scroll: Cell<u16>,
    content: RefCell<Option<(String, u16, Vec<Line<'static>>)>>,
}

impl Default for PlanViewerPresentation {
    fn default() -> Self {
        Self {
            scroll: Cell::new(0),
            max_scroll: Cell::new(u16::MAX),
            content: RefCell::new(None),
        }
    }
}

impl PlanViewerPresentation {
    /// Creates a new `PlanViewerPresentation` positioned at the top.
    pub fn new() -> Self {
        Self::default()
    }
    /// Returns the current vertical scroll offset in lines.
    pub fn scroll(&self) -> u16 {
        self.scroll.get()
    }
    /// Sets the vertical scroll offset, clamped to the maximum scroll bound.
    pub fn scroll_to(&mut self, scroll: u16) {
        self.scroll.set(scroll.min(self.max_scroll.get()));
    }
    /// Adjusts the vertical scroll offset by `delta`, clamped to valid bounds.
    pub fn scroll_by(&mut self, delta: i64) {
        self.scroll.set(
            (i64::from(self.scroll.get()) + delta).clamp(0, i64::from(self.max_scroll.get()))
                as u16,
        );
    }
}

#[allow(clippy::too_many_arguments)]
/// Renders the scrollable plan viewer widget into `area`.
pub fn render_plan_viewer(
    frame: &mut Frame,
    area: Rect,
    presentation: &PlanViewerPresentation,
    summary: Option<&str>,
    markdown: Option<&str>,
    autorun: Option<bool>,
    loading: bool,
    error: Option<&str>,
    i18n: &I18n,
) {
    render_plan_viewer_with_document(
        frame,
        area,
        presentation,
        summary,
        markdown,
        autorun,
        loading,
        error,
        i18n,
        false,
        |text, _| markdown_lines(text),
    );
}

/// The application supplies its shared transcript Markdown renderer so inline
/// and fullscreen plans have identical formatting without a crate cycle.
#[allow(clippy::too_many_arguments)]
pub fn render_plan_viewer_with_document(
    frame: &mut Frame,
    area: Rect,
    presentation: &PlanViewerPresentation,
    summary: Option<&str>,
    markdown: Option<&str>,
    autorun: Option<bool>,
    loading: bool,
    error: Option<&str>,
    i18n: &I18n,
    external_activity: bool,
    render_document: impl Fn(&str, u16) -> Vec<Line<'static>>,
) {
    let title = format!(
        "{}{}",
        i18n.text(if external_activity {
            "external-agent-activity-title"
        } else {
            "plan-viewer-title"
        }),
        summary
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(" · {s}"))
            .unwrap_or_default()
    );
    let surface = render_framed_surface(
        frame,
        area,
        SurfaceMode::Route,
        &FramedSurfaceSpec {
            title: title.into(),
            target_width: area.width,
            target_height: area.height,
        },
    );
    let inner = surface.inner;
    if inner.is_empty() {
        return;
    }
    let autorun_label = match autorun {
        Some(true) => i18n.text("plan-viewer-autorun-on"),
        _ => i18n.text("plan-viewer-autorun-off"),
    };
    let refresh_label = i18n.text(if loading && markdown.is_none() {
        "plan-viewer-loading"
    } else {
        "plan-viewer-refresh"
    });
    let mut buttons = vec![(
        refresh_label.as_str(),
        agena_tui_components::pointer::key(KeyCode::Char('r')),
    )];
    if autorun.is_some() {
        buttons.push((
            autorun_label.as_str(),
            agena_tui_components::pointer::key(KeyCode::Char('a')),
        ));
    }
    if !external_activity {
        agena_tui_components::pointer::render_buttons(frame, Rect { height: 1, ..inner }, &buttons);
    }
    let header = u16::from(!external_activity);
    let body = Rect {
        y: inner.y.saturating_add(header),
        height: inner.height.saturating_sub(header + 1),
        ..inner
    };
    let footer = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    agena_tui_components::render_shortcut_footer(
        frame,
        footer,
        &i18n.text(if external_activity {
            "external-agent-activity-footer"
        } else {
            "plan-viewer-footer"
        }),
    );
    if body.is_empty() {
        return;
    }
    let mut content = presentation.content.borrow_mut();
    if let Some(markdown) = markdown.filter(|s| !s.trim().is_empty()) {
        if content
            .as_ref()
            .is_none_or(|(previous, width, _)| previous != markdown || *width != body.width)
        {
            *content = Some((
                markdown.to_owned(),
                body.width,
                render_document(markdown, body.width),
            ));
        }
    } else {
        *content = None;
    }
    let lines = if let Some(error) = error.filter(|s| !s.trim().is_empty()) {
        vec![Line::from(Span::styled(
            format!("✗ {error}"),
            Style::default().fg(danger_color()),
        ))]
    } else if let Some((_, _, lines)) = content.as_ref() {
        lines.clone()
    } else {
        vec![Line::from(Span::styled(
            i18n.text(if loading {
                "plan-viewer-loading"
            } else {
                "plan-viewer-empty"
            }),
            muted_style(),
        ))]
    };
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max_scroll = paragraph
        .line_count(body.width)
        .saturating_sub(usize::from(body.height))
        .min(usize::from(u16::MAX)) as u16;
    presentation.max_scroll.set(max_scroll);
    presentation
        .scroll
        .set(presentation.scroll.get().min(max_scroll));
    frame.render_widget(paragraph.scroll((presentation.scroll.get(), 0)), body);
}
