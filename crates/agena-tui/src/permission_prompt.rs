//! Presentation state and input reducer for an interactive permission prompt.
//!
//! The application owns the permission request, Domain reply values, rule
//! editor, and Runtime submission. This module owns only the prompt's pages,
//! selected choice, and keyboard/navigation policy.

use agena_tui_components::text::sanitize_terminal_text as sanitize_display_text;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::cell::Cell;

use agena_tui_components::{
    FramedSurfaceSpec, ListPanelSpec, SelectionCursor, SurfaceMode, render_framed_surface,
    render_list_panel,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{ListItem, Paragraph, Wrap},
};

use crate::i18n::I18n;
use crate::keymap::{KeyAction, KeyContext, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Decision of a permission prompt.
pub enum PermissionPromptDecision {
    Allow,
    Deny,
}

/// Tone selected by the App's one-way Domain-to-display projection. The TUI
/// translates it into terminal styling without receiving a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPromptLineTone {
    Normal,
    Muted,
    Strong,
}

/// A terminal-safe display row for the permission prompt. It deliberately
/// carries no Domain action, reply, policy, or persistence value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPromptLine {
    pub text: String,
    pub tone: PermissionPromptLineTone,
    /// Optional Markdown source rendered in place of `text`. Code fences,
    /// inline code, and headings get terminal styling (monospace / bold).
    pub markdown: Option<String>,
}

impl PermissionPromptLine {
    /// Creates a `PermissionPromptLine` with normal emphasis.
    pub fn normal(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PermissionPromptLineTone::Normal,
            markdown: None,
        }
    }

    /// Creates a `PermissionPromptLine` with muted emphasis.
    pub fn muted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PermissionPromptLineTone::Muted,
            markdown: None,
        }
    }

    /// Creates a `PermissionPromptLine` with strong emphasis.
    pub fn strong(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PermissionPromptLineTone::Strong,
            markdown: None,
        }
    }

    /// A row rendered from Markdown source (e.g. a shell command in a code
    /// fence). The tone only applies when `markdown` is absent.
    pub fn markdown(markdown: impl Into<String>) -> Self {
        Self {
            text: String::new(),
            tone: PermissionPromptLineTone::Normal,
            markdown: Some(markdown.into()),
        }
    }
}

/// Opaque read-only content supplied by the App once when it receives a
/// Domain permission request. The TUI owns page selection and rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionPromptContent {
    pub overview: Vec<PermissionPromptLine>,
    pub details: Vec<PermissionPromptLine>,
}

/// Live async state for the "auto-approve" choice. `PermissionPromptContent`
/// stays immutable; this state is rendered as an overlay on the choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionPromptAutoApproveStatus {
    /// The classifier request is in flight; the choice is disabled.
    Requesting,
    /// The classifier request failed; `reason` is shown below the choices.
    Failed(String),
}

/// Returns the localized status label for a `PermissionPromptDecision`.
pub fn decision_label(i18n: &I18n, decision: PermissionPromptDecision) -> String {
    i18n.text(match decision {
        PermissionPromptDecision::Allow => "value-allow",
        PermissionPromptDecision::Deny => "value-deny",
    })
}

