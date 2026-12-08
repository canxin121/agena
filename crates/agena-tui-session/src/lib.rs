//! # agena-tui-session
//!
//! Session presentation state and runtime-neutral session control contracts for
//! the Agena terminal UI.
//!
//! ## Architecture Position
//!
//! This crate sits between the shared TUI primitives ([`agena_tui`](../agena_tui/index.html)
//! and [`agena_tui_components`](../agena_tui_components/index.html)) and the full TUI
//! application ([`agena_tui_app`](../agena_tui_app/index.html)). It owns transport-neutral
//! session view models—the session hub, list, lineage navigation, and search overlays—as
//! well as `SessionController` for tracking active session state from `SessionEvent`
//! streams without coupling to client transport details in [`agena_client`](../agena_client/index.html).
//!
//! ## Module Index
//!
//! - `session_helpers`: Status label formatters, user-input answer helpers, and case-insensitive search utilities.
//! - `session_hub`: Multi-pane session hub presentation, pagination targets, selection, and hit-testing.
//! - `session_list`: Filterable session list state, view modes, and action/effect reducers.
//! - `session_navigation`: Session lineage tree construction, summaries, and navigation picker overlays.
//! - `session_search`: Scoped session search presentation and search picker overlay state.
//! - `session_view`: Session list view mode definitions.
//!
//! ## Related Crates
//!
//! - [agena_docs](../agena_docs/index.html) — Workspace architecture and documentation index.
//! - [agena_tui](../agena_tui/index.html) — Core terminal presentation primitives and keymap.
//! - [agena_tui_components](../agena_tui_components/index.html) — Reusable ratatui widgets and overlays.
//! - [agena_tui_transcript](../agena_tui_transcript/index.html) — Transcript rendering and viewport state.
//! - [agena_tui_plugin_workbench](../agena_tui_plugin_workbench/index.html) — Plugin workbench presentation state.
//! - [agena_tui_app](../agena_tui_app/index.html) — Top-level TUI application shell and event loop.
//! - [agena_client](../agena_client/index.html) — Runtime client transport and RPC bindings.

mod session_chrome;
/// Formatting helpers for model labels, user-input answers, and case-insensitive search.
pub mod session_helpers;
/// Session hub presentation model, directory/section pagination, and hit-testing.
pub mod session_hub;
/// Filterable session list presentation, actions, and effects.
pub mod session_list;
/// Session lineage tree projection and navigation picker presentation.
pub mod session_navigation;
/// Scoped session search presentation and search overlay state.
pub mod session_search;
/// Session list view mode definitions.
pub mod session_view;

pub use session_hub::{
    SessionHubItem, SessionHubPresentation, SessionHubSection, SessionHubSectionKind,
};
pub use session_list::{
    SessionListAction, SessionListEffect, SessionListItem, SessionListPresentation, SessionListView,
};
pub use session_navigation::{
    SessionLineageItem, SessionLineageNode, SessionLineageRelation, SessionLineageSummary,
    SessionNavigationAction, SessionNavigationEffect, SessionNavigationItem, SessionNavigationMode,
    SessionNavigationPresentation,
};
pub use session_search::{SessionSearchEffect, SessionSearchItem, SessionSearchPresentation};
pub use session_view::SessionViewMode;

#[derive(Debug, Clone, PartialEq, Eq)]
/// A page of session items.
pub struct SessionPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Summary of a session.
pub struct SessionSummary {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub title: String,
    pub updated_at_millis: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A message in the session view.
pub struct SessionMessage {
    pub id: i64,
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Event emitted by the session controller.
pub enum SessionEvent {
    SessionsLoaded(SessionPage<SessionSummary>),
    SessionCreated(SessionSummary),
    MessagesLoaded {
        session_id: i64,
        page: SessionPage<SessionMessage>,
    },
    SessionRefreshed {
        session_id: i64,
        sequence: Option<i64>,
    },
    SessionEventArrived {
        session_id: i64,
        event: SessionLiveEvent,
    },
    RunCancelled {
        session_id: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Live event of a session.
pub enum SessionLiveEvent {
    UserMessageAppended { message_id: i64 },
    MessagePartChanged { message_id: i64, part_id: i64 },
    AssistantMessageFinished,
    RefreshRequested,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
/// Controller bridging the session view to the runtime.
pub struct SessionController {
    pub current_session_id: Option<i64>,
    pub active: bool,
    pub sequence: Option<i64>,
}

impl SessionController {
    /// Updates the controller state from an incoming `SessionEvent`.
    pub fn apply(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::SessionsLoaded(_) => {}
            SessionEvent::SessionCreated(session) => {
                self.current_session_id = Some(session.id);
                self.active = true;
                self.sequence = None;
            }
            SessionEvent::MessagesLoaded { session_id, .. }
            | SessionEvent::SessionRefreshed { session_id, .. }
            | SessionEvent::SessionEventArrived { session_id, .. }
            | SessionEvent::RunCancelled { session_id } => {
                self.current_session_id = Some(*session_id);
                if let SessionEvent::SessionRefreshed { sequence, .. } = event {
                    self.sequence = *sequence;
                }
                if matches!(event, SessionEvent::RunCancelled { .. }) {
                    self.active = false;
                }
            }
        }
    }
}
