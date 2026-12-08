//! Display-only session-navigation picker presentation and semantic reducer.
//!
//! The App projects runtime sessions and messages into opaque rows, keeps the
//! key-to-concrete-effect map, and performs the actual session open or rewind
//! confirmation. This module owns the shared searchable navigation state used
//! by lineage, child-session, and rewind-message pickers.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
};

use crossterm::event::KeyEvent;
use ratatui::{Frame, layout::Rect};

use agena_tui_components::{
    Editor, SearchPicker, SearchPickerConfig, SearchPickerDialogSpec, SearchPickerInputResult,
    SearchPickerItem, SearchPickerNoCustom, render_search_picker_dialog,
};

use agena_tui::i18n::I18n;
use agena_tui_components::text::sanitize_terminal_text;

#[derive(Debug, Clone)]
/// A navigation item of a session.
pub struct SessionNavigationItem {
    pub key: String,
    pub label: String,
    pub detail: String,
    pub search_text: String,
}

impl SessionNavigationItem {
    /// Creates a new `SessionNavigationItem` with key, display text, detail, and search text.
    pub fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        detail: impl Into<String>,
        search_text: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            detail: detail.into(),
            search_text: search_text.into(),
        }
    }
}

impl SearchPickerItem for SessionNavigationItem {
    fn search_picker_key(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.key.as_str())
    }

    fn search_picker_label(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.label.as_str())
    }

    fn search_picker_detail(&self) -> Option<Cow<'_, str>> {
        (!self.detail.trim().is_empty()).then_some(Cow::Borrowed(self.detail.as_str()))
    }

    fn search_picker_search_text(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.search_text.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Navigation mode of a session.
pub enum SessionNavigationMode {
    Open,
    Rewind,
}

/// API-independent input used to construct the lineage navigation tree.
/// The App projects `SessionResource` into this scalar-only shape, then keeps
/// localized row text and the concrete open-session effect at its boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLineageNode {
    pub session_id: i64,
    pub parent_session_id: Option<i64>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Lineage relation of a session.
pub enum SessionLineageRelation {
    Ancestor,
    Current,
    Sibling,
    Child,
}

impl SessionLineageRelation {
    /// Returns the i18n message key describing this lineage relation.
    pub fn localization_key(self) -> &'static str {
        match self {
            Self::Ancestor => "session-tag-ancestor",
            Self::Current => "session-tag-current",
            Self::Sibling => "session-tag-sibling",
            Self::Child => "session-tag-child",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A lineage item of a session.
pub struct SessionLineageItem {
    pub session_id: i64,
    pub relation: SessionLineageRelation,
    pub depth: usize,
    pub is_leaf: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Summary of session lineage.
pub struct SessionLineageSummary {
    pub root_session_id: i64,
    pub depth: usize,
    pub side_branch_count: usize,
    pub descendant_count: usize,
}

/// Builds ordered `SessionLineageItem` entries relative to `current_session_id`.
pub fn build_lineage_items(
    nodes: &[SessionLineageNode],
    current_session_id: i64,
) -> Vec<SessionLineageItem> {
    let by_id = nodes
        .iter()
        .copied()
        .map(|node| (node.session_id, node))
        .collect::<BTreeMap<_, _>>();
    if !by_id.contains_key(&current_session_id) {
        return Vec::new();
    }
    let mut chain = Vec::new();
    let mut current = Some(current_session_id);
    let mut seen = HashSet::new();
    while let Some(session_id) = current {
        if !seen.insert(session_id) {
            break;
        }
        let Some(node) = by_id.get(&session_id) else {
            break;
        };
        chain.push(session_id);
        current = node
            .parent_session_id
            .filter(|parent| by_id.contains_key(parent));
    }
    chain.reverse();
    let Some(root_session_id) = chain.first().copied() else {
        return Vec::new();
    };
    let chain_ids = chain.into_iter().collect::<HashSet<_>>();
    let mut children = BTreeMap::<Option<i64>, Vec<i64>>::new();
    for node in nodes {
        children
            .entry(
                node.parent_session_id
                    .filter(|parent| by_id.contains_key(parent)),
            )
            .or_default()
            .push(node.session_id);
    }
    for child_ids in children.values_mut() {
        child_ids.sort_by(|left, right| {
            chain_ids
                .contains(right)
                .cmp(&chain_ids.contains(left))
                .then_with(|| {
                    by_id[right]
                        .updated_at_ms
                        .cmp(&by_id[left].updated_at_ms)
                        .then_with(|| right.cmp(left))
                })
        });
    }
    let mut items = Vec::new();
    append_lineage_items(
        root_session_id,
        0,
        false,
        current_session_id,
        &chain_ids,
        &children,
        &mut HashSet::new(),
        &mut items,
    );
    items
}

fn append_lineage_items(
    session_id: i64,
    depth: usize,
    under_current: bool,
    current_session_id: i64,
    chain_ids: &HashSet<i64>,
    children: &BTreeMap<Option<i64>, Vec<i64>>,
    visited: &mut HashSet<i64>,
    items: &mut Vec<SessionLineageItem>,
) {
    if !visited.insert(session_id) {
        return;
    }
    let child_ids = children.get(&Some(session_id)).cloned().unwrap_or_default();
    let relation = if session_id == current_session_id {
        SessionLineageRelation::Current
    } else if chain_ids.contains(&session_id) {
        SessionLineageRelation::Ancestor
    } else if under_current {
        SessionLineageRelation::Child
    } else {
        SessionLineageRelation::Sibling
    };
    items.push(SessionLineageItem {
        session_id,
        relation,
        depth,
        is_leaf: child_ids.is_empty(),
    });
    for child_id in child_ids {
        append_lineage_items(
            child_id,
            depth.saturating_add(1),
            under_current || session_id == current_session_id,
            current_session_id,
            chain_ids,
            children,
            visited,
            items,
        );
    }
}

/// Computes a `SessionLineageSummary` from ordered lineage items.
pub fn summarize_lineage_items(items: &[SessionLineageItem]) -> Option<SessionLineageSummary> {
    let root_session_id = items.first()?.session_id;
    let current = items
        .iter()
        .find(|item| item.relation == SessionLineageRelation::Current)?;
    Some(SessionLineageSummary {
        root_session_id,
        depth: current.depth,
        side_branch_count: items
            .iter()
            .filter(|item| item.relation == SessionLineageRelation::Sibling)
            .count(),
        descendant_count: items
            .iter()
            .filter(|item| item.relation == SessionLineageRelation::Child)
            .count(),
    })
}

/// Search picker overlay type specialized for session navigation items.
pub type SessionNavigationPresentation =
    SearchPicker<SessionNavigationItem, SearchPickerNoCustom, SessionNavigationMode, Editor>;

/// Constructs a configured `SessionNavigationPresentation` picker overlay.
pub fn new_presentation(
    title: String,
    prompt: String,
    footer: String,
    empty_message: String,
    mode: SessionNavigationMode,
) -> SessionNavigationPresentation {
    SessionNavigationPresentation::new(
        title,
        prompt,
        footer,
        empty_message,
        Editor::default(),
        SearchPickerConfig::searchable(),
        None,
        mode,
    )
}

#[derive(Debug, Clone)]
/// Action of session navigation.
pub enum SessionNavigationAction {
    Accept,
    Input(KeyEvent),
    Paste(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Effect of session navigation.
pub enum SessionNavigationEffect {
    Close,
    Open { key: String },
    Rewind { key: String },
    KeepOpen,
}

/// Applies a `SessionNavigationAction` to the navigation picker and returns the resulting effect.
pub fn reduce(
    presentation: &mut SessionNavigationPresentation,
    action: SessionNavigationAction,
) -> SessionNavigationEffect {
    match action {
        SessionNavigationAction::Accept => {
            let Some(item) = presentation.selected_item() else {
                return SessionNavigationEffect::KeepOpen;
            };
            match presentation.meta {
                SessionNavigationMode::Open => SessionNavigationEffect::Open {
                    key: item.key.clone(),
                },
                SessionNavigationMode::Rewind => SessionNavigationEffect::Rewind {
                    key: item.key.clone(),
                },
            }
        }
        SessionNavigationAction::Input(key) => match presentation.handle_input_key(key) {
            SearchPickerInputResult::Close => SessionNavigationEffect::Close,
            SearchPickerInputResult::Navigated | SearchPickerInputResult::Edited { .. } => {
                SessionNavigationEffect::KeepOpen
            }
        },
        SessionNavigationAction::Paste(text) => {
            presentation.input.insert_str(text.as_str());
            presentation.refresh_results();
            SessionNavigationEffect::KeepOpen
        }
    }
}

/// Renders session navigation from TUI-owned rows/state. The App maps an
/// opaque selection to opening or rewinding a concrete session/message.
pub fn render_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &SessionNavigationPresentation,
    i18n: &I18n,
) {
    let spec = SearchPickerDialogSpec::new(
        i18n.text("overlay-picker-loading").into(),
        i18n.text("overlay-attach-matches").into(),
    )
    .with_text(i18n);
    render_search_picker_dialog(frame, area, dialog, &spec, sanitize_terminal_text);
}
