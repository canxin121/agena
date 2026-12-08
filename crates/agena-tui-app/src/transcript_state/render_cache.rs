//! Transcript frame rendering and entry render-cache management.

use super::*;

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
        self.rendered.as_ref().expect("render cache should exist")
    }

    pub(crate) fn invalidate_render(&mut self) {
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
        self.rendered = None;
    }

    pub(crate) fn viewport_top(&self) -> usize {
        self.viewport.top
    }
}
