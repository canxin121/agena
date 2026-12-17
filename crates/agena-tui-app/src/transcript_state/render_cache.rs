//! Transcript frame rendering and entry render-cache management.

use super::*;
use crate::{PendingNavTarget, ViewportAnchor};

fn resolve_pending_nav_target(
    rendered: &RenderedTranscript,
    parts: &[agena_api::part::PartResource],
    target: &PendingNavTarget,
) -> Option<usize> {
    let message_nodes = rendered
        .nodes
        .iter()
        .filter(|node| node.key.is_entry_container())
        .collect::<Vec<_>>();
    if let Some(before_id) = target.previous_before_entry_id
        && let Some(index) = message_nodes
            .iter()
            .position(|node| node.key.entry_id() == before_id)
        && index > 0
    {
        return Some(message_target_line(rendered, message_nodes[index - 1]));
    }
    if let Some(ordinal) = target.user_message_ordinal
        && let Some(part) = parts
            .iter()
            .find(|part| part.user_message_ordinal == Some(ordinal))
    {
        let entry_id = agena_tui_transcript::TranscriptEntryId::StoredMessage(
            part.message_id.unwrap_or(part.part_id),
        );
        let message = message_nodes
            .iter()
            .copied()
            .find(|node| {
                node.key.entry_id() == entry_id
                    || node.key.entry_id()
                        == agena_tui_transcript::TranscriptEntryId::StoredMessage(part.part_id)
            })
            .or_else(|| {
                let owner_entry_id = rendered.nodes.iter().find_map(|node| match node.key {
                    TranscriptNodeKey::Activity {
                        content_id: TranscriptContentId::StoredPart(id),
                        ..
                    } if id == part.part_id => Some(node.key.entry_id()),
                    _ => None,
                })?;
                message_nodes
                    .iter()
                    .copied()
                    .find(|node| node.key.entry_id() == owner_entry_id)
            })?;
        return Some(message_target_line(rendered, message));
    }
    None
}

fn is_fold_marker_key(key: &TranscriptNodeKey) -> bool {
    matches!(
        key,
        TranscriptNodeKey::ActivitySummary { .. }
            | TranscriptNodeKey::Activity {
                content_id: TranscriptContentId::TranscriptFold { .. },
                ..
            }
    )
}

fn fallback_entry_id_for_key(key: &TranscriptNodeKey) -> Option<i64> {
    match key.entry_id() {
        agena_tui_transcript::TranscriptEntryId::StoredMessage(id) => Some(id),
        _ => None,
    }
}

fn node_for_viewport_line(
    rendered: &RenderedTranscript,
    line: usize,
    skip_fold_markers: bool,
) -> Option<&RenderedTranscriptNode> {
    if let Some(node) = rendered
        .line_nodes
        .get(line)
        .copied()
        .flatten()
        .and_then(|idx| rendered.nodes.get(idx))
        && (!skip_fold_markers || !is_fold_marker_key(&node.key))
    {
        return Some(node);
    }
    rendered
        .nodes
        .iter()
        .find(|node| node.key.is_entry_container() && node.start_line == line)
}

fn capture_viewport_anchor_from(
    rendered: &RenderedTranscript,
    top: usize,
    skip_fold_markers: bool,
) -> Option<ViewportAnchor> {
    if rendered.lines.is_empty() {
        return None;
    }
    let top = top.min(rendered.lines.len().saturating_sub(1));
    if let Some(node) = node_for_viewport_line(rendered, top, skip_fold_markers) {
        return Some(ViewportAnchor {
            node_key: node.key.clone(),
            line_offset_in_node: top.saturating_sub(node.start_line),
            screen_row: 0,
            fallback_entry_id: fallback_entry_id_for_key(&node.key),
        });
    }
    for line in (top.saturating_add(1))..rendered.lines.len() {
        if let Some(node) = node_for_viewport_line(rendered, line, skip_fold_markers) {
            return Some(ViewportAnchor {
                node_key: node.key.clone(),
                line_offset_in_node: line.saturating_sub(node.start_line),
                screen_row: line.saturating_sub(top),
                fallback_entry_id: fallback_entry_id_for_key(&node.key),
            });
        }
    }
    if skip_fold_markers {
        return capture_viewport_anchor_from(rendered, top, false);
    }
    rendered
        .nodes
        .iter()
        .find(|node| node.start_line <= top && top < node.end_line)
        .map(|node| ViewportAnchor {
            node_key: node.key.clone(),
            line_offset_in_node: top.saturating_sub(node.start_line),
            screen_row: 0,
            fallback_entry_id: fallback_entry_id_for_key(&node.key),
        })
}

