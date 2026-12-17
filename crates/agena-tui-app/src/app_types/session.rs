use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use super::{
    ComposerDraft, I18n, MathRenderContext, ModelRef, RenderedTranscript, SessionExecutionResource,
    SessionLoadScope, TranscriptDetailDefaults, TranscriptInteraction, TranscriptNodeKey,
    TranscriptTextPosition, TranscriptViewport,
};
pub(crate) use agena_tui_session::session_hub::{
    SessionHubItem, SessionHubPresentation, SessionHubSection, SessionHubSectionKind,
};
pub(crate) use agena_tui_session::session_search::{SessionSearchItem, SessionSearchOverlay};

/// App-owned concrete effect map for the TUI-owned generic selection picker.
/// The TUI sees only opaque display keys; configuration/session effects remain
/// App-owned and are selected through this map.
#[derive(Debug, Clone)]
pub(crate) struct SelectionPickerOverlay {
    pub(crate) presentation: agena_tui::selection_picker::SelectionPickerPresentation,
    pub(crate) query: SelectionPickerQuery,
    pub(crate) actions: BTreeMap<String, SelectionPickerCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectionPickerQuery {
    Providers(ProviderPickerPurpose),
}

#[derive(Debug, Clone)]
pub(crate) enum SelectionPickerCommand {
    ProviderCreate,
    Provider { provider_id: String },
}

/// App-owned concrete effect map for the TUI-owned command-palette
/// presentation. Rows and search behavior stay in `agena_tui`; only command
/// execution payloads remain here.
#[derive(Debug, Clone)]
pub(crate) struct CommandPaletteOverlay {
    pub(crate) presentation: agena_tui::command_palette::CommandPalettePresentation,
    pub(crate) actions: BTreeMap<String, CommandPaletteCommand>,
}

#[derive(Debug, Clone)]
pub(crate) enum CommandPaletteCommand {
    /// A built-in this client runs locally. Boxed because the declaration
    /// (docs, input contract) dwarfs the plugin variant.
    BuiltIn(Box<crate::commands::ClientCommand>),
    Plugin(Box<agena_plugin_sdk::inspection::CommandCatalogItem>),
    NativeAgentBrowser,
    NativeAgentManagement {
        session_id: i64,
    },
    NativeAgentAuth {
        session_id: i64,
    },
    ExternalAgentActivity {
        session_id: i64,
    },
    ExternalAgentWork {
        session_id: i64,
    },
    ExternalAgentSuggestion {
        session_id: i64,
        suggestion: agena_domain::ExternalAgentSuggestion,
    },
    External {
        session_id: i64,
        command: agena_domain::ExternalAgentCommand,
    },
}

/// App-owned concrete effect map for the TUI-owned session-navigation
/// presentation. Runtime resources are projected into opaque TUI rows; the
/// map remains here because opening a session and confirming a rewind are
/// concrete application effects.
#[derive(Debug, Clone)]
pub(crate) struct SessionNavigationOverlay {
    pub(crate) presentation: agena_tui_session::session_navigation::SessionNavigationPresentation,
    pub(crate) query: SessionNavigationQuery,
    pub(crate) actions: BTreeMap<String, SessionNavigationCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionNavigationQuery {
    Lineage { session_id: i64 },
    RewindMessages { session_id: i64 },
    ChildSessions { parent_session_id: i64 },
}

#[derive(Debug, Clone)]
pub(crate) enum SessionNavigationCommand {
    OpenSession {
        session_id: i64,
    },
    Rewind {
        session_id: i64,
        at_message_id: i64,
        message_document: agena_domain::ComposerDocument,
        target: String,
    },
}

/// A completed user message offered as a rewind target. The marker part id
/// is the same message identity accepted by the server.
#[derive(Debug, Clone)]
pub(crate) struct RewindTarget {
    pub(crate) at_message_id: i64,
    pub(crate) sequence: i64,
    pub(crate) message_document: agena_domain::ComposerDocument,
    pub(crate) created_at_ms: i64,
}

impl RewindTarget {
    pub(crate) fn from_run(
        marker: &agena_api::part::PartResource,
        sequence: i64,
        document: agena_domain::ComposerDocument,
    ) -> Self {
        Self {
            at_message_id: marker.part_id,
            sequence,
            message_document: document,
            created_at_ms: marker.created_at_ms,
        }
    }
}

pub(crate) use agena_tui::model_chooser::{
    SessionModelChoiceItem, SessionModelChooserOverlay, SessionModelChooserPurpose,
    SessionModelIdentity,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderPickerPurpose {
    Configure,
}

#[derive(Debug, Clone)]
pub(crate) struct CurrentLineageState {
    pub(crate) session_id: i64,
    pub(crate) summary: agena_tui_session::session_navigation::SessionLineageSummary,
}

pub(crate) use agena_notification::{
    NotificationScope as NoticeScope, NotificationSeverity as NoticeSeverity, NotificationSurface,
};

/// Runtime query lifecycle for the TUI-owned session-list presentation.
///
/// Session rows, hierarchy, filtering, and selection live in
/// `agena_tui_session::session_list::SessionListPresentation`; this App state only
/// tracks an in-flight concrete Runtime request.
#[derive(Default)]
pub(crate) struct SessionListLoadState {
    pub(crate) refresh_queued: bool,
    pub(crate) pending_scope: Option<SessionLoadScope>,
    pub(crate) loading: bool,
    /// When the current session-list request was issued. A request whose
    /// response is lost would otherwise leave `loading` set forever, and
    /// `request_sessions` coalesces every later request while it is set —
    /// freezing the session list at stale rows. The stall timer recovers it.
    pub(crate) requested_at: Option<Instant>,
    pub(crate) initialized: bool,
}

impl SessionListLoadState {
    /// Clear an in-flight session-list request that has exceeded `timeout` so
    /// the next `request_sessions` can proceed. Returns true when recovered.
    pub(crate) fn recover_stalled_request(&mut self, timeout: Duration) -> bool {
        if self.loading
            && self
                .requested_at
                .is_some_and(|requested_at| requested_at.elapsed() >= timeout)
        {
            self.loading = false;
            self.refresh_queued = true;
            self.pending_scope = None;
            self.requested_at = None;
            return true;
        }
        false
    }
}

/// Composer recovery belongs to the session submit lifecycle rather than the
/// transcript presentation state.
#[derive(Default)]
pub(crate) struct SessionComposerState {
    pub(crate) pending_restore_draft: Option<ComposerDraft>,
    pub(crate) pending_submit: Option<PendingComposerSubmit>,
}

/// A composer send that is still waiting for its attachment parts. One
/// send is one request, so the deferred action carries no queueing mode.
#[derive(Clone, Copy)]
pub(crate) enum PendingComposerSubmit {
    Send,
    Steer,
}

/// Semantic viewport anchor used to preserve the user's exact reading position
/// (`screen_row`) across render-cache rebuilds, history prepends, fold
/// expansions, async tool/content loads, and terminal width resizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewportAnchor {
    pub(crate) node_key: TranscriptNodeKey,
    pub(crate) line_offset_in_node: usize,
    pub(crate) screen_row: usize,
    pub(crate) fallback_entry_id: Option<i64>,
}

/// Deferred cross-page navigation target resolved directly during the next
/// render rebuild after older history is prepended, so the viewport and cursor
/// land on the newly loaded message at a deterministic screen row in a single
/// frame with zero intermediate jump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingNavTarget {
    pub(crate) user_message_ordinal: Option<u64>,
    pub(crate) previous_before_entry_id: Option<agena_tui_transcript::TranscriptEntryId>,
    pub(crate) screen_row: usize,
}

/// Pending page buffer for a `zR` (`expand_all`) fold fetch so multi-page
/// server responses are merged and committed once instead of causing a layout
/// jump on every 50-part page.
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingFoldExpandAll {
    pub(crate) anchor_part_id: i64,
    pub(crate) parts: Vec<agena_api::part::PartResource>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) has_more: bool,
}