/// Returns the localized choice label for a `PermissionPromptDecision`.
pub fn choice_decision_label(i18n: &I18n, decision: PermissionPromptDecision) -> String {
    i18n.text(match decision {
        PermissionPromptDecision::Allow => "overlay-permission-choice-allow",
        PermissionPromptDecision::Deny => "overlay-permission-choice-deny",
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Return value of the permission prompt details view.
pub enum PermissionPromptDetailsReturn {
    Action,
    Scope(PermissionPromptDecision),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Page of the permission prompt.
pub enum PermissionPromptPage {
    Action,
    Scope(PermissionPromptDecision),
    Details(PermissionPromptDetailsReturn),
}

impl PermissionPromptPage {
    /// Returns the number of selectable choices on this permission prompt page.
    pub fn choice_count(self) -> usize {
        match self {
            Self::Action => 5,
            Self::Scope(_) => 5,
            Self::Details(_) => 0,
        }
    }

    /// Returns `true` if this page is the expanded details view.
    pub fn is_details(self) -> bool {
        matches!(self, Self::Details(_))
    }
}

/// Returns the localized dialog title for the active permission prompt page.
pub fn title(i18n: &I18n, page: PermissionPromptPage) -> String {
    let base = i18n.text("overlay-permission-title");
    match page {
        PermissionPromptPage::Action => base,
        PermissionPromptPage::Scope(decision) => {
            format!("{base} · {}", decision_label(i18n, decision))
        }
        PermissionPromptPage::Details(_) => {
            format!("{base} · {}", i18n.text("overlay-permission-details-title"))
        }
    }
}

/// Returns the localized footer shortcut hint for the active permission prompt page.
pub fn footer(i18n: &I18n, page: PermissionPromptPage) -> String {
    i18n.text(match page {
        PermissionPromptPage::Action => "overlay-permission-footer-action",
        PermissionPromptPage::Scope(_) => "overlay-permission-footer-scope",
        PermissionPromptPage::Details(_) => "overlay-permission-footer-details",
    })
}

#[derive(Debug, Clone)]
/// Presentation state of a permission prompt.
pub struct PermissionPromptPresentation {
    content: PermissionPromptContent,
    page: PermissionPromptPage,
    selection: SelectionCursor,
    scroll: Cell<u16>,
    max_scroll: Cell<u16>,
}

impl PermissionPromptPresentation {
    /// Creates a new `PermissionPromptPresentation` starting on the action page.
    pub fn new(content: PermissionPromptContent) -> Self {
        Self {
            content,
            page: PermissionPromptPage::Action,
            selection: SelectionCursor::default(),
            scroll: Cell::new(0),
            max_scroll: Cell::new(0),
        }
    }

    /// Returns the immutable `PermissionPromptContent` for this prompt.
    pub fn content(&self) -> &PermissionPromptContent {
        &self.content
    }

    /// Returns the summary or detail lines corresponding to the current page.
    pub fn active_content(&self) -> &[PermissionPromptLine] {
        if self.page.is_details() {
            self.content.details.as_slice()
        } else {
            self.content.overview.as_slice()
        }
    }

    /// Returns the currently displayed `PermissionPromptPage`.
    pub fn page(&self) -> PermissionPromptPage {
        self.page
    }

    /// Returns the index of the currently highlighted choice.
    pub fn selected(&self) -> usize {
        self.selection.selected
    }

    /// Scrolls the permission prompt body vertically by `delta` lines.
    pub fn scroll_by(&self, delta: i16) {
        self.scroll.set(
            self.scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.max_scroll.get()),
        );
    }

    /// Transitions the prompt to the scope selection page for `decision`.
    pub fn open_scope(&mut self, decision: PermissionPromptDecision) {
        self.scroll.set(0);
        self.page = PermissionPromptPage::Scope(decision);
        self.selection.selected = 0;
    }

    /// Opens the details page if not already open, returning `true` on transition.
    pub fn open_details(&mut self) -> bool {
        self.scroll.set(0);
        self.page = match self.page {
            PermissionPromptPage::Action => {
                PermissionPromptPage::Details(PermissionPromptDetailsReturn::Action)
            }
            PermissionPromptPage::Scope(decision) => {
                PermissionPromptPage::Details(PermissionPromptDetailsReturn::Scope(decision))
            }
            PermissionPromptPage::Details(_) => return false,
        };
        self.selection.selected = 0;
        true
    }

    fn back(&mut self) -> PermissionPromptEffect {
        self.scroll.set(0);
        match self.page {
            PermissionPromptPage::Action => PermissionPromptEffect::Close,
            PermissionPromptPage::Scope(_) => {
                self.page = PermissionPromptPage::Action;
                self.selection.selected = 0;
                PermissionPromptEffect::KeepOpen
            }
            PermissionPromptPage::Details(return_to) => {
                self.page = match return_to {
                    PermissionPromptDetailsReturn::Action => PermissionPromptPage::Action,
                    PermissionPromptDetailsReturn::Scope(decision) => {
                        PermissionPromptPage::Scope(decision)
                    }
                };
                PermissionPromptEffect::KeepOpen
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Effect produced by a permission prompt.
pub enum PermissionPromptEffect {
    KeepOpen,
    Close,
    Activate {
        page: PermissionPromptPage,
        selected: usize,
    },
}

/// Handles a key event on the permission prompt and returns the resulting effect.
pub fn handle_key(
    presentation: &mut PermissionPromptPresentation,
    key: KeyEvent,
) -> PermissionPromptEffect {
    if key.modifiers == KeyModifiers::NONE {
        let direction = match key.code {
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k' | 'h') => Some(-1),
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j' | 'l') => Some(1),
            _ => None,
        };
        let delta = match key.code {
            KeyCode::PageUp => Some(-10),
            KeyCode::PageDown => Some(10),
            _ if presentation.page.is_details() => direction,
            _ => None,
        };
        if let Some(delta) = delta {
            presentation.scroll_by(delta);
            return PermissionPromptEffect::KeepOpen;
        }
        if let Some(delta) = direction {
            presentation.selection.selected = presentation
                .selection
                .selected
                .saturating_add_signed(isize::from(delta))
                .min(presentation.page.choice_count().saturating_sub(1));
            return PermissionPromptEffect::KeepOpen;
        }
    }
    match resolve(KeyContext::PermissionPrompt, key) {
        Some(KeyAction::Back) => presentation.back(),
        Some(KeyAction::MoveUp) if !presentation.page.is_details() => {
            presentation
                .selection
                .move_by(presentation.page.choice_count(), -1);
            PermissionPromptEffect::KeepOpen
        }
        Some(KeyAction::MoveDown) if !presentation.page.is_details() => {
            presentation
                .selection
                .move_by(presentation.page.choice_count(), 1);
            PermissionPromptEffect::KeepOpen
        }
        Some(KeyAction::Activate) if !presentation.page.is_details() => {
            PermissionPromptEffect::Activate {
                page: presentation.page,
                selected: presentation.selection.selected,
            }
        }
        _ => PermissionPromptEffect::KeepOpen,
    }
}

/// Renders the entire permission prompt from opaque display-only content.
/// The App retains the Domain request, reply validation, rule-editor routing,
/// and Runtime submission effect. `auto_approve` carries the live async status
/// of the "auto-approve" choice (in-flight or failed).
pub fn render_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    presentation: &PermissionPromptPresentation,
    auto_approve: Option<&PermissionPromptAutoApproveStatus>,
    i18n: &I18n,
) {
    use agena_tui_components::pointer::{self, PointerAction};
    let page = presentation.page();
    let mut lines = content_lines(presentation.active_content());
    if let Some(PermissionPromptAutoApproveStatus::Failed(reason)) = auto_approve {
        lines.push(Line::from(Span::styled(
            sanitize_display_text(reason),
            Style::default().fg(agena_tui_components::theme::danger_color()),
        )));
    }
    let body = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
    let choice_height = if page.is_details() {
        0
    } else {
        page.choice_count() as u16 + 2
    };
    let width = SurfaceMode::Overlay
        .content_width(area, 108)
        .saturating_sub(2);
    let content_height = body.line_count(width.max(1));
    let surface = render_framed_surface(
        frame,
        area,
        SurfaceMode::Overlay,
        &FramedSurfaceSpec {
            title: title(i18n, page).into(),
            target_width: 108,
            target_height: (content_height.min(24) as u16)
                .saturating_add(choice_height + 3)
                .max(12),
        },
    );
    let rows = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(choice_height),
        Constraint::Length(1),
    ])
    .split(surface.inner);
    let max_scroll = body
        .line_count(rows[0].width.max(1))
        .saturating_sub(usize::from(rows[0].height))
        .min(usize::from(u16::MAX)) as u16;
    presentation.max_scroll.set(max_scroll);
    presentation
        .scroll
        .set(presentation.scroll.get().min(max_scroll));
    frame.render_widget(body.scroll((presentation.scroll.get(), 0)), rows[0]);
    pointer::register(
        rows[0],
        None,
        Some((
            PointerAction::Named("permission-scroll-up"),
            PointerAction::Named("permission-scroll-down"),
        )),
    );
    if !page.is_details() {
        let choices = choice_labels(i18n, page, auto_approve)
            .into_iter()
            .map(ListItem::new)
            .collect::<Vec<_>>();
        let heading = i18n.text(if matches!(page, PermissionPromptPage::Action) {
            "overlay-permission-decision-heading"
        } else {
            "overlay-permission-scope-heading"
        });
        render_list_panel(
            frame,
            rows[1],
            &ListPanelSpec::new(
                Some(heading.into()),
                &choices,
                Some(presentation.selected()),
                agena_tui_components::theme::selection_style(),
                "› ".into(),
            ),
        );
    }
    agena_tui_components::render_shortcut_footer(frame, rows[2], &footer(i18n, page));
}

fn content_lines(content: &[PermissionPromptLine]) -> Vec<Line<'static>> {
    let mut lines = Vec::with_capacity(content.len());
    for line in content {
        if let Some(markdown) = line.markdown.as_deref() {
            lines.extend(crate::user_input::markdown_lines(markdown));
            continue;
        }
        lines.push(Line::from(Span::styled(
            sanitize_display_text(line.text.as_str()),
            match line.tone {
                PermissionPromptLineTone::Normal => Style::default(),
                PermissionPromptLineTone::Muted => {
                    Style::default().fg(agena_tui_components::theme::muted_color())
                }
                PermissionPromptLineTone::Strong => Style::default().add_modifier(Modifier::BOLD),
            },
        )));
    }
    lines
}

fn choice_labels(
    i18n: &I18n,
    page: PermissionPromptPage,
    auto_approve: Option<&PermissionPromptAutoApproveStatus>,
) -> Vec<String> {
    match page {
        PermissionPromptPage::Action => {
            let mut labels = vec![
                choice_decision_label(i18n, PermissionPromptDecision::Allow),
                choice_decision_label(i18n, PermissionPromptDecision::Deny),
                i18n.text("overlay-permission-choice-edit-rule"),
            ];
            let auto_approve_label = match auto_approve {
                Some(PermissionPromptAutoApproveStatus::Requesting) => {
                    i18n.text("overlay-permission-choice-auto-approve-busy")
                }
                _ => i18n.text("overlay-permission-choice-auto-approve"),
            };
            labels.push(auto_approve_label);
            labels.push(i18n.text("overlay-permission-details-title"));
            labels
        }
        PermissionPromptPage::Scope(_) => vec![
            i18n.text("overlay-permission-choice-once"),
            i18n.text("overlay-permission-choice-session"),
            i18n.text("overlay-permission-choice-workspace"),
            i18n.text("overlay-permission-choice-global"),
            i18n.text("overlay-permission-details-title"),
        ],
        PermissionPromptPage::Details(_) => Vec::new(),
    }
}