fn capture_cursor_semantic_anchor(
    rendered: &RenderedTranscript,
    cursor: &TranscriptCursor,
) -> Option<(TranscriptNodeKey, usize)> {
    if let Some(anchor) = cursor.anchor.as_ref() {
        return Some((anchor.key.clone(), anchor.line_offset));
    }
    let line = cursor.line.min(rendered.lines.len().saturating_sub(1));
    rendered
        .line_nodes
        .get(line)
        .copied()
        .flatten()
        .and_then(|idx| rendered.nodes.get(idx))
        .map(|node| (node.key.clone(), line.saturating_sub(node.start_line)))
}

fn resolve_node_line(
    rendered: &RenderedTranscript,
    key: &TranscriptNodeKey,
    line_offset: usize,
    fallback_entry_id: Option<i64>,
) -> Option<usize> {
    if let Some(node) = rendered.nodes.iter().find(|node| &node.key == key) {
        let max_offset = node
            .end_line
            .saturating_sub(node.start_line)
            .saturating_sub(1);
        return Some(node.start_line.saturating_add(line_offset.min(max_offset)));
    }
    let target_entry_id = fallback_entry_id
        .map(agena_tui_transcript::TranscriptEntryId::StoredMessage)
        .unwrap_or_else(|| key.entry_id());
    rendered
        .nodes
        .iter()
        .find(|node| {
            node.key
                == TranscriptNodeKey::Entry {
                    entry_id: target_entry_id,
                }
        })
        .or_else(|| {
            rendered
                .nodes
                .iter()
                .find(|node| node.key.entry_id() == target_entry_id)
        })
        .map(|node| node.start_line)
}

impl TranscriptState {
    pub(crate) fn rendered(&mut self, width: u16) -> &RenderedTranscript {
        let context = self.math_render_context.clone();
        agena_tui_media::with_math_render_context(&context, || {
            agena_tui_media::with_deferred_remote_images(|| self.rendered_inner(width))
        })
    }

    pub(super) fn rendered_inner(&mut self, width: u16) -> &RenderedTranscript {
        // Capture external render inputs once for the whole frame.
        self.rendered_inner_at(
            width,
            chrono::Utc::now().timestamp_millis(),
            agena_tui_components::theme::active_palette(),
            agena_tui_media::remote_image_generation(),
        )
    }