pub(crate) struct TranscriptState {
    pub(crate) inline_reads: BTreeMap<String, crate::app_inline_ui::InlineUiRead>,
    pub(crate) inline_pointer: Option<crate::app_inline_ui::native::InlinePointer>,
    pub(crate) i18n: I18n,
    pub(crate) math_render_context: MathRenderContext,
    pub(crate) session_id: Option<i64>,
    pub(crate) session_title: String,
    /// Bot that owns the open conversation, when any. It arrives on the
    /// session resource, so the Bot chrome never depends on a separate
    /// registry↔session mapping that could disagree.
    pub(crate) owner_bot_id: Option<uuid::Uuid>,
    /// The session's canonical part transcript (ordered parts, including
    /// `run` markers), mirroring `SessionExecutionResource.parts`.
    pub(crate) parts: Vec<agena_api::part::PartResource>,
    pub(crate) refreshing: bool,
    pub(crate) reconcile_loaded_parts: bool,
    pub(crate) removed_part_ids: BTreeSet<i64>,
    pub(crate) state_loading: bool,
    /// When the current session refresh was issued; `None` while idle. A
    /// refresh whose response never arrives leaves `refreshing` set and
    /// blocks every later refresh, freezing the transcript at a stale
    /// snapshot. `recover_stalled_requests` clears the wedge.
    pub(crate) refresh_in_flight_since: Option<Instant>,
    /// When the current session-state load was issued. Same recovery
    /// contract as `refresh_in_flight_since`.
    pub(crate) state_load_in_flight_since: Option<Instant>,
    /// Cursor for the next older transcript page. The initial session load
    /// owns only the newest bounded page; older pages are fetched on demand
    /// when the user reaches the top of the viewport.
    pub(crate) transcript_next_cursor: Option<String>,
    pub(crate) transcript_has_more: bool,
    pub(crate) transcript_older_loading: bool,
    pub(crate) transcript_older_error: Option<String>,
    pub(crate) transcript_older_in_flight_since: Option<Instant>,
    /// Once an older page has been prepended, subsequent recent snapshots must
    /// update only their newest window so they do not discard loaded history.
    pub(crate) transcript_older_pages_loaded: bool,
    pub(crate) transcript_folds: Vec<agena_tui_transcript::TranscriptFold>,
    /// Parts explicitly revealed from a folded reply, including its already
    /// visible tail and run markers. Bounded recent snapshots must retain them.
    pub(crate) transcript_revealed_part_ids: BTreeSet<i64>,
    pub(crate) transcript_fold_loads: BTreeMap<(i64, i64), Instant>,
    pub(crate) transcript_fold_errors: BTreeMap<i64, String>,
    pub(crate) pending_fold_expand_all: BTreeMap<i64, PendingFoldExpandAll>,
    /// One request per detail, tied to both the request and tool state.
    pub(crate) tool_detail_loads:
        BTreeMap<(i64, agena_api::live::ToolDetailSection), (Instant, (String, i64, i64))>,
    pub(crate) tool_detail_tasks:
        BTreeMap<(i64, agena_api::live::ToolDetailSection), tokio::task::AbortHandle>,
    /// Observed content retained for loaded parts. Visibility pauses its
    /// subscription without discarding displayed cells or replay cursors.
    pub(crate) content_reads:
        BTreeMap<agena_domain::ContentId, crate::app_session_events::content_reads::ContentRead>,
    /// Freshness is separate from the displayed value: live patches retain
    /// rendered details while a replacement is being fetched.
    pub(crate) tool_detail_pending: BTreeSet<(i64, agena_api::live::ToolDetailSection)>,
    pub(crate) tool_detail_allowed_at: BTreeMap<(i64, agena_api::live::ToolDetailSection), Instant>,
    pub(crate) tool_detail_failures: BTreeMap<(i64, agena_api::live::ToolDetailSection), u32>,
    pub(crate) transcript_fold_seen_cursors: BTreeMap<i64, BTreeSet<String>>,
    pub(crate) refresh_failures: u32,
    pub(crate) last_history_load_at: Option<Instant>,
    pub(crate) viewport: TranscriptViewport,
    pub(crate) pending_viewport_anchor: Option<ViewportAnchor>,
    pub(crate) pending_nav_target: Option<PendingNavTarget>,
    pub(crate) interaction: TranscriptInteraction,
    pub(crate) search_query: String,
    pub(crate) search_match_index: Option<usize>,
    /// Vim-style jump list for `Ctrl+O`/`Ctrl+I`. Each entry records where a
    /// large navigation jump started so the user can return to it.
    pub(crate) jump_history: Vec<TranscriptTextPosition>,
    /// Index of the current position inside [`Self::jump_history`].
    pub(crate) jump_history_index: usize,
    pub(crate) execution: Option<SessionExecutionResource>,
    pub(crate) last_event_seq: Option<i64>,
    pub(crate) detail_expanded_by_default: TranscriptDetailDefaults,
    pub(crate) node_expansions: BTreeMap<TranscriptNodeKey, bool>,
    /// Shared batch size for the direct older-part shortcut.
    pub(crate) fold_load_count: usize,
    /// Recent-part budget shared by the summary keys of each assistant reply.
    /// Remote gaps and loaded activities occupy the same chronological window.
    pub(crate) activity_summary_visible_counts: BTreeMap<TranscriptNodeKey, usize>,
    /// Explicit list collapses survive page responses and session snapshots.
    pub(crate) activity_summary_collapsed_entries:
        BTreeSet<agena_tui_transcript::TranscriptEntryId>,
    /// Live selection snapshots for pending user-input interaction parts,
    /// keyed by `request_id`. The App projects these from its
    /// `UserInputPresentation` state (selected option, custom draft, answer
    /// markers) while the plan body and decision labels come from the wire
    /// `request`; the renderer draws them natively inside expanded pending
    /// interaction parts ("everything is a part").
    pub(crate) interaction_views: BTreeMap<String, agena_tui_transcript::PendingInteractionView>,
    pub(crate) rendered: Option<RenderedTranscript>,
    pub(crate) projected_entries: Option<Vec<agena_tui_transcript::TranscriptEntry<'static>>>,
    pub(crate) projected_resource_ids: BTreeMap<i64, Vec<agena_domain::ContentId>>,
    pub(crate) entry_render_cache: BTreeMap<
        agena_tui_transcript::TranscriptEntryId,
        crate::transcript_state::CachedEntryRender,
    >,
}

