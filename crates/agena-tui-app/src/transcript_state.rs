use std::time::Instant;

use super::TranscriptAction;
use crate::{
    BTreeMap, BTreeSet, Duration, I18n, Range, RenderedLine, RenderedTranscript,
    RenderedTranscriptNode, SessionExecutionResource, TranscriptBlockCursor,
    TranscriptBlockSelectionMode, TranscriptContentId, TranscriptCursor, TranscriptCursorAnchor,
    TranscriptDetailDefaults, TranscriptInteraction, TranscriptMoveDirection, TranscriptNodeKey,
    TranscriptNodeKind, TranscriptState, TranscriptTextPosition, TranscriptTextSelection,
    TranscriptViewport, TranscriptVisualSelectionMode, TranscriptVisualSelectionSnapshot,
    initial_search_match_index, min, normalize_transcript_text_selection,
    transcript_node_highlight_range, transcript_selection_scroll_position,
    transcript_text_selection_text, ui_text,
};
use agena_tui_components::text::grapheme_display_width;
use unicode_properties::UnicodeEmoji;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

mod action_cursor;
mod cursor_motion;
mod part_merge;
mod render_cache;
#[cfg(test)]
mod tests;
mod viewport_selection;
mod word_motion;

use self::cursor_motion::*;
pub(crate) use self::part_merge::merge_part_snapshot;
use self::part_merge::*;

/// A source frame invalidates only the entry that observes it. Static Part
/// projection and Markdown/tool layout survive every other resource update.
pub(crate) struct CachedEntryRender {
    width: u16,
    palette: agena_tui_components::theme::ThemePalette,
    /// Only pending/retryable media observes completion generations. Ready
    /// images and text remain valid until their content/layout inputs change.
    remote_image_generation: Option<u64>,
    retry_clock_second: Option<i64>,
    frames: Vec<std::sync::Arc<agena_tui_transcript::content::ContentFrame>>,
    errors: Vec<(agena_domain::ContentId, String)>,
    block: std::sync::Arc<SharedEntryBlock>,
}

struct SharedEntryBlock {
    lines: Vec<std::sync::Arc<agena_tui_transcript::RenderedLine>>,
    nodes: Vec<agena_tui_transcript::RenderedTranscriptNode>,
    line_nodes: Vec<Option<usize>>,
}