    pub(super) fn rendered_inner_at(
        &mut self,
        width: u16,
        now_ms: i64,
        palette: agena_tui_components::theme::ThemePalette,
        remote_image_generation: u64,
    ) -> &RenderedTranscript {
        if self.rendered.as_ref().is_some_and(|rendered| {
            rendered.width == width
                && rendered.palette == palette
                && (rendered.remote_image_generation == remote_image_generation
                    || self
                        .entry_render_cache
                        .values()
                        .all(|cached| cached.remote_image_generation.is_none()))
                && rendered
                    .retry_clock_second
                    .is_none_or(|second| second == now_ms.div_euclid(1000))
        }) {
            let rendered = self.rendered.as_mut().expect("render cache should exist");
            rendered.remote_image_generation = remote_image_generation;
            return rendered;
        }

        // Capture the semantic viewport and cursor anchors before rebuilding
        // lines and nodes so any layout shift above the viewport preserves the
        // exact screen row of the anchored content.
        let explicit_viewport_anchor = self.pending_viewport_anchor.is_some();
        let viewport_anchor = if self.viewport.follow_tail {
            self.pending_viewport_anchor = None;
            None
        } else {
            self.pending_viewport_anchor.take().or_else(|| {
                self.rendered.as_ref().and_then(|rendered| {
                    capture_viewport_anchor_from(rendered, self.viewport.top, false)
                })
            })
        };
        let cursor_anchor = self.interaction.cursor.as_ref().and_then(|cursor| {
            cursor
                .anchor
                .as_ref()
                .map(|anchor| (anchor.key.clone(), anchor.line_offset))
                .or_else(|| {
                    self.rendered
                        .as_ref()
                        .and_then(|rendered| capture_cursor_semantic_anchor(rendered, cursor))
                })
        });

        // Terminal-cell endpoints cannot be carried safely through Markdown
        // reflow. Keep the semantic cursor anchor, but retire the transient
        // range instead of highlighting unrelated cells after a resize.
        if self
            .rendered
            .as_ref()
            .is_some_and(|rendered| rendered.width != width)
        {
            self.interaction.text_selection = None;
            self.interaction.visual_selection = None;
            self.interaction.visual_anchor = None;
            self.interaction.last_visual_selection = None;
        }

        let mut lines = Vec::new();
        let mut nodes = Vec::new();
        let mut line_nodes = Vec::new();
        if self.projected_entries.is_none() {
            let inline_parts = self
                .parts
                .iter()
                .map(|part| self.inline_ui_part(part))
                .collect::<Vec<_>>();
            let mut entries = agena_tui_transcript::parts_entries_with_folds(
                &inline_parts,
                &self.transcript_folds,
            );
            for (id, request) in self.pending_acp_user_inputs() {
                if entries.iter().flat_map(|entry| &entry.parts).any(|part| {
                    agena_tui_transcript::interaction_request_id_for_part(part)
                        == Some(request.request_id.as_str())
                }) {
                    continue;
                }
                entries.push(agena_tui_transcript::session_user_input_entry(
                    id,
                    crate::app_session_interactive::user_input_request_from_wire(request.clone()),
                ));
            }

            self.projected_resource_ids = self
                .parts
                .iter()
                .map(|part| {
                    let ids = part
                        .content
                        .get("resources")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|reference| reference.get("resource_id").cloned())
                        .filter_map(|id| serde_json::from_value::<agena_domain::ContentId>(id).ok())
                        .collect();
                    (part.part_id, ids)
                })
                .collect();
            self.projected_entries = Some(entries);
        }
        let entries = self.projected_entries.as_ref().expect("projected entries");
        // Build once, only on a render-cache miss. Looking up every original
        // assistant part with iter().find() made a cold long history quadratic.
        let source_parts = std::cell::OnceCell::new();
        let retry_clock_second = entries.iter().find_map(|entry| {
            agena_tui_transcript::error_part::entry_retry_clock_second(entry, now_ms)
        });
        if entries.is_empty() && self.session_id.is_some() {
            lines.push(std::sync::Arc::new(
                RenderedLine::dim(ui_text::t(&self.i18n, "transcript-empty-session"))
                    .with_copy_projection(String::new(), 0),
            ));
            line_nodes.push(None);
        }

