//! Visual focus, text selection, Vim text objects, viewport scrolling, and pointer interaction.

use super::*;

impl TranscriptState {
    pub(crate) fn ensure_visual_focus(&mut self, width: u16, height: u16) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            self.viewport.top = 0;
            self.viewport.follow_tail = true;
            return;
        }
        if self.viewport.follow_tail {
            let last_line = self.focusable_line_near(width, total_lines.saturating_sub(1), false);
            self.viewport.top = self.max_scroll(width, height);
            if let Some(cursor) = self.interaction.cursor.clone()
                && cursor.line == last_line
            {
                self.install_cursor_at_column(
                    width,
                    height,
                    last_line,
                    cursor.column,
                    cursor.preferred_column,
                    cursor.block_cursor,
                    false,
                );
            } else {
                self.install_cursor(width, height, last_line, None, false);
            }
            self.viewport.follow_tail = true;
            return;
        }

        self.viewport.top = self.viewport.top.min(self.max_scroll(width, height));
        self.reconcile_cursor_anchor(width, height);
        if self.interaction.cursor.is_none() {
            let target = self.focusable_line_near(width, self.viewport.top, true);
            self.install_cursor(width, height, target, None, false);
        }
        let preferred_row = self
            .interaction
            .cursor
            .as_ref()
            .map(|cursor| cursor.preferred_screen_row)
            .unwrap_or(0);
        self.reveal_current_cursor(
            width,
            height,
            TranscriptRevealPolicy::PreserveScreenRow(preferred_row),
        );
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn interaction_line(&self) -> Option<usize> {
        self.interaction.cursor.as_ref().map(|cursor| cursor.line)
    }

    pub(crate) fn cursor_text_position(&mut self, width: u16) -> Option<TranscriptTextPosition> {
        let cursor = self.interaction.cursor.clone()?;
        Some(self.cursor_character_start(width, &cursor))
    }

    /// Operator commands such as `yw` and `Y` preserve the normal-mode
    /// cursor. This restores the original grapheme after copying while the
    /// copied Visual geometry remains available to `gv`.
    pub(crate) fn restore_cursor_text_position(
        &mut self,
        width: u16,
        height: u16,
        position: TranscriptTextPosition,
    ) {
        self.set_cursor_position_with_reveal(
            width,
            height,
            position.line,
            position.column,
            position.column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    pub(crate) fn navigation_cursor_line(&self) -> Option<usize> {
        self.interaction_line()
    }

    /// Terminal-cell range occupied by the one grapheme under the normal-mode
    /// cursor. Explicit block selection remains a separate interaction and
    /// therefore deliberately has no character range.
    pub(crate) fn cursor_cell_range(&mut self, width: u16) -> Option<(usize, Range<usize>)> {
        let cursor = self.interaction.cursor.as_ref()?;
        if cursor.block_cursor.is_some() {
            return None;
        }
        let line = cursor.line;
        let column = cursor.column;
        let rendered = self.rendered(width);
        let rendered_line = rendered.lines.get(line)?;
        Some((line, transcript_cursor_cell_range(rendered_line, column)))
    }

    pub(super) fn cursor_character_start(
        &mut self,
        width: u16,
        cursor: &TranscriptCursor,
    ) -> TranscriptTextPosition {
        let column = self
            .rendered(width)
            .lines
            .get(cursor.line)
            .map(|line| transcript_cursor_column_for_line(line, cursor.column))
            .unwrap_or_default();
        TranscriptTextPosition {
            line: cursor.line,
            column,
        }
    }

    pub(super) fn refresh_visual_selection(&mut self, width: u16) {
        let Some(mode) = self.interaction.visual_selection else {
            return;
        };
        let Some(anchor) = self.interaction.visual_anchor else {
            self.interaction.text_selection = None;
            self.interaction.visual_selection = None;
            return;
        };
        let Some(cursor) = self.interaction.cursor.clone() else {
            self.interaction.text_selection = None;
            self.interaction.visual_selection = None;
            self.interaction.visual_anchor = None;
            return;
        };
        let selection = {
            let rendered = self.rendered(width);
            let cursor_range = rendered
                .lines
                .get(cursor.line)
                .map(|line| transcript_cursor_cell_range(line, cursor.column))
                .unwrap_or(0..1);
            match mode {
                TranscriptVisualSelectionMode::Character => TranscriptTextSelection {
                    anchor,
                    head: TranscriptTextPosition {
                        line: cursor.line,
                        column: cursor_range.end.saturating_sub(1),
                    },
                },
                TranscriptVisualSelectionMode::Line if cursor.line >= anchor.line => {
                    TranscriptTextSelection {
                        anchor: TranscriptTextPosition {
                            line: anchor.line,
                            column: 0,
                        },
                        head: TranscriptTextPosition {
                            line: cursor.line,
                            column: usize::MAX,
                        },
                    }
                }
                TranscriptVisualSelectionMode::Line => TranscriptTextSelection {
                    anchor: TranscriptTextPosition {
                        line: anchor.line,
                        column: usize::MAX,
                    },
                    head: TranscriptTextPosition {
                        line: cursor.line,
                        column: 0,
                    },
                },
                TranscriptVisualSelectionMode::Block => {
                    self.interaction.text_selection = None;
                    self.viewport.follow_tail = false;
                    return;
                }
            }
        };
        let selection = {
            let rendered = self.rendered(width);
            normalize_transcript_text_selection(
                selection,
                rendered.lines.as_slice(),
                rendered.nodes.as_slice(),
                rendered.line_nodes.as_slice(),
            )
        };
        self.interaction.text_selection = Some(selection);
        self.viewport.follow_tail = false;
    }

    pub(super) fn visual_selection_state(
        &self,
    ) -> Option<(TranscriptVisualSelectionMode, TranscriptTextPosition)> {
        self.interaction
            .visual_selection
            .zip(self.interaction.visual_anchor)
    }

    pub(super) fn restore_visual_selection(
        &mut self,
        width: u16,
        visual: Option<(TranscriptVisualSelectionMode, TranscriptTextPosition)>,
    ) {
        if let Some((mode, anchor)) = visual {
            self.interaction.visual_selection = Some(mode);
            self.interaction.visual_anchor = Some(anchor);
            self.refresh_visual_selection(width);
        }
    }

    pub(super) fn remember_visual_selection(&mut self, width: u16) {
        let Some(mode) = self.interaction.visual_selection else {
            return;
        };
        let Some(anchor) = self.interaction.visual_anchor else {
            return;
        };
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        self.interaction.last_visual_selection = Some(TranscriptVisualSelectionSnapshot {
            mode,
            anchor,
            head: self.cursor_character_start(width, &cursor),
        });
    }

    pub(crate) fn current_selected_line_text(&mut self, width: u16) -> Option<String> {
        let cursor = self.interaction.cursor.as_ref()?;
        if cursor.block_cursor.is_some() {
            return None;
        }
        let cursor_line = cursor.line;
        let rendered = self.rendered(width);
        if rendered
            .line_nodes
            .get(cursor_line)
            .and_then(|index| *index)
            .and_then(|index| rendered.nodes.get(index))
            .is_some_and(|node| node.atomic)
        {
            return None;
        }
        let line = rendered.lines.get(cursor_line)?;
        if line.navigation_unit.is_some() {
            return Some(line.navigation_copy_text.to_string());
        }
        (!line.copy_text.is_empty()).then(|| line.copy_text.clone())
    }

    pub(crate) fn has_navigation_target(&self) -> bool {
        self.interaction.cursor.is_some()
    }

    pub(crate) fn text_selection(&self) -> Option<TranscriptTextSelection> {
        self.interaction.text_selection
    }

    pub(crate) fn has_active_text_selection(&self) -> bool {
        self.text_selection().is_some() || self.has_visual_selection()
    }

    /// Cell ranges for the active pointer or Visual selection. A block Visual
    /// selection is rectangular, so it cannot be represented by the linear
    /// `TranscriptTextSelection` used for pointer ranges.
    pub(crate) fn selection_cell_ranges(&mut self, width: u16) -> Vec<Option<Range<usize>>> {
        let line_count = self.rendered(width).lines.len();
        self.selection_cell_ranges_in(width, 0..line_count)
    }

    /// Only paint the visible window. Copying an explicit selection may still
    /// request all rows, but idle redraw must not allocate one range per row
    /// of a potentially very long loaded transcript.
    pub(crate) fn selection_cell_ranges_in(
        &mut self,
        width: u16,
        visible: Range<usize>,
    ) -> Vec<Option<Range<usize>>> {
        let line_count = self.rendered(width).lines.len();
        let start = visible.start.min(line_count);
        let visible = start..visible.end.min(line_count).max(start);
        if self.interaction.visual_selection != Some(TranscriptVisualSelectionMode::Block) {
            return visible
                .map(|line| {
                    self.interaction
                        .text_selection
                        .and_then(|selection| selection.cell_range_for_line(line))
                })
                .collect();
        }
        let Some(anchor) = self.interaction.visual_anchor else {
            return vec![None; visible.len()];
        };
        let Some(cursor) = self.interaction.cursor.clone() else {
            return vec![None; visible.len()];
        };
        let cursor_range = self
            .rendered(width)
            .lines
            .get(cursor.line)
            .map(|line| transcript_cursor_cell_range(line, cursor.column))
            .unwrap_or(0..1);
        let start_line = anchor.line.min(cursor.line);
        let end_line = anchor
            .line
            .max(cursor.line)
            .min(line_count.saturating_sub(1));
        let start_column = anchor.column.min(cursor_range.start);
        let end_column = anchor
            .column
            .max(cursor_range.end.saturating_sub(1))
            .saturating_add(1);
        visible
            .map(|line| {
                (line >= start_line && line <= end_line).then_some(start_column..end_column)
            })
            .collect()
    }

    pub(crate) fn selected_text(&mut self, width: u16) -> Option<String> {
        if self.interaction.visual_selection == Some(TranscriptVisualSelectionMode::Block) {
            let ranges = self.selection_cell_ranges(width);
            let rendered = self.rendered(width);
            let fragments = ranges
                .into_iter()
                .enumerate()
                .filter_map(|(line, range)| {
                    let range = range?;
                    let selection = TranscriptTextSelection {
                        anchor: TranscriptTextPosition {
                            line,
                            column: range.start,
                        },
                        head: TranscriptTextPosition {
                            line,
                            column: range.end.saturating_sub(1),
                        },
                    };
                    Some(transcript_text_selection_text(
                        rendered.lines.as_slice(),
                        rendered.nodes.as_slice(),
                        rendered.line_nodes.as_slice(),
                        selection,
                    ))
                })
                .collect::<Vec<_>>();
            return (!fragments.is_empty()).then(|| fragments.join("\n"));
        }

        let selection = self.text_selection()?;
        let rendered = self.rendered(width);
        Some(transcript_text_selection_text(
            rendered.lines.as_slice(),
            rendered.nodes.as_slice(),
            rendered.line_nodes.as_slice(),
            selection,
        ))
    }

    pub(crate) fn has_visual_selection(&self) -> bool {
        self.interaction.visual_selection.is_some()
    }

    /// Enter, switch, or leave Vim-style visual selection. Pointer ranges are
    /// intentionally replaced here: `v` and `V` always begin from the live
    /// keyboard cursor rather than from an earlier drag endpoint.
    pub(crate) fn toggle_visual_selection(
        &mut self,
        width: u16,
        height: u16,
        mode: TranscriptVisualSelectionMode,
    ) {
        self.ensure_visual_focus(width, height);
        if self.interaction.visual_selection == Some(mode) {
            self.cancel_text_selection(width, height);
            return;
        }

        if self
            .interaction
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.block_cursor.is_some())
        {
            let cursor = self
                .interaction
                .cursor
                .clone()
                .expect("block cursor was checked above");
            self.install_cursor_at_column(
                width,
                height,
                cursor.line,
                cursor.column,
                cursor.preferred_column,
                None,
                true,
            );
        }

        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let anchor = self
            .interaction
            .visual_anchor
            .unwrap_or_else(|| self.cursor_character_start(width, &cursor));
        self.interaction.visual_selection = Some(mode);
        self.interaction.visual_anchor = Some(anchor);
        self.refresh_visual_selection(width);
    }

    /// Vim's `o`: exchange the fixed and active ends of the current Visual
    /// selection so subsequent motions grow from the other side.
    pub(crate) fn swap_visual_selection_endpoint(&mut self, width: u16, height: u16) {
        let Some((mode, anchor)) = self.visual_selection_state() else {
            return;
        };
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let head = self.cursor_character_start(width, &cursor);
        self.install_cursor_at_column(
            width,
            height,
            anchor.line,
            anchor.column,
            anchor.column,
            None,
            false,
        );
        self.interaction.visual_selection = Some(mode);
        self.interaction.visual_anchor = Some(head);
        self.refresh_visual_selection(width);
    }

    /// Vim's block-Visual `O`: retain the same rectangle while moving the
    /// active cursor to the other corner.
    pub(crate) fn swap_visual_block_corner(&mut self, width: u16, height: u16) {
        if self.interaction.visual_selection != Some(TranscriptVisualSelectionMode::Block) {
            self.swap_visual_selection_endpoint(width, height);
            return;
        }
        let Some(anchor) = self.interaction.visual_anchor else {
            return;
        };
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let head = self.cursor_character_start(width, &cursor);
        self.install_cursor_at_column(
            width,
            height,
            head.line,
            anchor.column,
            anchor.column,
            None,
            false,
        );
        self.interaction.visual_anchor = Some(TranscriptTextPosition {
            line: anchor.line,
            column: head.column,
        });
        self.refresh_visual_selection(width);
    }

    /// Restore the last exited keyboard Visual selection (`gv`), including a
    /// rectangular block selection.
    pub(crate) fn reselect_last_visual_selection(&mut self, width: u16, height: u16) {
        let Some(snapshot) = self.interaction.last_visual_selection else {
            return;
        };
        self.ensure_visual_focus(width, height);
        self.install_cursor_at_column(
            width,
            height,
            snapshot.head.line,
            snapshot.head.column,
            snapshot.head.column,
            None,
            true,
        );
        self.interaction.visual_selection = Some(snapshot.mode);
        self.interaction.visual_anchor = Some(snapshot.anchor);
        self.refresh_visual_selection(width);
    }

    /// Select the semantic Markdown block or whole message underneath the
    /// cursor. These are Transcript-local Vim text objects used by `vam`,
    /// `vim`, `yam`, `yim`, `vaM`, `viM`, `yaM`, and `yiM`.
    pub(crate) fn select_current_text_object(
        &mut self,
        width: u16,
        height: u16,
        message: bool,
    ) -> bool {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return false;
        };
        let range = {
            let rendered = self.rendered(width);
            if message {
                let message_id = rendered
                    .line_nodes
                    .get(cursor.line)
                    .and_then(|index| *index)
                    .and_then(|index| rendered.nodes.get(index))
                    .map(|node| node.key.entry_id())
                    .or_else(|| {
                        rendered
                            .nodes
                            .iter()
                            .find(|node| {
                                node.key.is_entry_container()
                                    && cursor.line >= node.start_line
                                    && cursor.line < node.end_line
                            })
                            .map(|node| node.key.entry_id())
                    });
                message_id.and_then(|message_id| {
                    rendered
                        .nodes
                        .iter()
                        .find(|node| {
                            node.key.is_entry_container() && node.key.entry_id() == message_id
                        })
                        .and_then(|node| {
                            transcript_node_highlight_range(rendered.nodes.as_slice(), &node.key)
                        })
                })
            } else {
                rendered
                    .line_nodes
                    .get(cursor.line)
                    .and_then(|index| *index)
                    .and_then(|index| rendered.nodes.get(index))
                    .filter(|node| matches!(node.key, TranscriptNodeKey::MarkdownBlock { .. }))
                    .map(|node| node.start_line..node.end_line)
            }
        };
        let Some(range) = range.filter(|range| range.start < range.end) else {
            return false;
        };
        let last_line = range.end.saturating_sub(1);
        self.install_cursor_at_column(width, height, last_line, usize::MAX, usize::MAX, None, true);
        self.interaction.visual_selection = Some(TranscriptVisualSelectionMode::Line);
        self.interaction.visual_anchor = Some(TranscriptTextPosition {
            line: range.start,
            column: 0,
        });
        self.refresh_visual_selection(width);
        true
    }

    /// Vim's `iw`/`aw` on the current rendered text row. `aw` includes the
    /// following whitespace when present, otherwise the preceding whitespace.
    pub(crate) fn select_current_word_text_object(
        &mut self,
        width: u16,
        height: u16,
        around: bool,
    ) -> bool {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return false;
        };
        let range = {
            let rendered = self.rendered(width);
            let Some(line) = rendered.lines.get(cursor.line) else {
                return false;
            };
            let graphemes = transcript_cursor_graphemes(line);
            let Some(mut current) = graphemes
                .iter()
                .position(|(range, _)| range.contains(&cursor.column))
                .or_else(|| {
                    graphemes
                        .iter()
                        .rposition(|(range, _)| range.start <= cursor.column)
                })
            else {
                return false;
            };
            while current < graphemes.len()
                && transcript_word_class(graphemes[current].1.as_str(), false)
                    == TranscriptWordClass::WHITESPACE
            {
                current = current.saturating_add(1);
            }
            if current == graphemes.len() {
                return false;
            }
            let class = transcript_word_class(graphemes[current].1.as_str(), false);
            let mut start = current;
            while start > 0
                && transcript_word_class(graphemes[start.saturating_sub(1)].1.as_str(), false)
                    == class
            {
                start = start.saturating_sub(1);
            }
            let mut end = current;
            while end.saturating_add(1) < graphemes.len()
                && transcript_word_class(graphemes[end.saturating_add(1)].1.as_str(), false)
                    == class
            {
                end = end.saturating_add(1);
            }
            if around {
                let word_end = end;
                let mut after = end.saturating_add(1);
                while after < graphemes.len()
                    && transcript_word_class(graphemes[after].1.as_str(), false)
                        == TranscriptWordClass::WHITESPACE
                {
                    end = after;
                    after = after.saturating_add(1);
                }
                if end == word_end {
                    while start > 0
                        && transcript_word_class(
                            graphemes[start.saturating_sub(1)].1.as_str(),
                            false,
                        ) == TranscriptWordClass::WHITESPACE
                    {
                        start = start.saturating_sub(1);
                    }
                }
            }
            (graphemes[start].0.start, graphemes[end].0.start)
        };
        self.install_cursor_at_column(width, height, cursor.line, range.1, range.1, None, true);
        self.interaction.visual_selection = Some(TranscriptVisualSelectionMode::Character);
        self.interaction.visual_anchor = Some(TranscriptTextPosition {
            line: cursor.line,
            column: range.0,
        });
        self.refresh_visual_selection(width);
        true
    }

    /// Vim's `ip`/`ap` is projected onto the enclosing Markdown paragraph.
    /// Transcript blocks already omit card chrome and blank layout rows, so
    /// the inner and around clipboard projections are intentionally equal.
    pub(crate) fn select_current_paragraph_text_object(
        &mut self,
        width: u16,
        height: u16,
        _around: bool,
    ) -> bool {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return false;
        };
        let is_paragraph = {
            let rendered = self.rendered(width);
            rendered
                .line_nodes
                .get(cursor.line)
                .and_then(|index| *index)
                .and_then(|index| rendered.nodes.get(index))
                .is_some_and(|node| node.kind == TranscriptNodeKind::MarkdownParagraph)
        };
        is_paragraph && self.select_current_text_object(width, height, false)
    }

    pub(super) fn navigation_parts(&self) -> Option<(usize, Option<TranscriptBlockCursor>)> {
        self.interaction
            .cursor
            .as_ref()
            .map(|cursor| (cursor.line, cursor.block_cursor.clone()))
    }

    pub(crate) fn clamp_scroll(&mut self, width: u16, height: u16) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            self.viewport.top = 0;
            self.viewport.follow_tail = true;
            return;
        }
        // While the user is following the tail, content that arrived through a
        // full-state merge (periodic refresh, session load, turn submission)
        // must keep the viewport pinned to the bottom. The navigation cursor
        // can be stale relative to the newly appended lines, so running
        // sync_follow_tail on the old cursor below would cancel follow mode
        // before ensure_visual_focus gets a chance to scroll.
        if self.viewport.follow_tail {
            self.scroll_to_bottom(width, height);
            return;
        }
        self.viewport.top = self.viewport.top.min(self.max_scroll(width, height));
        self.reconcile_cursor_anchor(width, height);
        let last_line = total_lines.saturating_sub(1);
        if let Some(selection) = &mut self.interaction.text_selection {
            selection.anchor.line = selection.anchor.line.min(last_line);
            selection.head.line = selection.head.line.min(last_line);
        }
        if let Some(anchor) = &mut self.interaction.visual_anchor {
            anchor.line = anchor.line.min(last_line);
        }
        if let Some(selection) = &mut self.interaction.last_visual_selection {
            selection.anchor.line = selection.anchor.line.min(last_line);
            selection.head.line = selection.head.line.min(last_line);
        }
        if self.interaction.cursor.is_none() {
            let target = self.focusable_line_near(width, self.viewport.top, true);
            self.install_cursor(width, height, target, None, false);
        }
        let preferred_row = self
            .interaction
            .cursor
            .as_ref()
            .map(|cursor| cursor.preferred_screen_row)
            .unwrap_or(0);
        self.reveal_current_cursor(
            width,
            height,
            TranscriptRevealPolicy::PreserveScreenRow(preferred_row),
        );
        self.sync_follow_tail(width.max(1), height.max(1));
    }

    pub(crate) fn scroll_to_bottom(&mut self, width: u16, height: u16) {
        self.push_jump_mark(width);
        self.pending_viewport_anchor = None;
        self.pending_nav_target = None;
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            self.viewport.top = 0;
            self.viewport.follow_tail = true;
            return;
        }
        let visual = self.visual_selection_state();
        let target = self.focusable_line_near(width, total_lines.saturating_sub(1), false);
        self.install_cursor(width, height, target, None, true);
        self.viewport.top = self.max_scroll(width, height);
        self.refresh_cursor_screen_row(height);
        self.restore_visual_selection(width, visual);
        self.viewport.follow_tail = true;
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn scroll_to_top(&mut self, width: u16, height: u16) {
        self.push_jump_mark(width);
        self.pending_viewport_anchor = None;
        self.pending_nav_target = None;
        if self.rendered(width).lines.is_empty() {
            self.interaction = TranscriptInteraction::default();
            return;
        }
        let visual = self.visual_selection_state();
        let target = self.focusable_line_near(width, 0, true);
        self.install_cursor(width, height, target, None, true);
        self.viewport.top = 0;
        self.refresh_cursor_screen_row(height);
        self.restore_visual_selection(width, visual);
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn move_cursor_by_wheel(&mut self, width: u16, height: u16, delta: isize) {
        self.ensure_visual_focus(width, height);
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let cursor_line = cursor.line;
        let screen_row = cursor_line.saturating_sub(self.viewport.top);
        let direction = if delta.is_negative() {
            TranscriptMoveDirection::Up
        } else {
            TranscriptMoveDirection::Down
        };
        let target =
            self.focusable_line_after_steps(width, cursor_line, direction, delta.unsigned_abs());
        self.set_cursor_position_with_reveal(
            width,
            height,
            target,
            cursor.preferred_column,
            cursor.preferred_column,
            TranscriptRevealPolicy::PreserveScreenRow(screen_row),
        );
    }

    pub(crate) fn relocate_cursor_from_scrollbar(
        &mut self,
        width: u16,
        height: u16,
        requested_top: usize,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            return;
        }
        let visible = usize::from(height.max(1));
        let target_top = requested_top.min(total_lines.saturating_sub(visible));
        let direction = if target_top < self.viewport.top {
            TranscriptMoveDirection::Up
        } else {
            TranscriptMoveDirection::Down
        };
        let inset = usize::from(visible > 2);
        let raw_line = match direction {
            TranscriptMoveDirection::Down => target_top.saturating_add(inset),
            TranscriptMoveDirection::Up => target_top
                .saturating_add(visible.saturating_sub(1).saturating_sub(inset))
                .min(total_lines.saturating_sub(1)),
        };
        let line = self.focusable_line_in_viewport(width, target_top, visible, raw_line, direction);
        self.install_cursor(width, height, line, None, true);
        self.viewport.reduce(TranscriptAction::ScrollTo(target_top));
        self.refresh_cursor_screen_row(height);
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn scroll_text_selection_viewport_by(
        &mut self,
        width: u16,
        height: u16,
        delta: isize,
    ) {
        let max_scroll = self.max_scroll(width, height);
        let top = if delta.is_negative() {
            self.viewport.top.saturating_sub(delta.unsigned_abs())
        } else {
            self.viewport
                .top
                .saturating_add(delta as usize)
                .min(max_scroll)
        };
        self.viewport.reduce(TranscriptAction::ScrollTo(top));
    }

    pub(crate) fn move_cursor_by_page(&mut self, width: u16, height: u16, forward: bool) {
        self.move_cursor_by_distance(width, height, usize::from(height.max(1)), forward);
    }

    pub(crate) fn move_cursor_by_half_page(&mut self, width: u16, height: u16, forward: bool) {
        let distance = usize::from(height.max(1)).saturating_add(1) / 2;
        self.move_cursor_by_distance(width, height, distance, forward);
    }

    /// Record the current cursor location as the newest entry in the Vim-style
    /// jump list. Called immediately before large navigation jumps (pages,
    /// halves, message jumps, search hits, `gg`/`G`) so `Ctrl+O` can step back
    /// to the origin. A new jump discards any redo tail, matching Vim.
    pub(crate) fn push_jump_mark(&mut self, width: u16) {
        const MAX_JUMP_HISTORY: usize = 100;
        let Some(position) = self.cursor_text_position(width) else {
            return;
        };
        if self.jump_history_index.saturating_add(1) < self.jump_history.len() {
            self.jump_history.truncate(self.jump_history_index + 1);
        }
        if self
            .jump_history
            .last()
            .is_some_and(|last| *last == position)
        {
            return;
        }
        self.jump_history.push(position);
        if self.jump_history.len() > MAX_JUMP_HISTORY {
            self.jump_history.remove(0);
        }
        self.jump_history_index = self.jump_history.len().saturating_sub(1);
    }

    /// Vim's `Ctrl+O`: step backward through the transcript jump list. If the
    /// user moved manually since the last jump, the current position is folded
    /// into the list first so the first press still goes somewhere useful.
    pub(crate) fn jump_backward(&mut self, width: u16, height: u16) {
        if self.jump_history.is_empty() {
            return;
        }
        let Some(position) = self.cursor_text_position(width) else {
            return;
        };
        if self.jump_history[self.jump_history_index] != position {
            self.push_jump_mark(width);
        }
        if self.jump_history_index == 0 {
            return;
        }
        self.jump_history_index -= 1;
        self.jump_to_position(width, height, self.jump_history[self.jump_history_index]);
    }

    /// Vim's `Ctrl+I`: step forward through the transcript jump list.
    pub(crate) fn jump_forward(&mut self, width: u16, height: u16) {
        if self.jump_history.is_empty() {
            return;
        }
        let Some(position) = self.cursor_text_position(width) else {
            return;
        };
        if self.jump_history[self.jump_history_index] != position {
            self.push_jump_mark(width);
            return;
        }
        if self.jump_history_index.saturating_add(1) >= self.jump_history.len() {
            return;
        }
        self.jump_history_index += 1;
        self.jump_to_position(width, height, self.jump_history[self.jump_history_index]);
    }

    pub(super) fn jump_to_position(
        &mut self,
        width: u16,
        height: u16,
        target: TranscriptTextPosition,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            return;
        }
        self.set_cursor_position_with_reveal(
            width,
            height,
            target.line.min(total_lines.saturating_sub(1)),
            target.column,
            target.column,
            TranscriptRevealPolicy::Center,
        );
    }

    /// Vim's `Ctrl+E` / `Ctrl+Y`: scroll the viewport one rendered row while
    /// keeping the cursor as still as possible. When the scroll pushes the
    /// cursor outside the new visible window, the cursor is relocated to the
    /// nearest visible focusable row (Vim's top/bottom edge behavior).
    pub(crate) fn scroll_viewport_by_lines(
        &mut self,
        width: u16,
        height: u16,
        forward: bool,
        count: usize,
    ) {
        self.ensure_visual_focus(width, height);
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            return;
        }
        let count = count.max(1);
        let max_scroll = self.max_scroll(width, height);
        let new_top = if forward {
            self.viewport.top.saturating_add(count).min(max_scroll)
        } else {
            self.viewport.top.saturating_sub(count)
        };
        if new_top == self.viewport.top {
            return;
        }
        self.viewport.top = new_top;
        self.viewport.follow_tail = false;
        let visible = usize::from(height.max(1));
        let last_visible = new_top
            .saturating_add(visible)
            .saturating_sub(1)
            .min(total_lines.saturating_sub(1));
        if let Some(cursor) = self.interaction.cursor.clone() {
            let target = if cursor.line < new_top {
                Some(self.focusable_line_near(width, new_top, true))
            } else if cursor.line > last_visible {
                Some(self.focusable_line_near(width, last_visible, false))
            } else {
                None
            };
            if let Some(target) = target {
                self.install_cursor_at_column(
                    width,
                    height,
                    target,
                    cursor.column,
                    cursor.preferred_column,
                    None,
                    false,
                );
            } else {
                self.refresh_cursor_screen_row(height);
            }
        }
        self.sync_follow_tail(width, height);
    }

    /// Vim's `gg`/`[count]G` destination. Transcript rows without selectable
    /// content are skipped, just as the rest of navigation skips borders and
    /// layout-only rows.
    pub(crate) fn move_cursor_to_visual_line_number(
        &mut self,
        width: u16,
        height: u16,
        line_number: Option<usize>,
    ) {
        self.push_jump_mark(width);
        self.ensure_visual_focus(width, height);
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            return;
        }
        let requested = line_number
            .unwrap_or(1)
            .saturating_sub(1)
            .min(total_lines.saturating_sub(1));
        let target = self.focusable_line_near(width, requested, true);
        self.set_cursor_position_with_reveal(
            width,
            height,
            target,
            0,
            0,
            TranscriptRevealPolicy::Minimal,
        );
    }

    pub(crate) fn pending_acp_user_inputs(
        &self,
    ) -> impl Iterator<
        Item = (
            agena_domain::ActivityId,
            &agena_api::resource::UserInputRequest,
        ),
    > {
        self.execution
            .iter()
            .flat_map(|execution| execution.session.state.pending_interactive_requests())
            .filter_map(|pending| {
                let request = pending.request.as_user_input()?;
                if Some(pending.session_id) != self.session_id
                    || request.source != agena_domain::UserInputSource::Host
                {
                    return None;
                }
                let id = request.request_id.strip_prefix("acp:")?.parse().ok()?;
                Some((id, request))
            })
    }

    pub(crate) fn acp_user_input_key(id: agena_domain::ActivityId) -> TranscriptNodeKey {
        TranscriptNodeKey::Activity {
            entry_id: agena_tui_transcript::TranscriptEntryId::SessionActivity(id),
            content_id: TranscriptContentId::Activity(id),
        }
    }

    /// Reveal the title and preserve expansion. Short parts fit in view; tall
    /// documents start at their title so the cursor is always visible.
    pub(crate) fn reveal_node_fully(&mut self, key: &TranscriptNodeKey, width: u16, height: u16) {
        let (start_line, total_lines) = {
            let rendered = self.rendered(width);
            let Some(node) = rendered.nodes.iter().find(|node| node.key == *key) else {
                return;
            };
            (node.start_line, rendered.lines.len())
        };
        if total_lines == 0 {
            return;
        }
        let max_scroll = self.max_scroll(width, height);
        let target_top = start_line.min(max_scroll);
        self.viewport.top = target_top;
        self.install_cursor_at_column(
            width,
            height,
            start_line.min(total_lines.saturating_sub(1)),
            0,
            0,
            None,
            true,
        );
        self.sync_follow_tail(width, height);
    }

    /// Vim's `H`, `M`, and `L`: move to the first nonblank character of the
    /// top, middle, or bottom selectable row in the current viewport.
    pub(crate) fn move_cursor_to_viewport_row(
        &mut self,
        width: u16,
        height: u16,
        row: TranscriptViewportRow,
    ) {
        self.ensure_visual_focus(width, height);
        let visible = usize::from(height.max(1));
        let target = match row {
            TranscriptViewportRow::Top => self.viewport.top,
            TranscriptViewportRow::Middle => self.viewport.top.saturating_add(visible / 2),
            TranscriptViewportRow::Bottom => {
                self.viewport.top.saturating_add(visible.saturating_sub(1))
            }
        };
        let direction = match row {
            TranscriptViewportRow::Bottom => TranscriptMoveDirection::Up,
            TranscriptViewportRow::Top | TranscriptViewportRow::Middle => {
                TranscriptMoveDirection::Down
            }
        };
        let target =
            self.focusable_line_in_viewport(width, self.viewport.top, visible, target, direction);
        let column = {
            let rendered = self.rendered(width);
            rendered
                .lines
                .get(target)
                .and_then(|line| {
                    transcript_cursor_graphemes(line)
                        .into_iter()
                        .find(|(_, grapheme)| !grapheme.chars().all(char::is_whitespace))
                        .map(|(range, _)| range.start)
                })
                .unwrap_or_default()
        };
        self.set_cursor_position_with_reveal(
            width,
            height,
            target,
            column,
            column,
            TranscriptRevealPolicy::Minimal,
        );
    }

    /// Vim's `zt`, `zz`, and `zb`. Unlike page motions these retain the
    /// current cursor target and merely change its placement in the viewport.
    pub(crate) fn place_cursor_in_viewport(
        &mut self,
        width: u16,
        height: u16,
        row: TranscriptViewportRow,
    ) {
        let Some(cursor) = self.interaction.cursor.as_ref() else {
            return;
        };
        let visible = usize::from(height.max(1));
        let offset = match row {
            TranscriptViewportRow::Top => 0,
            TranscriptViewportRow::Middle => visible / 2,
            TranscriptViewportRow::Bottom => visible.saturating_sub(1),
        };
        self.viewport.top = cursor
            .line
            .saturating_sub(offset)
            .min(self.max_scroll(width, height));
        self.refresh_cursor_screen_row(height);
        self.sync_follow_tail(width, height);
    }

    /// Move the viewport by `distance` rendered rows and place the cursor on
    /// the directional edge of the new viewport.
    ///
    /// The page is anchored to the viewport top rather than the cursor line.
    /// Anchoring to the cursor makes the jump size depend on the cursor's
    /// screen row: paging from the bottom of the window skips up to two
    /// pages per keypress, which is especially visible when an expanded
    /// Activity fills the viewport and the cursor sits deep inside it.
    pub(super) fn move_cursor_by_distance(
        &mut self,
        width: u16,
        height: u16,
        distance: usize,
        forward: bool,
    ) {
        self.push_jump_mark(width);
        self.ensure_visual_focus(width, height);
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            return;
        }
        let visible = usize::from(height.max(1));
        let max_scroll = total_lines.saturating_sub(visible);
        let direction = if forward {
            TranscriptMoveDirection::Down
        } else {
            TranscriptMoveDirection::Up
        };
        let new_top = if forward {
            self.viewport.top.saturating_add(distance).min(max_scroll)
        } else {
            self.viewport.top.saturating_sub(distance)
        };

        let line = if new_top != self.viewport.top {
            // Pick the directional edge of the new page. Landing on the final
            // (or first) focusable row when the page reaches the end (or start)
            // resumes tail-following instead of stranding the cursor at a
            // partially filled edge page.
            if forward && new_top == max_scroll {
                self.focusable_line_near(width, total_lines.saturating_sub(1), false)
            } else if !forward && new_top == 0 {
                self.focusable_line_near(width, 0, true)
            } else {
                let inset = usize::from(visible > 2);
                let raw_line = match direction {
                    TranscriptMoveDirection::Down => new_top.saturating_add(inset),
                    TranscriptMoveDirection::Up => new_top
                        .saturating_add(visible.saturating_sub(1).saturating_sub(inset))
                        .min(total_lines.saturating_sub(1)),
                };
                self.focusable_line_in_viewport(width, new_top, visible, raw_line, direction)
            }
        } else {
            // The viewport cannot move: either the whole transcript fits in
            // the window (few messages, short replies) or the document edge
            // is already reached. Still move the cursor by the page distance
            // so paging works on short transcripts, clamping to the document
            // boundary instead of freezing the cursor.
            let current = self
                .interaction
                .cursor
                .as_ref()
                .map(|cursor| cursor.line)
                .unwrap_or(0);
            let raw_line = if forward {
                current
                    .saturating_add(distance)
                    .min(total_lines.saturating_sub(1))
            } else {
                current.saturating_sub(distance)
            };
            self.focusable_line_near(width, raw_line, forward)
        };
        let column = self
            .interaction
            .cursor
            .as_ref()
            .map(|cursor| cursor.preferred_column)
            .unwrap_or(0);

        let visual = self.visual_selection_state();
        self.install_cursor_at_column(width, height, line, column, column, None, true);
        self.viewport.top = new_top;
        self.refresh_cursor_screen_row(height);
        self.restore_visual_selection(width, visual);
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn max_scroll(&mut self, width: u16, height: u16) -> usize {
        let visible = height.max(1) as usize;
        self.rendered(width).lines.len().saturating_sub(visible)
    }

    pub(super) fn set_cursor_line_with_reveal(
        &mut self,
        width: u16,
        height: u16,
        target: usize,
        reveal: TranscriptRevealPolicy,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            return;
        }
        let visual = self.visual_selection_state();
        self.install_cursor(
            width,
            height,
            target.min(total_lines.saturating_sub(1)),
            None,
            true,
        );
        self.reveal_current_cursor(width, height, reveal);
        self.restore_visual_selection(width, visual);
        self.sync_follow_tail(width, height);
    }

    pub(super) fn set_cursor_position_with_reveal(
        &mut self,
        width: u16,
        height: u16,
        target: usize,
        column: usize,
        preferred_column: usize,
        reveal: TranscriptRevealPolicy,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction = TranscriptInteraction::default();
            return;
        }
        let visual = self.visual_selection_state();
        self.install_cursor_at_column(
            width,
            height,
            target.min(total_lines.saturating_sub(1)),
            column,
            preferred_column,
            None,
            true,
        );
        self.reveal_current_cursor(width, height, reveal);
        self.restore_visual_selection(width, visual);
        self.sync_follow_tail(width, height);
    }

    /// Commit a raw terminal-cell range without changing the permanent
    /// navigation cursor. Only graphical/atomic endpoints are expanded;
    /// keyboard semantic rows such as code and table rows remain character
    /// selectable.
    pub(crate) fn set_text_selection(
        &mut self,
        width: u16,
        selection: TranscriptTextSelection,
    ) -> TranscriptTextSelection {
        let selection = {
            let rendered = self.rendered(width);
            normalize_transcript_text_selection(
                selection,
                rendered.lines.as_slice(),
                rendered.nodes.as_slice(),
                rendered.line_nodes.as_slice(),
            )
        };
        self.interaction.text_selection = Some(selection);
        self.interaction.visual_selection = None;
        self.interaction.visual_anchor = None;
        self.viewport.follow_tail = false;
        selection
    }

    pub(crate) fn cancel_text_selection(&mut self, width: u16, height: u16) {
        self.remember_visual_selection(width);
        self.interaction.text_selection = None;
        self.interaction.visual_selection = None;
        self.interaction.visual_anchor = None;
        self.reveal_current_cursor(width.max(1), height.max(1), TranscriptRevealPolicy::Minimal);
        self.sync_follow_tail(width.max(1), height.max(1));
    }

    pub(crate) fn select_pointer_line(
        &mut self,
        width: u16,
        height: u16,
        position: TranscriptTextPosition,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if position.line >= total_lines {
            return;
        }
        let atomic_node = {
            let rendered = self.rendered(width);
            rendered
                .line_nodes
                .get(position.line)
                .and_then(|index| *index)
                .filter(|index| rendered.nodes.get(*index).is_some_and(|node| node.atomic))
        };
        if let Some(node_index) = atomic_node {
            self.set_block_cursor(width, height, node_index, TranscriptMoveDirection::Down);
            return;
        }
        let line_is_focusable = {
            let rendered = self.rendered(width);
            transcript_rendered_line_is_focusable(rendered, position.line)
        };
        let line = if line_is_focusable {
            position.line
        } else {
            self.focusable_line_near(width, position.line, true)
        };
        self.install_cursor_at_column(
            width,
            height,
            line,
            position.column,
            position.column,
            None,
            true,
        );
        self.reveal_current_cursor(width, height, TranscriptRevealPolicy::Minimal);
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn select_pointer_block(
        &mut self,
        width: u16,
        height: u16,
        position: TranscriptTextPosition,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if position.line >= total_lines {
            return;
        }
        let node_index = {
            let rendered = self.rendered(width);
            rendered
                .line_nodes
                .get(position.line)
                .and_then(|value| *value)
                .or_else(|| {
                    rendered.nodes.iter().enumerate().find_map(|(index, node)| {
                        (node.key.is_entry_container()
                            && position.line >= node.start_line
                            && position.line < node.end_line)
                            .then_some(index)
                    })
                })
        };
        let block_cursor = node_index.and_then(|index| {
            self.rendered(width)
                .nodes
                .get(index)
                .map(|node| TranscriptBlockCursor {
                    key: node.key.clone(),
                    direction: TranscriptMoveDirection::Down,
                    mode: TranscriptBlockSelectionMode::Direct,
                })
        });
        let line_is_focusable = {
            let rendered = self.rendered(width);
            transcript_rendered_line_is_focusable(rendered, position.line)
        };
        let line = if line_is_focusable {
            position.line
        } else {
            self.focusable_line_near(width, position.line, true)
        };
        self.install_cursor(width, height, line, block_cursor, true);
        self.reveal_current_cursor(width, height, TranscriptRevealPolicy::Minimal);
        self.sync_follow_tail(width, height);
    }

    pub(super) fn install_cursor(
        &mut self,
        width: u16,
        height: u16,
        target: usize,
        block_cursor: Option<TranscriptBlockCursor>,
        clear_text_selection: bool,
    ) {
        self.install_cursor_at_column(
            width,
            height,
            target,
            0,
            0,
            block_cursor,
            clear_text_selection,
        );
    }

    pub(super) fn install_cursor_at_column(
        &mut self,
        width: u16,
        height: u16,
        target: usize,
        requested_column: usize,
        preferred_column: usize,
        block_cursor: Option<TranscriptBlockCursor>,
        clear_text_selection: bool,
    ) {
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction.cursor = None;
            return;
        }
        let line = target.min(total_lines.saturating_sub(1));
        let atomic = block_cursor.is_none() && !self.has_visual_selection();
        let (anchor, column) = {
            let rendered = self.rendered(width);
            let anchor = rendered
                .line_nodes
                .get(line)
                .and_then(|index| *index)
                .and_then(|index| rendered.nodes.get(index))
                .map(|node| TranscriptCursorAnchor {
                    key: node.key.clone(),
                    line_offset: line.saturating_sub(node.start_line),
                    action: atomic
                        .then(|| {
                            rendered.lines.get(line).and_then(|row| {
                                row.controls
                                    .iter()
                                    .filter(|control| control.enabled)
                                    .min_by_key(|control| {
                                        if requested_column < control.columns.start {
                                            control.columns.start - requested_column
                                        } else {
                                            requested_column.saturating_sub(
                                                control.columns.end.saturating_sub(1),
                                            )
                                        }
                                    })
                                    .map(|control| control.action.clone())
                            })
                        })
                        .flatten(),
                });
            let column = rendered
                .lines
                .get(line)
                .map(|line| transcript_cursor_column_for_line(line, requested_column))
                .unwrap_or_default();
            (anchor, column)
        };
        let preferred_screen_row = line
            .saturating_sub(self.viewport.top)
            .min(usize::from(height.max(1)).saturating_sub(1));
        self.interaction.cursor = Some(TranscriptCursor {
            line,
            column,
            preferred_column,
            anchor,
            block_cursor,
            preferred_screen_row,
        });
        if clear_text_selection {
            self.interaction.text_selection = None;
            self.interaction.visual_selection = None;
            self.interaction.visual_anchor = None;
        }
    }

    pub(super) fn reconcile_cursor_anchor(&mut self, width: u16, height: u16) {
        let Some(cursor) = self.interaction.cursor.clone() else {
            return;
        };
        let total_lines = self.rendered(width).lines.len();
        if total_lines == 0 {
            self.interaction.cursor = None;
            return;
        }
        let visual = self.has_visual_selection();
        let (line, column, block_cursor) = {
            let rendered = self.rendered(width);
            let action_target = cursor
                .anchor
                .as_ref()
                .filter(|_| !visual)
                .and_then(|anchor| anchor.action.as_ref())
                .and_then(|action| {
                    rendered
                        .lines
                        .iter()
                        .enumerate()
                        .filter_map(|(line, row)| {
                            row.controls
                                .iter()
                                .find(|control| control.enabled && &control.action == action)
                                .map(|control| (line, control.columns.start))
                        })
                        .min_by_key(|(line, _)| {
                            if matches!(
                                action,
                                agena_tui_transcript::TranscriptControlAction::InlineUi(_)
                            ) {
                                line.abs_diff(cursor.line)
                            } else {
                                *line
                            }
                        })
                });
            let line = cursor
                .anchor
                .as_ref()
                .and_then(|anchor| {
                    rendered
                        .nodes
                        .iter()
                        .find(|node| node.key == anchor.key)
                        .map(|node| {
                            node.start_line.saturating_add(
                                anchor.line_offset.min(
                                    node.end_line
                                        .saturating_sub(node.start_line)
                                        .saturating_sub(1),
                                ),
                            )
                        })
                })
                .unwrap_or(cursor.line.min(total_lines.saturating_sub(1)));
            let block_cursor = cursor
                .block_cursor
                .filter(|block| rendered.nodes.iter().any(|node| node.key == block.key));
            let (line, column) = action_target.unwrap_or((line, cursor.column));
            (line, column, block_cursor)
        };
        self.install_cursor_at_column(
            width,
            height,
            line,
            column,
            cursor.preferred_column,
            block_cursor,
            false,
        );
        if let Some(current) = &mut self.interaction.cursor {
            current.preferred_screen_row = cursor
                .preferred_screen_row
                .min(usize::from(height.max(1)).saturating_sub(1));
        }
    }

    pub(super) fn reveal_current_cursor(
        &mut self,
        width: u16,
        height: u16,
        policy: TranscriptRevealPolicy,
    ) {
        let Some(cursor) = self.interaction.cursor.as_ref() else {
            return;
        };
        let line = cursor.line;
        let visible = usize::from(height.max(1));
        let max_scroll = self.max_scroll(width, height);
        let target_top = match policy {
            TranscriptRevealPolicy::Minimal if line < self.viewport.top => line,
            TranscriptRevealPolicy::Minimal
                if line >= self.viewport.top.saturating_add(visible) =>
            {
                line.saturating_add(1).saturating_sub(visible)
            }
            TranscriptRevealPolicy::Minimal => self.viewport.top,
            TranscriptRevealPolicy::PreserveScreenRow(row) => line.saturating_sub(row),
            TranscriptRevealPolicy::Center => line.saturating_sub(visible / 2),
        };
        self.viewport.top = target_top.min(max_scroll);
        self.refresh_cursor_screen_row(height);
    }

    pub(super) fn refresh_cursor_screen_row(&mut self, height: u16) {
        if let Some(cursor) = &mut self.interaction.cursor {
            cursor.preferred_screen_row = cursor
                .line
                .saturating_sub(self.viewport.top)
                .min(usize::from(height.max(1)).saturating_sub(1));
        }
    }

    pub(super) fn focusable_line_near(
        &mut self,
        width: u16,
        target: usize,
        prefer_after: bool,
    ) -> usize {
        let rendered = self.rendered(width);
        let last = rendered.lines.len().saturating_sub(1);
        let target = target.min(last);
        if prefer_after {
            (target..rendered.lines.len())
                .find(|line| transcript_rendered_line_is_focusable(rendered, *line))
                .or_else(|| {
                    (0..target)
                        .rev()
                        .find(|line| transcript_rendered_line_is_focusable(rendered, *line))
                })
        } else {
            (0..=target)
                .rev()
                .find(|line| transcript_rendered_line_is_focusable(rendered, *line))
                .or_else(|| {
                    (target.saturating_add(1)..rendered.lines.len())
                        .find(|line| transcript_rendered_line_is_focusable(rendered, *line))
                })
        }
        .unwrap_or(target)
    }

    pub(super) fn focusable_line_after_steps(
        &mut self,
        width: u16,
        start: usize,
        direction: TranscriptMoveDirection,
        count: usize,
    ) -> usize {
        let rendered = self.rendered(width);
        let mut line = start.min(rendered.lines.len().saturating_sub(1));
        for _ in 0..count {
            let next = match direction {
                TranscriptMoveDirection::Up => (0..line)
                    .rev()
                    .find(|candidate| transcript_rendered_line_is_focusable(rendered, *candidate)),
                TranscriptMoveDirection::Down => (line.saturating_add(1)..rendered.lines.len())
                    .find(|candidate| transcript_rendered_line_is_focusable(rendered, *candidate)),
            };
            let Some(next) = next else {
                break;
            };
            line = next;
        }
        line
    }

    pub(super) fn focusable_line_in_viewport(
        &mut self,
        width: u16,
        top: usize,
        visible: usize,
        target: usize,
        direction: TranscriptMoveDirection,
    ) -> usize {
        let follow_tail = self.viewport.follow_tail;
        let rendered = self.rendered(width);
        let view = agena_tui_transcript::project_view(
            &TranscriptViewport { top, follow_tail },
            rendered.lines.len(),
            visible,
        );
        view.visible
            .into_iter()
            .filter(|line| transcript_rendered_line_is_focusable(rendered, *line))
            .min_by_key(|line| {
                (
                    line.abs_diff(target),
                    usize::from(match direction {
                        TranscriptMoveDirection::Down => *line < target,
                        TranscriptMoveDirection::Up => *line > target,
                    }),
                )
            })
            .unwrap_or(target.min(rendered.lines.len().saturating_sub(1)))
    }

    pub(crate) fn current_cursor_node(&mut self, width: u16) -> Option<&RenderedTranscriptNode> {
        let node_index = self.current_highlighted_node_index(width)?;
        let rendered = self.rendered(width);
        rendered.nodes.get(node_index)
    }

    pub(crate) fn current_cursor_node_cloned(
        &mut self,
        width: u16,
    ) -> Option<RenderedTranscriptNode> {
        self.current_cursor_node(width).cloned()
    }

    /// Toggle one ordinary part detail, or reveal a requested number of older
    /// parts when the cursor is on a list fold marker. The count affects only
    /// list visibility; it never changes any real part's detail expansion. A
    /// Only the part headline toggles expansion; prose and actions keep their
    /// own Enter behavior.
    pub(crate) fn toggle_cursor_node_expansion_by(
        &mut self,
        width: u16,
        height: u16,
        _reveal_count: Option<usize>,
    ) -> Option<(TranscriptNodeKind, bool)> {
        let node = self.current_cursor_node_cloned(width)?;
        if !node.toggleable {
            return None;
        }

        let (cursor_line, block_cursor) = self.navigation_parts()?;
        // Only disclosure headlines own expansion. Enter in prose and in a
        // tool detail body must never toggle the containing part.
        if cursor_line != node.start_line {
            return None;
        }
        let cursor_offset = cursor_line.saturating_sub(node.start_line).min(
            node.end_line
                .saturating_sub(node.start_line)
                .saturating_sub(1),
        );
        let block_cursor = block_cursor.filter(|cursor| cursor.key == node.key);
        let selection_direction = block_cursor
            .as_ref()
            .map(|cursor| cursor.direction)
            .unwrap_or(TranscriptMoveDirection::Down);

        let expanded = !node.expanded;
        self.node_expansions.insert(node.key.clone(), expanded);
        self.rendered = None;
        self.entry_render_cache.remove(&node.key.entry_id());

        let (start_line, end_line) = {
            let rendered = self.rendered(width);
            let rerendered = rendered.nodes.iter().find(|item| item.key == node.key)?;
            (rerendered.start_line, rerendered.end_line)
        };
        let target_line = start_line.saturating_add(
            cursor_offset.min(end_line.saturating_sub(start_line).saturating_sub(1)),
        );
        let total_lines = self.rendered(width).lines.len();
        self.viewport.top = transcript_selection_scroll_position(
            total_lines,
            start_line,
            end_line,
            height.max(1) as usize,
            self.viewport.top,
            selection_direction,
        );
        self.install_cursor(width, height, target_line, block_cursor, true);
        self.refresh_cursor_screen_row(height);
        self.sync_follow_tail(width, height);

        Some((node.kind, expanded))
    }

    /// Reveal every currently loaded part without modifying the expansion
    /// state of any part's own detail body. Remote fold pages are fetched by
    /// the caller using the same show-all action.
    pub(crate) fn expand_all_transcript_parts(&mut self, width: u16, height: u16) {
        let collapsed = std::mem::take(&mut self.activity_summary_collapsed_entries);
        self.activity_summary_visible_counts
            .retain(|key, _| !collapsed.contains(&key.entry_id()));
        // Every folded reply is covered, including entries whose only marker
        // row is a server fold: those hide window activities behind that same
        // row, so show-all must raise every run key of every folded entry. The
        // rendered marker rows are only the fallback for a state whose
        // projection is not materialized.
        let mut summary_keys = self
            .projected_entries
            .as_ref()
            .map(|entries| {
                entries
                    .iter()
                    .flat_map(|entry| agena_tui_transcript::entry_activity_summary_keys(entry))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if summary_keys.is_empty() {
            let rendered = self.rendered(width);
            summary_keys.extend(
                rendered
                    .nodes
                    .iter()
                    .filter(|node| matches!(node.key, TranscriptNodeKey::ActivitySummary { .. }))
                    .map(|node| node.key.clone()),
            );
        }
        for key in summary_keys {
            self.activity_summary_visible_counts.insert(key, usize::MAX);
        }
        self.capture_stable_fold_anchor();
        self.invalidate_render();
        self.ensure_visual_focus(width, height);
    }

    pub(crate) fn allow_reply_part_reveal(
        &mut self,
        entry_id: agena_tui_transcript::TranscriptEntryId,
    ) {
        if self.activity_summary_collapsed_entries.remove(&entry_id) {
            self.activity_summary_visible_counts
                .retain(|key, _| key.entry_id() != entry_id);
        }
    }

    /// Restore the recent-part budget for this reply (`zc`) or every reply
    /// (`zC`). Individual detail choices and fetched content remain cached.
    pub(crate) fn collapse_transcript_parts(&mut self, width: u16, height: u16, all: bool) {
        let current = self.current_cursor_node_cloned(width);
        let entry_id = current.as_ref().map(|node| node.key.entry_id());
        let entries =
            agena_tui_transcript::parts_entries_with_folds(&self.parts, &self.transcript_folds);
        for entry in entries {
            if !all && Some(entry.id) != entry_id {
                continue;
            }
            self.activity_summary_collapsed_entries.insert(entry.id);
            self.activity_summary_visible_counts
                .retain(|key, _| key.entry_id() != entry.id);
            self.node_expansions.retain(|key, _| {
                !matches!(key, TranscriptNodeKey::ActivitySummary { .. })
                    || key.entry_id() != entry.id
            });
            if let Some(part) = entry.parts.iter().find(|part| matches!(&part.content,
                agena_tui_transcript::TranscriptPartContent::Activity(content)
                    if !matches!(content, agena_tui_transcript::TranscriptActivityContent::Fold { .. })
            )) {
                self.activity_summary_visible_counts.insert(
                    TranscriptNodeKey::ActivitySummary { entry_id: entry.id, first_content_id: part.id },
                    agena_tui_transcript::COLLAPSED_ACTIVITY_VISIBLE_COUNT,
                );
            }
        }
        self.invalidate_render();
        if let Some(current) = current {
            let rendered = self.rendered(width);
            let destination = rendered
                .nodes
                .iter()
                .find(|node| node.key == current.key)
                .or_else(|| {
                    rendered.nodes.iter().find(|node| {
                        node.key.entry_id() == current.key.entry_id()
                            && matches!(node.key, TranscriptNodeKey::ActivitySummary { .. })
                    })
                })
                .map(|node| node.start_line);
            if let Some(line) = destination {
                self.set_cursor_line_with_reveal(
                    width,
                    height,
                    line,
                    TranscriptRevealPolicy::Minimal,
                );
            }
        }
        self.ensure_visual_focus(width, height);
    }

    pub(crate) fn current_highlighted_node_index(&mut self, width: u16) -> Option<usize> {
        let (cursor_line, block_cursor) = self.navigation_parts()?;
        if let Some(block_cursor) = block_cursor {
            let highlighted_key = block_cursor.key;
            let block_index = {
                let rendered = self.rendered(width);
                rendered
                    .nodes
                    .iter()
                    .position(|node| node.key == highlighted_key)
            };
            if let Some(index) = block_index {
                return Some(index);
            }
            if let Some(cursor) = &mut self.interaction.cursor {
                cursor.block_cursor = None;
            }
        }
        let rendered = self.rendered(width);
        rendered
            .line_nodes
            .get(cursor_line)
            .and_then(|value| *value)
    }

    pub(crate) fn set_block_cursor(
        &mut self,
        width: u16,
        height: u16,
        node_index: usize,
        direction: TranscriptMoveDirection,
    ) {
        self.set_block_cursor_with_mode(
            width,
            height,
            node_index,
            direction,
            TranscriptBlockSelectionMode::Entering,
        );
    }

    pub(crate) fn set_block_cursor_with_mode(
        &mut self,
        width: u16,
        height: u16,
        node_index: usize,
        direction: TranscriptMoveDirection,
        mode: TranscriptBlockSelectionMode,
    ) {
        let (start_line, end_line, target_line, key) = {
            let rendered = self.rendered(width);
            let Some(node) = rendered.nodes.get(node_index) else {
                return;
            };
            let target_line = match direction {
                TranscriptMoveDirection::Up => node.end_line.saturating_sub(1),
                TranscriptMoveDirection::Down => node.start_line,
            };
            (
                node.start_line,
                node.end_line,
                target_line,
                node.key.clone(),
            )
        };
        let total_lines = self.rendered(width).lines.len();
        self.viewport.top = transcript_selection_scroll_position(
            total_lines,
            start_line,
            end_line,
            height.max(1) as usize,
            self.viewport.top,
            direction,
        );
        self.install_cursor(
            width,
            height,
            target_line,
            Some(TranscriptBlockCursor {
                key,
                direction,
                mode,
            }),
            true,
        );
        self.refresh_cursor_screen_row(height);
        self.sync_follow_tail(width, height);
    }

    pub(crate) fn sync_follow_tail(&mut self, width: u16, height: u16) {
        let total_lines = self.rendered(width).lines.len();
        let last_line = self.focusable_line_near(width, total_lines.saturating_sub(1), false);
        self.viewport.follow_tail = !self.has_active_text_selection()
            && self.navigation_cursor_line() == Some(last_line)
            && self.viewport.top >= self.max_scroll(width, height);
    }
}