impl SharedEntryBlock {
    fn new(
        mut rendered: agena_tui_transcript::RenderedMessageBlock,
        entry_id: agena_tui_transcript::TranscriptEntryId,
        has_header: bool,
    ) -> Self {
        let mut line_nodes = vec![None; rendered.lines.len()];
        for (index, node) in rendered.nodes.iter().enumerate() {
            for slot in &mut line_nodes[node.start_line..node.end_line] {
                slot.get_or_insert(index);
            }
        }
        if has_header {
            let body = rendered
                .nodes
                .iter()
                .filter(|node| node.contributes_to_aggregate_copy())
                .map(|node| node.copy_text.as_ref())
                .collect::<Vec<_>>()
                .join("\n\n");
            let header = rendered
                .lines
                .first()
                .map(|line| line.copy_text.as_str())
                .unwrap_or_default();
            let copy = [header, &body]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            rendered
                .nodes
                .push(agena_tui_transcript::RenderedTranscriptNode {
                    key: agena_tui_transcript::TranscriptNodeKey::Entry { entry_id },
                    kind: agena_tui_transcript::TranscriptNodeKind::Message,
                    start_line: 0,
                    end_line: rendered.lines.len(),
                    copy_text: copy.into(),
                    atomic: false,
                    toggleable: false,
                    expanded: true,
                });
        }
        Self {
            lines: rendered
                .lines
                .into_iter()
                .map(std::sync::Arc::new)
                .collect(),
            nodes: rendered.nodes,
            line_nodes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TranscriptRevealPolicy {
    /// Keep the current viewport while the cursor remains visible; otherwise
    /// move only far enough to reveal it.
    Minimal,
    /// Keep the cursor at the same terminal row while content flows past it.
    PreserveScreenRow(usize),
    /// Explicit location jumps such as search results deserve centering.
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptViewportRow {
    Top,
    Middle,
    Bottom,
}

impl Default for TranscriptState {
    fn default() -> Self {
        Self::new(
            I18n::english(),
            TranscriptDetailDefaults {
                activity_default_expanded: false,
                kind_defaults: std::collections::BTreeMap::new(),
            },
        )
    }
}

impl TranscriptState {
    pub(crate) fn new(i18n: I18n, detail_expanded_by_default: TranscriptDetailDefaults) -> Self {
        Self {
            i18n,
            math_render_context: agena_tui_media::MathRenderContext::default(),
            session_id: None,
            session_title: String::new(),
            owner_bot_id: None,
            parts: Vec::new(),
            refreshing: false,
            reconcile_loaded_parts: true,
            removed_part_ids: BTreeSet::new(),
            state_loading: false,
            refresh_in_flight_since: None,
            state_load_in_flight_since: None,
            transcript_next_cursor: None,
            transcript_has_more: false,
            transcript_older_loading: false,
            transcript_older_error: None,
            transcript_older_in_flight_since: None,
            transcript_older_pages_loaded: false,
            transcript_folds: Vec::new(),
            transcript_revealed_part_ids: BTreeSet::new(),
            transcript_fold_loads: BTreeMap::new(),
            transcript_fold_errors: BTreeMap::new(),
            pending_fold_expand_all: BTreeMap::new(),
            tool_detail_loads: BTreeMap::new(),
            tool_detail_tasks: BTreeMap::new(),
            content_reads: BTreeMap::new(),
            inline_reads: BTreeMap::new(),
            inline_pointer: None,
            tool_detail_pending: BTreeSet::new(),
            tool_detail_allowed_at: BTreeMap::new(),
            tool_detail_failures: BTreeMap::new(),
            last_history_load_at: None,
            transcript_fold_seen_cursors: BTreeMap::new(),
            refresh_failures: 0,
            viewport: TranscriptViewport::default(),
            pending_viewport_anchor: None,
            pending_nav_target: None,
            interaction: TranscriptInteraction::default(),
            search_query: String::new(),
            search_match_index: None,
            jump_history: Vec::new(),
            jump_history_index: 0,
            execution: None,
            last_event_seq: None,
            detail_expanded_by_default,
            node_expansions: BTreeMap::new(),
            fold_load_count: agena_tui_transcript::COLLAPSED_ACTIVITY_VISIBLE_COUNT,
            activity_summary_visible_counts: BTreeMap::new(),
            activity_summary_collapsed_entries: BTreeSet::new(),
            interaction_views: BTreeMap::new(),
            rendered: None,
            projected_entries: None,
            projected_resource_ids: BTreeMap::new(),
            entry_render_cache: BTreeMap::new(),
        }
    }

    pub(crate) fn set_math_render_context(&mut self, context: agena_tui_media::MathRenderContext) {
        self.math_render_context = context;
        self.invalidate_render();
    }

    pub(crate) fn reset(&mut self, session_id: i64, title: String) {
        self.reset_view(Some(session_id), title);
    }

    pub(crate) fn clear_session(&mut self) {
        self.reset_view(None, String::new());
    }

    fn reset_view(&mut self, session_id: Option<i64>, title: String) {
        self.session_id = session_id;
        self.session_title = title;
        // A different conversation cannot inherit the previous one's owner.
        self.owner_bot_id = None;

        self.parts.clear();
        self.refreshing = false;
        self.refresh_in_flight_since = None;
        self.state_loading = false;
        self.state_load_in_flight_since = None;
        self.transcript_next_cursor = None;
        self.transcript_has_more = false;
        self.transcript_older_loading = false;
        self.transcript_older_error = None;
        self.transcript_older_in_flight_since = None;
        self.transcript_older_pages_loaded = false;
        self.transcript_folds.clear();
        self.transcript_revealed_part_ids.clear();
        self.transcript_fold_loads.clear();
        self.transcript_fold_errors.clear();
        self.pending_fold_expand_all.clear();
        self.tool_detail_loads.clear();
        for task in self.tool_detail_tasks.values() {
            task.abort();
        }
        self.tool_detail_tasks.clear();
        self.content_reads.clear();
        self.inline_reads.clear();
        self.inline_pointer = None;
        self.tool_detail_pending.clear();
        self.tool_detail_allowed_at.clear();
        self.tool_detail_failures.clear();
        self.last_history_load_at = None;
        self.transcript_fold_seen_cursors.clear();
        self.refresh_failures = 0;
        self.viewport.reduce(TranscriptAction::Reset);
        self.pending_viewport_anchor = None;
        self.pending_nav_target = None;
        self.interaction = TranscriptInteraction::default();
        self.execution = None;
        self.last_event_seq = None;
        self.reconcile_loaded_parts = true;
        self.removed_part_ids.clear();
        self.search_query.clear();
        self.search_match_index = None;
        self.jump_history.clear();
        self.jump_history_index = 0;
        self.node_expansions.clear();
        self.activity_summary_visible_counts.clear();
        self.activity_summary_collapsed_entries.clear();
        self.interaction_views.clear();
        self.invalidate_render();
    }

    pub(crate) fn cache_snapshot(&self) -> super::TranscriptCache {
        super::TranscriptCache {
            parts: self.parts.clone(),
            transcript_next_cursor: self.transcript_next_cursor.clone(),
            transcript_has_more: self.transcript_has_more,
            transcript_older_pages_loaded: self.transcript_older_pages_loaded,
            transcript_folds: self.transcript_folds.clone(),
            transcript_revealed_part_ids: self.transcript_revealed_part_ids.clone(),
            node_expansions: self.node_expansions.clone(),
            activity_summary_visible_counts: self.activity_summary_visible_counts.clone(),
            activity_summary_collapsed_entries: self.activity_summary_collapsed_entries.clone(),
        }
    }

    pub(crate) fn restore_cache(
        &mut self,
        cache: super::TranscriptCache,
        session_id: i64,
        title: String,
    ) {
        self.session_id = Some(session_id);
        self.session_title = title;
        self.parts = cache.parts;
        self.transcript_next_cursor = cache.transcript_next_cursor;
        self.transcript_has_more = cache.transcript_has_more;
        self.transcript_older_pages_loaded = cache.transcript_older_pages_loaded;
        self.transcript_folds = cache.transcript_folds;
        self.transcript_revealed_part_ids = cache.transcript_revealed_part_ids;
        self.transcript_fold_loads.clear();
        self.transcript_fold_errors.clear();
        self.pending_fold_expand_all.clear();
        self.tool_detail_loads.clear();
        for task in self.tool_detail_tasks.values() {
            task.abort();
        }
        self.tool_detail_tasks.clear();
        self.content_reads.clear();
        self.inline_reads.clear();
        self.inline_pointer = None;
        self.tool_detail_pending.clear();
        self.tool_detail_allowed_at.clear();
        self.tool_detail_failures.clear();
        self.last_history_load_at = None;
        self.transcript_fold_seen_cursors.clear();
        self.refresh_failures = 0;
        self.node_expansions = cache.node_expansions;
        self.activity_summary_visible_counts = cache.activity_summary_visible_counts;
        self.activity_summary_collapsed_entries = cache.activity_summary_collapsed_entries;
        self.transcript_older_loading = false;
        self.transcript_older_error = None;
        self.transcript_older_in_flight_since = None;
        self.execution = None;
        self.last_event_seq = None;
        self.reconcile_loaded_parts = true;
        self.removed_part_ids.clear();
        self.viewport.reduce(TranscriptAction::Reset);
        self.pending_viewport_anchor = None;
        self.pending_nav_target = None;
        self.interaction = TranscriptInteraction::default();
        self.invalidate_render();
    }

    pub(crate) fn apply_execution(&mut self, execution: SessionExecutionResource) {
        self.apply_execution_with(execution)
    }

    /// Apply an execution shell (`GET /state`): session state, usage and run
    /// status without a transcript window. Supplemental pending-operation
    /// parts are merged by identity while every loaded history page survives.
    pub(crate) fn apply_execution_shell(&mut self, execution: SessionExecutionResource) {
        self.apply_execution_with(execution)
    }

    fn apply_execution_with(&mut self, execution: SessionExecutionResource) {
        self.session_title = execution.session.title.clone();
        // The server is authoritative when it reports an owner; an older shell
        // that omits the field must not erase the Bot the session was opened as.
        if let Some(owner) = execution
            .session
            .owner_bot_id
            .as_deref()
            .and_then(|id| id.parse().ok())
        {
            self.owner_bot_id = Some(owner);
        }
        self.last_event_seq = execution.latest_event_seq;
        self.merge_execution_parts(execution.parts.clone());
        let mut execution = execution;
        execution.parts = self.parts.clone();
        self.execution = Some(execution);
        self.invalidate_render();
    }

    /// Clear in-flight request flags that have exceeded `timeout` so the
    /// periodic refresh resumes even when a response was lost (spawned task
    /// panicked, message dropped, or a backend call that never resolved).
    /// Returns true when anything was recovered.
    pub(crate) fn recover_stalled_requests(&mut self, timeout: Duration) -> bool {
        let mut recovered = false;
        if self
            .refresh_in_flight_since
            .is_some_and(|since| since.elapsed() >= timeout)
        {
            self.refreshing = false;
            self.refresh_in_flight_since = None;
            recovered = true;
        }
        if self
            .state_load_in_flight_since
            .is_some_and(|since| since.elapsed() >= timeout)
        {
            self.state_loading = false;
            self.state_load_in_flight_since = None;
            recovered = true;
        }
        if self
            .transcript_older_in_flight_since
            .is_some_and(|since| since.elapsed() >= timeout)
        {
            self.transcript_older_loading = false;
            self.transcript_older_in_flight_since = None;
            recovered = true;
        }
        let previous_fold_loads = self.transcript_fold_loads.len();
        self.transcript_fold_loads
            .retain(|_, since| since.elapsed() < timeout);
        if previous_fold_loads != self.transcript_fold_loads.len() {
            recovered = true;
            self.invalidate_render();
        }
        let previous_detail_loads = self.tool_detail_loads.len();
        self.tool_detail_loads
            .retain(|_, (since, _)| since.elapsed() < timeout);
        recovered |= previous_detail_loads != self.tool_detail_loads.len();
        recovered
    }

    /// True when any run marker in the parts has not reached a terminal
    /// status. A terminal execution must never leave such a run behind; the
    /// caller uses this as a safety net to force a refresh.
    pub(crate) fn has_non_terminal_replies(&self) -> bool {
        agena_tui_transcript::parts_have_non_terminal_runs(&self.parts)
    }

    pub(crate) fn merge_parts(&mut self, parts: Vec<agena_api::part::PartResource>) {
        let previous = self
            .parts
            .iter()
            .map(|part| (part.part_id, part))
            .collect::<BTreeMap<_, _>>();
        // History pages and queue reads can overlap the loaded window. A
        // durable part has one identity even when several reads return it;
        // duplicate boundaries also alias the entry render cache and repeat
        // entire user messages. Reconcile revisions before projecting entries.
        let mut unique = Vec::<agena_api::part::PartResource>::with_capacity(parts.len());
        let mut positions = BTreeMap::<i64, usize>::new();
        for mut part in parts {
            if self.removed_part_ids.contains(&part.part_id) {
                continue;
            }
            if let Some(previous) = previous.get(&part.part_id) {
                merge_part_snapshot(previous, &mut part);
            }
            if let Some(&index) = positions.get(&part.part_id) {
                merge_part_snapshot(&unique[index], &mut part);
                unique[index] = part;
            } else {
                positions.insert(part.part_id, unique.len());
                unique.push(part);
            }
        }
        let parts = unique;
        let changed = parts
            .iter()
            .filter(|part| previous.get(&part.part_id).is_none_or(|old| *old != *part))
            .map(|part| part.part_id)
            .collect::<BTreeSet<_>>();
        let restructured = parts.len() != self.parts.len()
            || self
                .parts
                .iter()
                .zip(&parts)
                .any(|(old, incoming)| old.part_id != incoming.part_id);
        self.apply_parts_change(|current| *current = parts);
        self.tool_detail_pending
            .retain(|(id, _)| self.parts.iter().any(|part| part.part_id == *id));
        self.tool_detail_allowed_at
            .retain(|(id, _), _| self.parts.iter().any(|part| part.part_id == *id));
        self.tool_detail_failures
            .retain(|(id, _), _| self.parts.iter().any(|part| part.part_id == *id));
        // Only the entries whose parts actually changed need to re-render.
        // Anything that changes the part set or its order (a new or removed
        // part or a reordered snapshot) cannot be attributed to a projected
        // entry and keeps the full invalidation.
        if restructured {
            self.invalidate_render();
        } else if changed.is_empty() {
            // Nothing a render could observe changed.
        } else {
            match self.projected_entry_ids_for_parts(&changed) {
                Some(affected) => self.invalidate_entries(&affected),
                None => self.invalidate_render(),
            }
        }
    }

    /// A semantic patch changes one fact. Loaded sibling sections and all
    /// other Part allocations remain intact.
    pub(crate) fn merge_part(&mut self, mut part: agena_api::part::PartResource) -> bool {
        if self.removed_part_ids.contains(&part.part_id) {
            return false;
        }
        let Some(index) = self
            .parts
            .iter()
            .position(|old| old.part_id == part.part_id)
        else {
            return false;
        };
        let previous = &self.parts[index];
        if (part.revision, part.updated_at_ms) <= (previous.revision, previous.updated_at_ms) {
            return false;
        }
        merge_part_snapshot(previous, &mut part);
        let part_id = part.part_id;
        self.apply_parts_change(move |parts| parts[index] = part);
        // Invalidate only the entry owning the changed durable part.
        match self.projected_entry_ids_for_parts(&BTreeSet::from([part_id])) {
            Some(affected) => self.invalidate_entries(&affected),
            None => self.invalidate_render(),
        }
        true
    }

    /// Loaded sections identify their factual revision explicitly. A cached
    /// older body may stay visible while a fresh request catches up.
    pub(crate) fn tool_detail_is_current(
        &self,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
    ) -> bool {
        self.parts
            .iter()
            .find(|part| part.part_id == part_id)
            .is_some_and(|part| tool_detail_section_loaded(part, section))
    }

    pub(crate) fn begin_tool_detail_load(
        &mut self,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
    ) -> Option<Instant> {
        let part = self
            .parts
            .iter()
            .find(|part| part.part_id == part_id && part.kind == "tool_call")?;
        if tool_detail_section_loaded(part, section)
            || self
                .tool_detail_loads
                .get(&(part_id, section))
                .is_some_and(|(_, stamp)| stamp.0 == part.state)
        {
            return None;
        }
        let requested_at = Instant::now();
        self.tool_detail_loads.insert(
            (part_id, section),
            (
                requested_at,
                (part.state.clone(), part.revision, part.updated_at_ms),
            ),
        );
        Some(requested_at)
    }

    pub(crate) fn accept_tool_detail_load(
        &mut self,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
        requested_at: Instant,
    ) -> bool {
        let key = (part_id, section);
        let Some((since, state)) = self.tool_detail_loads.get(&key) else {
            return false;
        };
        if *since != requested_at {
            return false;
        }
        let current = self
            .parts
            .iter()
            .any(|part| part.part_id == part_id && part.state == state.0);
        self.tool_detail_loads.remove(&key);
        self.tool_detail_tasks.remove(&key);
        current
    }

    pub(crate) fn finish_tool_detail_load(
        &mut self,
        resource: agena_api::live::ToolDetailResource,
    ) -> bool {
        let Some(part) = self
            .parts
            .iter_mut()
            .find(|part| part.part_id == resource.part_id)
        else {
            return false;
        };
        if part
            .sections
            .iter()
            .any(|loaded| loaded.section == resource.section && loaded.revision > resource.revision)
        {
            return false;
        }
        // A cached output may predate a sibling metadata update, but it must
        // never replace the image identity already present in a newer part.
        if resource.section == agena_api::live::ToolDetailSection::Output
            && resource.revision < part.revision
            && !output_image_identities_match(part.content.get("output"), &resource.value)
        {
            return false;
        }
        if resource.section == agena_api::live::ToolDetailSection::Presentation
            && resource.revision < part.revision
        {
            let Ok(document) =
                serde_json::from_value::<agena_domain::PartDocument>(resource.value.clone())
            else {
                return false;
            };
            if !older_presentation_matches_current_media(Some(&document), part) {
                return false;
            }
        }
        if resource.section == agena_api::live::ToolDetailSection::Output
            && agena_tui_transcript::part_state_is_terminal(&part.state)
            && resource.part_state.as_ref().map_or(
                (resource.revision, resource.updated_at_ms) < (part.revision, part.updated_at_ms),
                |state| state != &part.state,
            )
        {
            return false;
        }
        let changed = apply_tool_detail_value(part, resource.section, resource.value);
        if let Some(loaded) = part
            .sections
            .iter_mut()
            .find(|loaded| loaded.section == resource.section)
        {
            loaded.revision = resource.revision;
        }
        if changed {
            match self.projected_entry_ids_for_parts(&BTreeSet::from([resource.part_id])) {
                Some(affected) => self.invalidate_entries(&affected),
                None => self.invalidate_render(),
            }
        }
        changed
    }

    /// A bounded window or an execution shell cannot remove memberships by
    /// omission. Keep loaded history and live parts that arrived after the
    /// snapshot; explicit removals and membership reconciliation own deletion.
    ///
    /// It also cannot *add* history above the window the reader actually
    /// loaded. A write acknowledgement and the status shell carry a much wider
    /// recent window than the initial transcript page, so merging them
    /// verbatim would silently insert unread history above the viewport and
    /// push the message the user just sent below the fold.
    pub(crate) fn merge_execution_parts(&mut self, recent: Vec<agena_api::part::PartResource>) {
        if recent.is_empty() {
            return;
        }
        let recent = self.restrict_to_loaded_window(recent);
        if recent.is_empty() {
            return;
        }
        let recent_ids = recent
            .iter()
            .map(|part| part.part_id)
            .collect::<BTreeSet<_>>();
        let mut preserved = self
            .parts
            .iter()
            .filter(|part| !recent_ids.contains(&part.part_id))
            .cloned()
            .collect::<Vec<_>>();
        preserved.extend(recent);
        preserved.sort_by_key(|part| (part.created_at_ms, part.run_id, part.part_id));
        self.merge_parts(preserved);
        if let Some(execution) = &mut self.execution {
            execution.parts = self.parts.clone();
        }
    }

    /// Clip an execution window to what this transcript has actually shown.
    /// A window is contiguous, ending at the newest entry, so an entry that
    /// sorts before the oldest loaded part is unloaded history: showing it
    /// would insert rows above the reader. Updates to loaded identities and
    /// genuinely newer entries always pass.
    fn restrict_to_loaded_window(
        &self,
        recent: Vec<agena_api::part::PartResource>,
    ) -> Vec<agena_api::part::PartResource> {
        let Some(floor) = self
            .parts
            .iter()
            .min_by_key(|part| (part.created_at_ms, part.run_id, part.part_id))
        else {
            return recent;
        };
        let floor_key = (floor.created_at_ms, floor.run_id, floor.part_id);
        let loaded = self
            .parts
            .iter()
            .map(|part| part.part_id)
            .collect::<BTreeSet<_>>();
        recent
            .into_iter()
            .filter(|part| {
                loaded.contains(&part.part_id)
                    || (part.created_at_ms, part.run_id, part.part_id) >= floor_key
            })
            .collect()
    }

    pub(crate) fn set_transcript_page(&mut self, next_cursor: Option<String>, has_more: bool) {
        self.transcript_next_cursor = next_cursor;
        self.transcript_has_more = has_more;
    }

    pub(crate) fn apply_recent_transcript_page(
        &mut self,
        page: crate::app_backend::SessionTranscriptPage,
    ) {
        if !self.transcript_older_pages_loaded {
            self.set_transcript_page(page.next_cursor, page.has_more);
        }
        let recent_runs = page
            .parts
            .iter()
            .filter(|part| part.is_message_boundary())
            .map(|part| part.part_id)
            .collect::<BTreeSet<_>>();
        // Retire folds absent from this recent window, while leaving older
        // loaded pages and progressed cursors available for reconciliation.
        self.transcript_folds.retain(|old| {
            !fold_run_ids(old).any(|id| recent_runs.contains(&id))
                || page.folds.iter().any(|new| folds_share_runs(old, new))
        });
        self.merge_transcript_folds(page.folds);
    }

    pub(crate) fn merge_transcript_folds(
        &mut self,
        folds: Vec<agena_tui_transcript::TranscriptFold>,
    ) {
        let order = self
            .parts
            .iter()
            .map(|part| (part.part_id, (part.created_at_ms, part.part_id)))
            .collect::<BTreeMap<_, _>>();
        for mut fold in folds {
            let run_ids = fold_run_ids(&fold).collect::<BTreeSet<_>>();
            if let Some(anchor) = order.get(&fold.anchor_part_id) {
                let already_loaded = self
                    .parts
                    .iter()
                    .filter(|part| {
                        // Run windows already include their owner boundary in
                        // `returned`. It was never part of the omitted prefix.
                        !part.is_message_boundary()
                            && part.run_id.is_some_and(|id| run_ids.contains(&id))
                            && (part.created_at_ms, part.part_id) < *anchor
                    })
                    .count();
                fold.hidden_count = fold.hidden_count.saturating_sub(already_loaded as u64);
                if let Some(existing) = self.transcript_folds.iter().find(|candidate| {
                    folds_share_runs(candidate, &fold)
                        && fold.hidden_count <= candidate.hidden_count
                        && order
                            .get(&candidate.anchor_part_id)
                            .is_some_and(|previous| previous < anchor)
                }) {
                    // An ordinary snapshot repeats the default tail. Keep the
                    // older expansion cursor that the user has already reached.
                    // If streaming created a new unseen gap above the tail,
                    // start at the server's new cursor to fetch that gap first.
                    fold.run_id = existing.run_id;
                    fold.anchor_part_id = existing.anchor_part_id;
                    fold.next_cursor = existing.next_cursor.clone();
                }
            }
            self.transcript_folds
                .retain(|candidate| !folds_share_runs(candidate, &fold));
            if fold.hidden_count > 0 && fold.next_cursor.is_some() {
                self.transcript_folds.push(fold);
            }
        }
        self.invalidate_render();
    }

    pub(crate) fn transcript_fold_for_node(
        &self,
        key: &TranscriptNodeKey,
    ) -> Option<agena_tui_transcript::TranscriptFold> {
        let TranscriptNodeKey::Activity { content_id, .. } = key else {
            return None;
        };
        let TranscriptContentId::TranscriptFold {
            run_id,
            anchor_part_id,
        } = content_id
        else {
            return None;
        };
        self.transcript_folds
            .iter()
            .find(|fold| fold.run_id == *run_id && fold.anchor_part_id == *anchor_part_id)
            .cloned()
    }

    pub(crate) fn merge_fold_parts(
        &mut self,
        run_id: i64,
        anchor_part_id: i64,
        parts: Vec<agena_api::part::PartResource>,
        next_cursor: Option<String>,
        has_more: bool,
    ) -> bool {
        let Some(fold_index) = self
            .transcript_folds
            .iter()
            .position(|fold| fold.run_id == run_id || fold.run_ids.contains(&run_id))
        else {
            // A repeated response must not decrease the hidden count twice.
            return false;
        };
        let changed_anchor = self.transcript_folds[fold_index].anchor_part_id != anchor_part_id;
        if !changed_anchor
            && has_more
            && (next_cursor.is_none()
                || next_cursor == self.transcript_folds[fold_index].next_cursor)
        {
            // An unchanging cursor must not spin a show-all fetch forever.
            return false;
        }
        let run_ids = fold_run_ids(&self.transcript_folds[fold_index]).collect::<BTreeSet<_>>();
        self.transcript_revealed_part_ids.extend(
            self.parts
                .iter()
                .filter(|part| {
                    (part.is_message_boundary() && run_ids.contains(&part.part_id))
                        || part.run_id.is_some_and(|id| run_ids.contains(&id))
                })
                .map(|part| part.part_id),
        );
        let mut by_id = self
            .parts
            .iter()
            .cloned()
            .map(|part| (part.part_id, part))
            .collect::<BTreeMap<_, _>>();
        let newly_loaded = parts
            .iter()
            .filter(|part| !by_id.contains_key(&part.part_id))
            .count();
        if changed_anchor && newly_loaded == 0 {
            return false;
        }
        self.transcript_revealed_part_ids
            .extend(parts.iter().map(|part| part.part_id));
        for part in &parts {
            let mut incoming = part.clone();
            if self.removed_part_ids.contains(&part.part_id) {
                continue;
            }
            if let Some(previous) = by_id.get(&part.part_id) {
                if (incoming.revision, incoming.updated_at_ms)
                    < (previous.revision, previous.updated_at_ms)
                {
                    continue;
                }
                preserve_loaded_tool_sections(previous, &mut incoming);
            }
            by_id.insert(part.part_id, incoming);
        }
        self.parts = by_id.into_values().collect();
        self.parts
            .sort_by_key(|part| (part.created_at_ms, part.run_id, part.part_id));

        let next_anchor = parts
            .iter()
            .min_by_key(|part| (part.created_at_ms, part.part_id))
            .map(|part| part.part_id)
            .unwrap_or(anchor_part_id);
        let fold = &mut self.transcript_folds[fold_index];
        fold.hidden_count = fold.hidden_count.saturating_sub(newly_loaded as u64);
        if !changed_anchor {
            fold.anchor_part_id = next_anchor;
            fold.next_cursor = next_cursor;
        }
        let remove_fold =
            (!changed_anchor && !has_more) || fold.hidden_count == 0 || fold.next_cursor.is_none();
        if remove_fold {
            self.transcript_folds.remove(fold_index);
        }
        let focus_content = if remove_fold {
            TranscriptContentId::StoredPart(next_anchor)
        } else {
            let fold = &self.transcript_folds[fold_index];
            TranscriptContentId::TranscriptFold {
                run_id: fold.run_id,
                anchor_part_id: fold.anchor_part_id,
            }
        };
        // The fold's cursor changes as older content is revealed. Keep the
        // navigation cursor on its control, or the first revealed part once
        // the control disappears.
        if let Some(cursor) = &mut self.interaction.cursor {
            let retarget = |key: &mut TranscriptNodeKey| {
                if let TranscriptNodeKey::Activity { content_id, .. } = key
                    && matches!(content_id, TranscriptContentId::TranscriptFold { run_id: id, .. } if *id == run_id)
                {
                    *content_id = focus_content;
                }
            };
            if let Some(anchor) = &mut cursor.anchor {
                retarget(&mut anchor.key);
            }
            if let Some(block) = &mut cursor.block_cursor {
                retarget(&mut block.key);
            }
        }
        // Capture a stable anchor (preferring a non-fold node at or below the
        // fold) before mutating parts and invalidating the render cache so
        // newly revealed older parts grow upward while the user's reading
        // position stays at the exact same screen row.
        self.capture_stable_fold_anchor();
        self.invalidate_render();
        true
    }

    /// Prepend one older cursor page and keep the same logical content under
    /// the user's viewport via semantic viewport anchoring. The caller is
    /// responsible for updating the page cursor after the request completes.
    pub(crate) fn prepend_transcript_parts(
        &mut self,
        older: Vec<agena_api::part::PartResource>,
        folds: Vec<agena_tui_transcript::TranscriptFold>,
        width: u16,
        height: u16,
    ) -> bool {
        if older.is_empty() {
            return false;
        }
        // Materialize the current frame if needed and capture its semantic
        // viewport anchor before merging older history so concurrent tail
        // streaming cannot skew the re-projected viewport offset.
        self.rendered(width);
        self.viewport.follow_tail = false;
        self.capture_viewport_anchor();
        let mut combined = older;
        combined.extend(self.parts.clone());
        self.merge_parts(combined);
        self.transcript_older_pages_loaded = true;
        self.merge_transcript_folds(folds);

        self.rendered(width);
        self.clamp_scroll(width, height);
        true
    }

    /// Apply a canonical transcript mutation. User entries come exclusively
    /// from persisted parts, just like assistant entries.
    fn apply_parts_change(&mut self, change: impl FnOnce(&mut Vec<agena_api::part::PartResource>)) {
        change(&mut self.parts);
    }

    /// Remove a withdrawn run from the local transcript immediately. The live
    /// `part_removed` notifications remain the authoritative cross-check, but
    /// cancellation should not briefly render the message again while a
    /// refresh races those notifications.
    pub(crate) fn remove_run_parts(&mut self, run_id: i64) {
        self.parts
            .retain(|part| part.part_id != run_id && part.run_id != Some(run_id));
        self.transcript_folds
            .retain(|fold| fold.run_id != run_id && !fold.run_ids.contains(&run_id));
        let remaining = self
            .parts
            .iter()
            .map(|part| part.part_id)
            .collect::<BTreeSet<_>>();
        self.transcript_revealed_part_ids
            .retain(|id| remaining.contains(id));
        self.invalidate_render();
    }

    pub(crate) fn set_search_query(&mut self, query: String) {
        if self.search_query == query {
            return;
        }
        self.search_query = query;
        self.search_match_index = None;
        // Search is a projection over existing rendered text, not a layout
        // input. Preserve nodes, media jobs and selection while editing it.
        if let Some(rendered) = self.rendered.as_mut() {
            rendered.search_matches =
                transcript_search_matches(&rendered.lines, &self.search_query);
        }
    }

    pub(crate) fn current_search_match_count(&self) -> usize {
        self.rendered
            .as_ref()
            .map(|rendered| rendered.search_matches.len())
            .unwrap_or(0)
    }

    pub(crate) fn current_search_match_number(&self) -> usize {
        match (self.search_match_index, self.current_search_match_count()) {
            (Some(index), count) if count > 0 => min(index + 1, count),
            _ => 0,
        }
    }

    pub(crate) fn jump_search_match(&mut self, width: u16, height: u16, forward: bool) {
        let current = self.search_match_index;
        let anchor_line = self.interaction_line().unwrap_or(self.viewport.top);
        let matches = &self.rendered(width).search_matches;
        if matches.is_empty() {
            self.search_match_index = None;
            return;
        }
        let next_index = match (current, forward) {
            (None, direction) => initial_search_match_index(matches, anchor_line, direction),
            (Some(index), true) => (index.min(matches.len() - 1) + 1) % matches.len(),
            (Some(0), false) => matches.len() - 1,
            (Some(index), false) => index.min(matches.len() - 1).saturating_sub(1),
        };
        let line = matches[next_index];
        self.push_jump_mark(width);
        self.search_match_index = Some(next_index);
        self.set_cursor_line_with_reveal(width, height, line, TranscriptRevealPolicy::Center);
    }

    pub(crate) fn highlighted_block_key(&self) -> Option<TranscriptNodeKey> {
        self.interaction
            .cursor
            .as_ref()
            .and_then(|cursor| cursor.block_cursor.as_ref())
            .map(|cursor| cursor.key.clone())
    }

    pub(crate) fn highlighted_block_range(&mut self, width: u16) -> Option<Range<usize>> {
        let key = self.highlighted_block_key()?;
        let rendered = self.rendered(width);
        transcript_node_highlight_range(rendered.nodes.as_slice(), &key)
    }

    /// Move across terminal grapheme cells without crossing a rendered row.
    /// This is the normal-mode `h`/`l` motion: it leaves semantic block
    /// selection behind and never turns a horizontal key press into a message
    /// jump.
    pub(crate) fn move_cursor_horizontally(
        &mut self,
        width: u16,
        height: u16,
        forward: bool,
        count: usize,
    ) {
        self.ensure_visual_focus(width, height);
        if !self.has_visual_selection()
            && self.move_action_cursor_horizontally(width, height, forward, count)
        {
            return;
        }
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let line = cursor.line;
        let mut column = cursor.column;
        let mut moved = false;
        {
            let rendered = self.rendered(width);
            let Some(rendered_line) = rendered.lines.get(line) else {
                return;
            };
            let graphemes = transcript_cursor_grapheme_ranges(rendered_line);
            let Some(mut index) = transcript_cursor_grapheme_index(graphemes.as_slice(), column)
            else {
                return;
            };
            for _ in 0..count.max(1) {
                let next = if forward {
                    index.checked_add(1).filter(|next| *next < graphemes.len())
                } else {
                    index.checked_sub(1)
                };
                let Some(next) = next else {
                    break;
                };
                index = next;
                moved = true;
            }
            column = graphemes[index].start;
        }

        // A horizontal Vim motion exits an explicit block selection even at a
        // row boundary. The cursor still denotes one grapheme rather than the
        // entire selected line or message.
        if moved || cursor.block_cursor.is_some() {
            self.set_cursor_position_with_reveal(
                width,
                height,
                line,
                column,
                column,
                TranscriptRevealPolicy::Minimal,
            );
        }
    }

    /// Vim's `0` and `^`: move to the first displayable grapheme or the
    /// first non-whitespace grapheme on the current rendered row.
    pub(crate) fn move_cursor_to_line_start(
        &mut self,
        width: u16,
        height: u16,
        first_non_blank: bool,
    ) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let column = {
            let rendered = self.rendered(width);
            let Some(line) = rendered.lines.get(cursor.line) else {
                return;
            };
            let graphemes = transcript_cursor_graphemes(line);
            graphemes
                .iter()
                .find(|(_, grapheme)| {
                    !first_non_blank || !grapheme.chars().all(char::is_whitespace)
                })
                .map(|(range, _)| range.start)
                .unwrap_or_default()
        };
        self.set_cursor_position_with_reveal(
            width,
            height,
            cursor.line,
            column,
            column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Vim's `$`: move to the final grapheme on the current rendered row.
    pub(crate) fn move_cursor_to_line_end(&mut self, width: u16, height: u16) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let column = {
            let rendered = self.rendered(width);
            rendered
                .lines
                .get(cursor.line)
                .and_then(|line| {
                    transcript_cursor_graphemes(line)
                        .last()
                        .map(|(range, _)| range.start)
                })
                .unwrap_or_default()
        };
        self.set_cursor_position_with_reveal(
            width,
            height,
            cursor.line,
            column,
            column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Back up one cursor grapheme across focusable rendered rows. This is
    /// used for exclusive operator motions such as `yw`: the normal `w`
    /// cursor lands on the next word, while the yanked range ends immediately
    /// before that destination.
    pub(crate) fn move_cursor_to_previous_grapheme(&mut self, width: u16, height: u16) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let target = {
            let rendered = self.rendered(width);
            let same_line = rendered.lines.get(cursor.line).and_then(|line| {
                let graphemes = transcript_cursor_graphemes(line);
                let current = graphemes
                    .iter()
                    .position(|(range, _)| range.contains(&cursor.column))
                    .or_else(|| {
                        graphemes
                            .iter()
                            .rposition(|(range, _)| range.start <= cursor.column)
                    })?;
                current
                    .checked_sub(1)
                    .map(|previous| (cursor.line, graphemes[previous].0.start))
            });
            same_line.or_else(|| {
                (0..cursor.line).rev().find_map(|line| {
                    transcript_rendered_line_is_focusable(rendered, line).then(|| {
                        transcript_cursor_graphemes(&rendered.lines[line])
                            .last()
                            .map(|(range, _)| (line, range.start))
                    })?
                })
            })
        };
        let Some((line, column)) = target else {
            return;
        };
        self.set_cursor_position_with_reveal(
            width,
            height,
            line,
            column,
            column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Implements Vim's `w`, `b`, `e`, `ge` and their WORD variants over the
    /// clean transcript projection. Small-word boundaries use Vim's default
    /// `iskeyword` and `utf_class()` rules; a WORD is any non-whitespace run.
    /// Layout-only chrome is excluded and visual wraps of one semantic source
    /// line remain one logical Vim line.
    pub(crate) fn move_cursor_by_words(
        &mut self,
        width: u16,
        height: u16,
        forward: bool,
        to_end: bool,
        big_word: bool,
        count: usize,
    ) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let target = word_motion::destination(
            self.rendered(width),
            cursor.line,
            cursor.column,
            forward,
            to_end,
            big_word,
            count,
        );
        if let Some(target) = target {
            self.set_cursor_position_with_reveal(
                width,
                height,
                target.line,
                target.column,
                target.column,
                TranscriptRevealPolicy::Minimal,
            );
        }
    }

    /// Complete a Vim `f`/`F`/`t`/`T` motion on the current rendered row.
    /// `t` stops immediately before its target and `T` immediately after it.
    pub(crate) fn move_cursor_to_find(
        &mut self,
        width: u16,
        height: u16,
        forward: bool,
        till: bool,
        target: char,
        count: usize,
    ) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let graphemes = {
            let rendered = self.rendered(width);
            let Some(line) = rendered.lines.get(cursor.line) else {
                return;
            };
            transcript_cursor_graphemes(line)
        };
        let Some(current) = graphemes
            .iter()
            .position(|(range, _)| range.contains(&cursor.column))
            .or_else(|| {
                graphemes
                    .iter()
                    .rposition(|(range, _)| range.start <= cursor.column)
            })
        else {
            return;
        };
        let mut found = None;
        let mut start = current;
        for _ in 0..count.max(1) {
            let candidate = if forward {
                (start.saturating_add(1)..graphemes.len()).find(|index| {
                    graphemes[*index]
                        .1
                        .chars()
                        .any(|character| character == target)
                })
            } else {
                (0..start).rev().find(|index| {
                    graphemes[*index]
                        .1
                        .chars()
                        .any(|character| character == target)
                })
            };
            let Some(candidate) = candidate else {
                return;
            };
            found = Some(candidate);
            start = candidate;
        }
        let Some(found) = found else {
            return;
        };
        let target_index = if till && forward {
            found.saturating_sub(1)
        } else if till {
            found
                .saturating_add(1)
                .min(graphemes.len().saturating_sub(1))
        } else {
            found
        };
        let column = graphemes[target_index].0.start;
        self.set_cursor_position_with_reveal(
            width,
            height,
            cursor.line,
            column,
            column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Move by rendered rows while retaining the target terminal column. This
    /// preserves text columns while treating every wrapped control as one
    /// stop. Visual selection keeps character/line geometry.
    pub(crate) fn move_cursor_by_visual_lines(
        &mut self,
        width: u16,
        height: u16,
        direction: TranscriptMoveDirection,
        count: usize,
    ) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let (target, column) = if self.has_visual_selection() {
            (
                self.focusable_line_after_steps(width, cursor.line, direction, count.max(1)),
                cursor.preferred_column,
            )
        } else {
            self.action_cursor_vertical_target(
                width,
                cursor.line,
                cursor.preferred_column,
                direction,
                count.max(1),
            )
        };
        self.set_cursor_position_with_reveal(
            width,
            height,
            target,
            column,
            cursor.preferred_column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Jump directly to the adjacent message. This is intentionally separate
    /// from block navigation so `Ctrl+K`/`Ctrl+J` always skip exactly one
    /// message, independent of the number of Markdown or activity blocks it
    /// contains. Returns `true` if the cursor moved to another loaded message.
    pub(crate) fn move_cursor_by_messages(
        &mut self,
        width: u16,
        height: u16,
        direction: TranscriptMoveDirection,
        count: usize,
    ) -> bool {
        self.push_jump_mark(width);
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return false;
        };

        let target_line = {
            let rendered = self.rendered(width);
            let message_nodes = rendered
                .nodes
                .iter()
                .filter(|node| node.key.is_entry_container())
                .collect::<Vec<_>>();
            let current_message_id = cursor
                .block_cursor
                .as_ref()
                .map(|block| block.key.entry_id())
                .or_else(|| {
                    message_nodes
                        .iter()
                        .find(|node| cursor.line >= node.start_line && cursor.line < node.end_line)
                        .map(|node| node.key.entry_id())
                });
            let Some(current_index) = current_message_id.and_then(|message_id| {
                message_nodes
                    .iter()
                    .position(|node| node.key.entry_id() == message_id)
            }) else {
                return false;
            };
            let mut target_index = current_index;
            for _ in 0..count.max(1) {
                let next = match direction {
                    TranscriptMoveDirection::Up => target_index.checked_sub(1),
                    TranscriptMoveDirection::Down => target_index
                        .checked_add(1)
                        .filter(|next| *next < message_nodes.len()),
                };
                let Some(next) = next else {
                    break;
                };
                target_index = next;
            }
            (target_index != current_index)
                .then(|| message_target_line(rendered, message_nodes[target_index]))
        };

        if let Some(target_line) = target_line {
            self.set_cursor_position_with_reveal(
                width,
                height,
                target_line,
                0,
                0,
                TranscriptRevealPolicy::Minimal,
            );
            true
        } else {
            false
        }
    }

    /// Build a deferred cross-page navigation target for stepping to the
    /// previous message above the currently loaded transcript window.
    pub(crate) fn plan_previous_message_cross_page_nav(
        &mut self,
        width: u16,
    ) -> Option<crate::PendingNavTarget> {
        const CROSS_PAGE_NAV_SCREEN_ROW: usize = 2;

        let cursor = self.interaction.cursor.clone();
        let current_entry_id = {
            let rendered = self.rendered(width);
            let message_nodes = rendered
                .nodes
                .iter()
                .filter(|node| node.key.is_entry_container())
                .collect::<Vec<_>>();
            cursor
                .as_ref()
                .and_then(|cursor| {
                    cursor
                        .block_cursor
                        .as_ref()
                        .map(|block| block.key.entry_id())
                        .or_else(|| {
                            message_nodes
                                .iter()
                                .find(|node| {
                                    cursor.line >= node.start_line && cursor.line < node.end_line
                                })
                                .map(|node| node.key.entry_id())
                        })
                })
                .or_else(|| message_nodes.first().map(|node| node.key.entry_id()))
        };

        let current_ordinal = current_entry_id
            .and_then(|entry_id| match entry_id {
                agena_tui_transcript::TranscriptEntryId::StoredMessage(id) => self
                    .parts
                    .iter()
                    .find(|part| part.part_id == id || part.message_id == Some(id))
                    .and_then(|part| part.user_message_ordinal),
                _ => None,
            })
            .or_else(|| {
                self.parts
                    .iter()
                    .find_map(|part| part.user_message_ordinal)
            });

        let target_ordinal = current_ordinal
            .filter(|ordinal| *ordinal > 1)
            .map(|ordinal| ordinal - 1);
        if current_entry_id.is_none() && target_ordinal.is_none() {
            return None;
        }
        Some(crate::PendingNavTarget {
            user_message_ordinal: target_ordinal,
            previous_before_entry_id: current_entry_id,
            screen_row: CROSS_PAGE_NAV_SCREEN_ROW,
        })
    }
}

pub(super) fn message_target_line(
    rendered: &RenderedTranscript,
    message: &RenderedTranscriptNode,
) -> usize {
    // A folded assistant reply begins with a synthetic activity summary
    // ("N older parts hidden"). Message jumps should land on the newest
    // visible real part instead of making Ctrl+J/K stop on that expansion
    // affordance.
    let target_part = rendered.nodes.iter().rev().find(|node| {
        !node.key.is_entry_container()
            && node.key.entry_id() == message.key.entry_id()
            && !matches!(
                node.key,
                TranscriptNodeKey::ActivitySummary { .. }
                    | TranscriptNodeKey::ActivitySection { .. }
            )
    });
    target_part
        .and_then(|node| {
            (node.start_line..node.end_line)
                .find(|line| transcript_rendered_line_is_focusable(rendered, *line))
        })
        // If every real part is hidden, use the message header; never use the
        // folded summary as a Ctrl+J/K destination.
        .unwrap_or(message.start_line)
}