        for entry in entries {
            let entry_retry_clock_second =
                agena_tui_transcript::error_part::entry_retry_clock_second(entry, now_ms);
            let frames = entry
                .parts
                .iter()
                .filter_map(|part| match part.id {
                    TranscriptContentId::StoredPart(id) => self.projected_resource_ids.get(&id),
                    _ => None,
                })
                .flatten()
                .filter_map(|id| {
                    self.content_reads
                        .get(id)
                        .and_then(|read| read.displayed.clone())
                })
                .collect::<Vec<_>>();
            let errors = entry
                .parts
                .iter()
                .filter_map(|part| match part.id {
                    TranscriptContentId::StoredPart(id) => self.projected_resource_ids.get(&id),
                    _ => None,
                })
                .flatten()
                .filter_map(|id| {
                    self.content_reads
                        .get(id)
                        .and_then(|read| read.displayed_error.clone())
                        .map(|error| (*id, error))
                })
                .collect::<Vec<_>>();
            let cached = self.entry_render_cache.get(&entry.id).filter(|cached| {
                cached.width == width
                    && cached.palette == palette
                    && cached
                        .remote_image_generation
                        .is_none_or(|generation| generation == remote_image_generation)
                    && cached.retry_clock_second == entry_retry_clock_second
                    && cached.frames.len() == frames.len()
                    && cached.errors == errors
                    && cached
                        .frames
                        .iter()
                        .zip(&frames)
                        .all(|(old, new)| std::sync::Arc::ptr_eq(old, new))
            });
            let rendered = if let Some(cached) = cached {
                cached.block.clone()
            } else {
                let mut current = entry.clone();
                for part in &mut current.parts {
                    let part_frames = if let TranscriptContentId::StoredPart(id) = part.id {
                        self.projected_resource_ids
                            .get(&id)
                            .into_iter()
                            .flatten()
                            .filter_map(|id| {
                                self.content_reads
                                    .get(id)
                                    .and_then(|read| read.displayed.as_ref())
                            })
                            .collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    };
                    let text = part_frames
                        .iter()
                        .filter(|frame| frame.resource.kind == agena_domain::ContentKind::Text)
                        .map(|frame| frame.text.as_ref())
                        .collect::<String>();
                    use agena_tui_transcript::{TranscriptActivityContent, TranscriptPartContent};
                    if !text.is_empty() {
                        match &mut part.content {
                            TranscriptPartContent::Text(body) => {
                                body.text = format!("{text}{}", body.text)
                            }
                            TranscriptPartContent::Activity(
                                TranscriptActivityContent::TextSegment(body)
                                | TranscriptActivityContent::Answer(body),
                            ) => body.text = format!("{text}{}", body.text),
                            TranscriptPartContent::Activity(
                                TranscriptActivityContent::Reasoning(body),
                            ) => body.summary = vec![format!("{text}{}", body.summary.join(""))],
                            TranscriptPartContent::Activity(
                                TranscriptActivityContent::Compaction(body),
                            ) => body.summary = Some(text.clone()),
                            _ => {}
                        }
                    }
                    // Preserve the source/typed tree until terminal layout. Do not
                    // turn real controls into Markdown in the actual chat path.
                    if let TranscriptContentId::StoredPart(id) = part.id
                        && let Some(original) = source_parts
                            .get_or_init(|| {
                                let mut parts = std::collections::HashMap::new();
                                for source in &self.parts {
                                    parts.entry(source.part_id).or_insert(source);
                                }
                                parts
                            })
                            .get(&id)
                        && original.kind == "text"
                        && original.role == "assistant"
                        && matches!(
                            &part.content,
                            TranscriptPartContent::InlineUi(_)
                                | TranscriptPartContent::Text(_)
                                | TranscriptPartContent::Activity(
                                    TranscriptActivityContent::Answer(_)
                                        | TranscriptActivityContent::TextSegment(_)
                                )
                        )
                    {
                        let mut seed = original.inline_ui.clone().unwrap_or_default();
                        let mut source = String::new();
                        for frame in &part_frames {
                            if frame.resource.kind == agena_domain::ContentKind::Text {
                                source.push_str(&frame.source_text);
                                if let Some(documents) = &frame.inline_ui {
                                    seed.extend(documents.clone());
                                }
                            }
                        }
                        source.push_str(
                            original
                                .content
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or(""),
                        );
                        let streaming =
                            !agena_tui_transcript::part_state_is_terminal(&original.state)
                                || part_frames.iter().any(|frame| {
                                    frame.resource.state == agena_domain::ContentState::Active
                                        || frame.resource.cursor.sequence
                                            > frame.resource.committed_cursor.sequence
                                });
                        if !agena_domain::inline_reference_spans(&source, streaming).is_empty() {
                            part.content = TranscriptPartContent::InlineUi(Box::new(
                                self.native_inline_reply(source, Some(&seed), streaming),
                            ));
                        }
                    }
                    if let TranscriptPartContent::Activity(TranscriptActivityContent::Operation(
                        tool,
                    )) = &mut part.content
                    {
                        for frame in part_frames {
                            tool.contents
                                .insert(frame.resource.resource_id, frame.clone());
                        }
                        for resource in &tool.operation.resources {
                            if let Some(error) = self
                                .content_reads
                                .get(&resource.resource_id)
                                .and_then(|read| read.displayed_error.clone())
                            {
                                tool.content_errors.insert(resource.resource_id, error);
                            }
                        }
                    }
                }
                let (mut rendered, uses_media) = agena_tui_media::track_media_usage(|| {
                    agena_tui_transcript::render_entry_detailed_with_progressive_expansion(
                        &current,
                        width,
                        &self.i18n,
                        &self.detail_expanded_by_default,
                        &self.node_expansions,
                        &self.activity_summary_visible_counts,
                        &self.interaction_views,
                    )
                });
                let hidden = agena_tui_transcript::entry_hidden_part_count(
                    &current,
                    &self.node_expansions,
                    &self.activity_summary_visible_counts,
                );
                for node in &mut rendered.nodes {
                    if matches!(
                        node.key,
                        TranscriptNodeKey::ActivitySummary { .. }
                            | TranscriptNodeKey::Activity {
                                content_id: TranscriptContentId::TranscriptFold { .. },
                                ..
                            }
                    ) {
                        let summary = self.i18n.text_args("message-activity-run-collapsed",
                            &agena_tui::fl_args!("count" => hidden as i64, "load" => self.fold_load_count as i64));
                        if let Some(line) = rendered.lines.get_mut(node.start_line) {
                            *line = RenderedLine::dim(agena_tui_components::truncate_display_text(
                                &summary,
                                width as usize,
                            ))
                            .with_copy_projection(summary.clone(), 0);
                        }
                        node.copy_text = summary.into();
                    }
                    if let TranscriptNodeKey::Activity {
                        content_id: TranscriptContentId::TranscriptFold { run_id, .. },
                        ..
                    } = &node.key
                    {
                        let fold = self
                            .transcript_folds
                            .iter()
                            .find(|fold| fold.run_id == *run_id);
                        let owns_run = |id: &i64| {
                            id == run_id || fold.is_some_and(|fold| fold.run_ids.contains(id))
                        };
                        let label = if self
                            .transcript_fold_loads
                            .keys()
                            .any(|(id, _)| owns_run(id))
                        {
                            Some(self.i18n.text("transcript-fold-loading"))
                        } else {
                            self.transcript_fold_errors.iter().find(|(id, _)| owns_run(id)).map(|(_, error)| self.i18n.text_args(
                            "transcript-fold-error", &agena_tui::fl_args!("error" => crate::sanitize_terminal_text(error)),
                        ))
                        };
                        if let Some(label) = label
                            && let Some(line) = rendered.lines.get_mut(node.start_line)
                        {
                            *line = RenderedLine::dim(label).with_copy_projection(String::new(), 0);
                        }
                    }
                }
                let rendered = std::sync::Arc::new(SharedEntryBlock::new(
                    rendered,
                    entry.id,
                    entry.role.is_some(),
                ));
                self.entry_render_cache.insert(
                    entry.id,
                    CachedEntryRender {
                        width,
                        palette,
                        remote_image_generation: uses_media.then_some(remote_image_generation),
                        retry_clock_second: entry_retry_clock_second,
                        frames,
                        errors,
                        block: rendered.clone(),
                    },
                );
                rendered
            };
            let base_line = lines.len();
            let base_node = nodes.len();
            lines.extend(rendered.lines.iter().cloned());
            nodes.extend(
                rendered
                    .nodes
                    .iter()
                    .cloned()
                    .map(|node| RenderedTranscriptNode {
                        start_line: node.start_line.saturating_add(base_line),
                        end_line: node.end_line.saturating_add(base_line),
                        ..node
                    }),
            );
            line_nodes.extend(
                rendered
                    .line_nodes
                    .iter()
                    .map(|index| index.map(|index| base_node + index)),
            );
        }
        let loaded = entries
            .iter()
            .map(|entry| entry.id)
            .collect::<std::collections::BTreeSet<_>>();
        self.entry_render_cache.retain(|id, _| loaded.contains(id));