/// Session-scoped in-memory transcript cache. The TUI keeps this across
/// session switches so scrolling back and forth does not refetch the same
/// cursor pages; dropping the App drops the cache with the TUI process.
#[derive(Debug, Clone)]
pub(crate) struct TranscriptCache {
    pub(crate) parts: Vec<agena_api::part::PartResource>,
    pub(crate) transcript_next_cursor: Option<String>,
    pub(crate) transcript_has_more: bool,
    pub(crate) transcript_older_pages_loaded: bool,
    pub(crate) transcript_folds: Vec<agena_tui_transcript::TranscriptFold>,
    pub(crate) transcript_revealed_part_ids: BTreeSet<i64>,
    pub(crate) node_expansions: BTreeMap<TranscriptNodeKey, bool>,
    pub(crate) activity_summary_visible_counts: BTreeMap<TranscriptNodeKey, usize>,
    pub(crate) activity_summary_collapsed_entries:
        BTreeSet<agena_tui_transcript::TranscriptEntryId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionActivity {
    Idle,
    Running,
    AwaitingPermission,
    AwaitingInteraction,
    NeedsRecovery,
}

impl SessionActivity {
    pub(crate) fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Running | Self::AwaitingPermission | Self::AwaitingInteraction
        )
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RunOptionsState {
    /// Only local user choices are sent as run overrides. Server-resolved
    /// values remain available for display without pinning profile defaults.
    pub(crate) explicit_model_stack: bool,
    /// Persisted/pending model selection, separate from resolved display values.
    pub(crate) raw_selection: Option<agena_domain::ExecutionSelection>,
    /// Explicit clears pending in the mode-only patch API (think/speed/verbosity).
    pub(crate) pending_mode_clears: [bool; 3],
    pub(crate) model: Option<ModelRef>,
    pub(crate) thinking_mode: Option<String>,
    pub(crate) speed_mode: Option<String>,
    pub(crate) verbosity: Option<String>,
    pub(crate) parallel_tool_calls: Option<bool>,
}