        let search_matches = transcript_search_matches(&lines, &self.search_query);

        let math = lines
            .iter()
            .enumerate()
            .flat_map(|(line, rendered)| {
                rendered.math.iter().map(move |placement| {
                    agena_tui_media::TranscriptMathPlacement {
                        line,
                        column: placement.column,
                        artifact: std::sync::Arc::clone(&placement.artifact),
                        size: placement.size,
                    }
                })
            })
            .collect();

        self.rendered = Some(RenderedTranscript {
            width,
            palette,
            remote_image_generation,
            retry_clock_second,
            lines,
            search_matches,
            nodes,
            line_nodes,
            math,
        });

        // Resolve a deferred cross-page navigation target directly on the
        // rebuilt frame so the viewport and cursor land on the newly loaded
        // message in a single frame with zero intermediate jump.
        let resolved_nav = self.pending_nav_target.as_ref().and_then(|target| {
            self.rendered.as_ref().and_then(|new_rendered| {
                resolve_pending_nav_target(new_rendered, &self.parts, target)
                    .map(|line| (line, target.screen_row))
            })
        });
        if let Some((target_line, screen_row)) = resolved_nav {
            self.pending_nav_target = None;
            if let Some(new_rendered) = self.rendered.as_ref() {
                let total_lines = new_rendered.lines.len();
                if total_lines == 0 {
                    self.viewport.top = 0;
                    self.interaction.cursor = None;
                } else {
                    let clamped_line = target_line.min(total_lines.saturating_sub(1));
                    self.viewport.follow_tail = false;
                    self.viewport.top = clamped_line.saturating_sub(screen_row);
                    let node_anchor = new_rendered
                        .line_nodes
                        .get(clamped_line)
                        .copied()
                        .flatten()
                        .and_then(|idx| new_rendered.nodes.get(idx))
                        .map(|node| TranscriptCursorAnchor {
                            key: node.key.clone(),
                            line_offset: clamped_line.saturating_sub(node.start_line),
                            action: None,
                        });
                    let preferred_screen_row = clamped_line.saturating_sub(self.viewport.top);
                    self.interaction.cursor = Some(TranscriptCursor {
                        line: clamped_line,
                        column: 0,
                        preferred_column: 0,
                        anchor: node_anchor,
                        block_cursor: None,
                        preferred_screen_row,
                    });
                }
            }
        } else if let Some(new_rendered) = self.rendered.as_ref() {
            let total_lines = new_rendered.lines.len();
            let mut anchored_target_line = None;
            if total_lines == 0 {
                self.viewport.top = 0;
            } else if !self.viewport.follow_tail {
                if let Some(anchor) = viewport_anchor {
                    if let Some(new_line) = resolve_node_line(
                        new_rendered,
                        &anchor.node_key,
                        anchor.line_offset_in_node,
                        anchor.fallback_entry_id,
                    ) {
                        let clamped_line = new_line.min(total_lines.saturating_sub(1));
                        anchored_target_line = Some(clamped_line);
                        self.viewport.top = clamped_line.saturating_sub(anchor.screen_row);
                    } else {
                        self.viewport.top = self.viewport.top.min(total_lines.saturating_sub(1));
                    }
                } else {
                    self.viewport.top = self.viewport.top.min(total_lines.saturating_sub(1));
                }
            }
            if total_lines == 0 {
                self.interaction.cursor = None;
            } else if let Some(cursor) = self.interaction.cursor.as_mut() {
                if let Some((key, line_offset)) = cursor_anchor {
                    let fallback_id = fallback_entry_id_for_key(&key);
                    if let Some(new_line) =
                        resolve_node_line(new_rendered, &key, line_offset, fallback_id)
                    {
                        cursor.line = new_line.min(total_lines.saturating_sub(1));
                    } else {
                        cursor.line = cursor.line.min(total_lines.saturating_sub(1));
                    }
                } else {
                    cursor.line = cursor.line.min(total_lines.saturating_sub(1));
                }
                if !self.viewport.follow_tail
                    && explicit_viewport_anchor
                    && cursor.line < self.viewport.top
                    && let Some(anchor_line) = anchored_target_line
                {
                    cursor.line = anchor_line;
                }
                if let Some(node) = new_rendered
                    .line_nodes
                    .get(cursor.line)
                    .copied()
                    .flatten()
                    .and_then(|idx| new_rendered.nodes.get(idx))
                {
                    let action = cursor
                        .anchor
                        .as_ref()
                        .filter(|existing| existing.key == node.key)
                        .and_then(|existing| existing.action.clone());
                    cursor.anchor = Some(TranscriptCursorAnchor {
                        key: node.key.clone(),
                        line_offset: cursor.line.saturating_sub(node.start_line),
                        action,
                    });
                }
                if !self.viewport.follow_tail && cursor.line >= self.viewport.top {
                    cursor.preferred_screen_row = cursor.line.saturating_sub(self.viewport.top);
                }
            }
        }
        self.rendered.as_ref().expect("render cache should exist")
    }

    /// Capture the current visible viewport's semantic anchor before dropping
    /// the rendered frame. Preserves any explicit anchor already pending.
    pub(crate) fn capture_viewport_anchor(&mut self) {
        if self.viewport.follow_tail || self.pending_viewport_anchor.is_some() {
            return;
        }
        if let Some(rendered) = self.rendered.as_ref() {
            self.pending_viewport_anchor =
                capture_viewport_anchor_from(rendered, self.viewport.top, false);
            if let Some(cursor) = self.interaction.cursor.as_mut()
                && cursor.anchor.is_none()
                && let Some((key, line_offset)) = capture_cursor_semantic_anchor(rendered, cursor)
            {
                cursor.anchor = Some(TranscriptCursorAnchor {
                    key,
                    line_offset,
                    action: None,
                });
            }
        }
    }

    /// Capture an anchor that skips fold markers (`ActivitySummary` /
    /// `TranscriptFold`), preferring the node immediately below a visible fold
    /// marker so newly revealed older parts grow upward while the reading
    /// position below the fold stays at the exact same screen row.
    pub(crate) fn capture_stable_fold_anchor(&mut self) {
        if self.viewport.follow_tail {
            return;
        }
        let Some(rendered) = self.rendered.as_ref() else {
            return;
        };
        if rendered.lines.is_empty() {
            return;
        }
        let top = self.viewport.top.min(rendered.lines.len().saturating_sub(1));
        let anchor_below_fold = rendered
            .nodes
            .iter()
            .filter(|node| is_fold_marker_key(&node.key) && node.end_line > top)
            .min_by_key(|node| node.start_line)
            .and_then(|fold_node| {
                (fold_node.end_line..rendered.lines.len()).find_map(|line| {
                    node_for_viewport_line(rendered, line, true).map(|node| ViewportAnchor {
                        node_key: node.key.clone(),
                        line_offset_in_node: line.saturating_sub(node.start_line),
                        screen_row: line.saturating_sub(top),
                        fallback_entry_id: fallback_entry_id_for_key(&node.key),
                    })
                })
            });
        if let Some(anchor) =
            anchor_below_fold.or_else(|| capture_viewport_anchor_from(rendered, top, true))
        {
            self.pending_viewport_anchor = Some(anchor);
        }
    }

    pub(crate) fn invalidate_render(&mut self) {
        self.capture_viewport_anchor();
        self.rendered = None;
        self.projected_entries = None;
        self.projected_resource_ids.clear();
        self.entry_render_cache.clear();
    }

    /// Frame invalidation for one known set of changed entries: the assembled
    /// frame and the Part projection are rebuilt, but only the affected
    /// entries drop their cached rendered blocks. Every other entry keeps its
    /// block (Arc-shared), so a live streamed delta repaints the entry that
    /// changed instead of the whole session.
    pub(crate) fn invalidate_entries(
        &mut self,
        entry_ids: &BTreeSet<agena_tui_transcript::TranscriptEntryId>,
    ) {
        self.capture_viewport_anchor();
        self.rendered = None;
        self.projected_entries = None;
        self.projected_resource_ids.clear();
        self.entry_render_cache
            .retain(|id, _| !entry_ids.contains(id));
    }

    /// Entry ids whose projected parts include every id in `part_ids`, or
    /// `None` when the projection is not materialized or an id cannot be
    /// attributed to a projected entry (a new part, a run marker, a removed
    /// part). Callers fall back to [`Self::invalidate_render`] in that case so
    /// a changed part can never hide behind a stale cache.
    pub(super) fn projected_entry_ids_for_parts(
        &self,
        part_ids: &BTreeSet<i64>,
    ) -> Option<BTreeSet<agena_tui_transcript::TranscriptEntryId>> {
        let entries = self.projected_entries.as_ref()?;
        let mut affected = BTreeSet::new();
        let mut attributed = BTreeSet::new();
        for entry in entries {
            for part in &entry.parts {
                let agena_tui_transcript::TranscriptContentId::StoredPart(part_id) = part.id else {
                    continue;
                };
                if part_ids.contains(&part_id) {
                    affected.insert(entry.id);
                    attributed.insert(part_id);
                }
            }
        }
        (attributed == *part_ids).then_some(affected)
    }

    pub(crate) fn invalidate_content_render(&mut self) {
        self.capture_viewport_anchor();
        self.rendered = None;
    }

    pub(crate) fn viewport_top(&self) -> usize {
        self.viewport.top
    }
}
