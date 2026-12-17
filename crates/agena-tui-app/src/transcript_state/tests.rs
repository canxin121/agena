use super::*;
use agena_api::live::ToolDetailSection;
use agena_api::part::{LoadedPartSection, PartResource};
use agena_tui_transcript::{TranscriptActivityContent, TranscriptPartContent, parts_entries};
use serde_json::json;

#[test]
fn search_edits_reuse_layout_nodes_and_entry_blocks() {
    let mut state = TranscriptState::default();
    state.merge_parts(vec![part(
        901,
        901,
        "user",
        "text",
        "ÉCLAIR and 中\n\nsecond paragraph",
    )]);
    let rendered = state.rendered(80);
    let lines = rendered.lines.as_ptr();
    let nodes = rendered.nodes.as_ptr();
    let blocks = state
        .entry_render_cache
        .iter()
        .map(|(id, entry)| (*id, entry.block.clone()))
        .collect::<Vec<_>>();
    for query in ["é", "中", "paragraph", "missing", "  "] {
        state.set_search_query(query.to_owned());
        let rendered = state.rendered(80);
        assert_eq!(
            rendered.lines.as_ptr(),
            lines,
            "search is not a layout input"
        );
        assert_eq!(rendered.nodes.as_ptr(), nodes);
        let expected = rendered
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                agena_tui_session::session_helpers::contains_case_insensitive(&line.text, query)
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(rendered.search_matches, expected);
        for (id, block) in &blocks {
            assert!(std::sync::Arc::ptr_eq(
                block,
                &state.entry_render_cache[id].block
            ));
        }
    }
    state.set_search_query("newly arrived".into());
    state.merge_parts(vec![part(902, 902, "user", "text", "newly arrived")]);
    assert!(
        !state.rendered(80).search_matches.is_empty(),
        "content updates still refresh matching"
    );
}

#[test]
fn search_jump_wraps_and_tolerates_a_stale_match_index() {
    let mut state = TranscriptState::default();
    state.merge_parts(vec![part(
        903,
        903,
        "user",
        "text",
        "target one\n\ntarget two\n\ntarget three",
    )]);
    state.set_search_query("target".into());
    let matches = state.rendered(80).search_matches.clone();
    assert!(matches.len() >= 3);
    state.search_match_index = Some(usize::MAX);
    state.jump_search_match(80, 12, true);
    assert_eq!(state.search_match_index, Some(0));
    state.jump_search_match(80, 12, false);
    assert_eq!(state.search_match_index, Some(matches.len() - 1));
    state.set_search_query("absent".into());
    state.jump_search_match(80, 12, true);
    assert_eq!(state.search_match_index, None);
}

#[tokio::test]
async fn completed_image_layout_is_not_invalidated_by_other_media_completions() {
    use base64::Engine as _;
    let mut state = TranscriptState::default();
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="#1689bb"/></svg>"##;
    let encoded = base64::engine::general_purpose::STANDARD.encode(svg);
    state.merge_parts(vec![part(
        30,
        30,
        "user",
        "text",
        &format!("![ready](data:image/svg+xml;base64,{encoded})"),
    )]);
    let mut context = agena_tui_media::MathRenderContext::new(None, &std::env::temp_dir());
    context.enable_background_rendering();
    state.set_math_render_context(context.clone());
    for attempt in 0..8 {
        state.rendered(80);
        if state
            .entry_render_cache
            .values()
            .all(|entry| entry.remote_image_generation.is_none())
        {
            break;
        }
        assert!(
            attempt < 7,
            "media layout must converge once pixels are ready"
        );
        // This runs a real image decoding worker. Workspace-wide test runs
        // may compile and execute other renderers concurrently, so three
        // seconds is not a reliable bound for an OS-scheduled worker. Keep
        // the completion barrier and the original pixel/layout assertions,
        // but report a meaningful failure after a bounded 15-second wait.
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            context.background_changed(),
        )
        .await
        .expect("background SVG render did not signal completion within 15 seconds");
    }
    assert!(!state.entry_render_cache.is_empty());
    let rendered = state.rendered(80);
    assert!(
        rendered.lines.iter().any(|line| line.text.contains('▀')),
        "preview must really have completed"
    );
    let lines = rendered.lines.as_ptr();
    let generation = rendered.remote_image_generation;
    let palette = rendered.palette;
    for next in generation + 1..generation + 10 {
        let rendered = state.rendered_inner_at(80, 0, palette, next);
        assert_eq!(
            rendered.lines.as_ptr(),
            lines,
            "stable media must not rebuild the history vectors"
        );
    }
}

#[test]
fn media_completion_reuses_plain_history_but_reflows_image_placeholders() {
    let mut state = TranscriptState::default();
    state.merge_parts(vec![
        part(10, 10, "user", "text", "plain history without any media"),
        part(
            20,
            20,
            "user",
            "text",
            "![pending](https://entry-cache-audit.invalid/image.png)",
        ),
    ]);
    let context = agena_tui_media::MathRenderContext::new(None, &std::env::temp_dir());
    let palette = agena_tui_components::theme::active_palette();
    agena_tui_media::with_math_render_context(&context, || {
        agena_tui_media::with_deferred_remote_images(|| {
            state.rendered_inner_at(80, 0, palette, 10);
        })
    });
    let previous = state
        .entry_render_cache
        .iter()
        .map(|(id, cached)| {
            (
                *id,
                (
                    cached.remote_image_generation.is_some(),
                    cached.block.clone(),
                ),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert!(previous.values().any(|(media, _)| *media));
    assert!(previous.values().any(|(media, _)| !*media));
    agena_tui_media::with_math_render_context(&context, || {
        agena_tui_media::with_deferred_remote_images(|| {
            state.rendered_inner_at(80, 0, palette, 11);
        })
    });
    for (id, (uses_media, block)) in previous {
        assert_eq!(
            std::sync::Arc::ptr_eq(&block, &state.entry_render_cache[&id].block),
            !uses_media
        );
    }
}

#[test]
fn selection_paint_is_window_bounded_without_changing_full_selection() {
    let mut state = TranscriptState::default();
    state.rendered(80);
    let line = std::sync::Arc::new(RenderedLine::plain(
        "abcdef",
        ratatui::style::Style::default(),
    ));
    let rendered = state.rendered.as_mut().unwrap();
    rendered.lines = vec![line; 20_000];
    rendered.line_nodes = vec![None; 20_000];
    state.interaction.text_selection = Some(TranscriptTextSelection {
        anchor: TranscriptTextPosition { line: 3, column: 1 },
        head: TranscriptTextPosition {
            line: 19_990,
            column: 4,
        },
    });
    state.interaction.visual_anchor = Some(TranscriptTextPosition { line: 3, column: 1 });
    state.interaction.cursor = Some(TranscriptCursor {
        line: 19_990,
        column: 4,
        preferred_column: 4,
        anchor: None,
        block_cursor: None,
        preferred_screen_row: 0,
    });
    for mode in [None, Some(TranscriptVisualSelectionMode::Block)] {
        state.interaction.visual_selection = mode;
        let full = state.selection_cell_ranges(80);
        for window in [0..24, 10_000..10_024, 19_980..20_100, 20_100..20_120] {
            let actual = state.selection_cell_ranges_in(80, window.clone());
            let start = window.start.min(20_000);
            let end = window.end.min(20_000);
            assert_eq!(actual, full[start..end]);
            assert!(actual.len() <= window.len());
        }
    }
}

#[test]
fn focused_action_paints_only_visible_rows_of_a_long_transcript() {
    let mut state = TranscriptState::default();
    state.rendered(80);
    let mut line = RenderedLine::plain("approve", ratatui::style::Style::default());
    line.controls
        .push(agena_tui_transcript::RenderedTranscriptControl {
            columns: 1..5,
            action: agena_tui_transcript::TranscriptControlAction::Permission {
                request_id: "request".into(),
                decision: None,
            },
            enabled: true,
        });
    let rendered = state.rendered.as_mut().unwrap();
    let line = std::sync::Arc::new(line);
    rendered.lines = vec![line; 20_000];
    rendered.line_nodes = vec![None; 20_000];
    state.interaction.cursor = Some(TranscriptCursor {
        line: 10_000,
        column: 2,
        preferred_column: 2,
        anchor: None,
        block_cursor: None,
        preferred_screen_row: 0,
    });
    let ranges = state.action_cursor_ranges(80, 10_000..10_024);
    assert_eq!(ranges.len(), 24);
    assert!(
        ranges
            .iter()
            .all(|(row, cells)| (10_000..10_024).contains(row) && *cells == (1..5))
    );
}

fn part(id: i64, run: i64, role: &str, kind: &str, text: &str) -> PartResource {
    PartResource {
        part_id: id,
        run_id: Some(run),
        message_id: Some(if role == "user" { id } else { 873 }),
        message_boundary: id == run,
        role: role.into(),
        kind: kind.into(),
        state: "completed".into(),
        run_state: (id == run).then(|| "completed".into()),
        content: if kind == "think" {
            json!({"summary": [text], "raw": []})
        } else {
            json!({"text": text})
        },
        created_at_ms: id,
        updated_at_ms: id,
        revision: 1,
        ..Default::default()
    }
}

#[test]
fn overlapping_history_pages_do_not_repeat_messages_reasoning_or_answers() {
    let history = vec![
        part(873, 873, "user", "text", "hi"),
        part(
            874,
            874,
            "assistant",
            "think",
            "Thinking about the greeting",
        ),
        part(875, 874, "assistant", "text", "Hi! I’m ready to help."),
    ];
    let mut state = TranscriptState::default();
    state.merge_parts(history.clone());
    // An older page can contain entries already supplied by live updates or
    // a snapshot, including the boundary of a partially loaded reply.
    state.prepend_transcript_parts(history.clone(), vec![], 100, 30);
    state.prepend_transcript_parts(history, vec![], 100, 30);

    assert_eq!(state.parts.len(), 3);
    let entries = parts_entries(&state.parts);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].parts.len(), 1);
    assert_eq!(entries[1].parts.len(), 2);
    assert!(matches!(
        entries[1].parts[0].content,
        TranscriptPartContent::Activity(TranscriptActivityContent::Reasoning(_))
    ));
    assert!(matches!(
        entries[1].parts[1].content,
        TranscriptPartContent::Activity(TranscriptActivityContent::Answer(_))
    ));
    assert_eq!(
        state
            .rendered(100)
            .lines
            .iter()
            .filter(|line| line.copy_text == "hi")
            .count(),
        1
    );
}

#[test]
fn overlapping_snapshots_keep_the_newest_revision_and_loaded_tool_sections() {
    let mut current = part(874, 874, "assistant", "tool_call", "");
    current.revision = 3;
    current.content = json!({"input": {"path": "report.txt"}});
    current.sections = vec![LoadedPartSection {
        section: ToolDetailSection::Input,
        revision: 3,
    }];
    let mut shell = current.clone();
    shell.revision = 4;
    shell.content = json!({});
    shell.sections.clear();
    let mut state = TranscriptState::default();
    state.merge_parts(vec![current.clone()]);

    for incoming in [vec![shell.clone(), current.clone()], vec![current, shell]] {
        state.merge_execution_parts(incoming);
        assert_eq!(state.parts.len(), 1);
        assert_eq!(state.parts[0].revision, 4);
        assert_eq!(state.parts[0].content["input"]["path"], "report.txt");
        assert_eq!(state.parts[0].sections[0].revision, 3);
    }
}

fn image_output(path: &str, hash: &str, localized: bool) -> serde_json::Value {
    use agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD;
    let source = json!({"source":"local_path","path":path});
    let mut output = json!({"payload":{"text":"full output"},"truncated":false,"attachments":[{
        "kind":"image","mime":"image/png","filename":"same-name.png",
        "sha256":hash,"size_bytes":123,"source":source,
    }]});
    if localized {
        output["attachments"][0][LOCALIZED_ATTACHMENT_SOURCE_FIELD] = source;
        output["attachments"][0]["source"] =
            json!({"source":"data_url","url":"data:image/png;base64,AAAA"});
    }
    output
}

fn image_part(revision: i64, hash: &str, localized: bool) -> PartResource {
    let mut result = part(874, 874, "assistant", "tool_call", "");
    result.revision = revision;
    result.updated_at_ms = revision;
    result.content = json!({"output":image_output("/server/image.png", hash, localized)});
    result
}

fn image_detail(revision: i64, hash: &str) -> agena_api::live::ToolDetailResource {
    agena_api::live::ToolDetailResource {
        part_id: 874,
        revision,
        updated_at_ms: revision,
        section: ToolDetailSection::Output,
        part_state: Some("completed".into()),
        value: image_output("/server/image.png", hash, false),
    }
}

#[test]
fn output_refresh_keeps_only_the_exact_proven_image_identity() {
    for changed in [
        "none",
        "path",
        "hash",
        "size",
        "missing_hash",
        "missing_size",
        "mime",
    ] {
        let mut current = image_part(1, "known-hash", true);
        let mut incoming = image_output("/server/image.png", "known-hash", false);
        let attachment = &mut incoming["attachments"][0];
        match changed {
            "path" => attachment["source"]["path"] = json!("/server/new-reference.png"),
            "hash" => attachment["sha256"] = json!("new-hash"),
            "size" => attachment["size_bytes"] = json!(124),
            "missing_hash" => {
                attachment.as_object_mut().unwrap().remove("sha256");
            }
            "missing_size" => {
                attachment.as_object_mut().unwrap().remove("size_bytes");
            }
            "mime" => attachment["mime"] = json!("image/jpeg"),
            _ => {}
        }
        assert!(apply_tool_detail_value(
            &mut current,
            ToolDetailSection::Output,
            incoming
        ));
        assert_eq!(
            current.content["output"]["attachments"][0]["source"]["source"],
            if changed == "none" {
                "data_url"
            } else {
                "local_path"
            },
            "{changed}"
        );
    }
    let previous = image_part(1, "known-hash", true);
    let mut other_part = image_part(2, "known-hash", false);
    other_part.part_id += 1;
    merge_part_snapshot(&previous, &mut other_part);
    assert_eq!(
        other_part.content["output"]["attachments"][0]["source"]["source"],
        "local_path"
    );
}

#[test]
fn newer_attachment_snapshots_and_details_cannot_be_replaced_by_older_loaded_output() {
    let mut previous = image_part(1, "old-hash", true);
    previous.sections.push(LoadedPartSection {
        section: ToolDetailSection::Output,
        revision: 1,
    });
    let mut incoming = image_part(2, "new-hash", false);
    incoming.content["output"]["payload"] = serde_json::Value::Null;
    merge_part_snapshot(&previous, &mut incoming);
    assert_eq!(
        incoming.content["output"]["attachments"][0]["sha256"],
        "new-hash"
    );
    assert_eq!(
        incoming.content["output"]["attachments"][0]["source"]["source"],
        "local_path"
    );
    assert!(incoming.content["output"]["payload"].is_null());
    assert!(!tool_detail_section_loaded(
        &incoming,
        ToolDetailSection::Output
    ));

    let mut live = TranscriptState::default();
    live.merge_parts(vec![image_part(1, "same-image", true)]);
    let mut update = image_part(2, "same-image", false);
    update.content["output"]["payload"] = serde_json::Value::Null;
    assert!(live.merge_part(update));
    assert_eq!(
        live.parts[0].content["output"]["attachments"][0]["source"]["source"],
        "data_url"
    );
    assert!(live.parts[0].content["output"]["payload"].is_null());

    let mut state = TranscriptState::default();
    state.merge_parts(vec![image_part(2, "new-hash", true)]);
    let before = state.parts[0].content.clone();
    assert!(!state.finish_tool_detail_load(image_detail(1, "old-hash")));
    assert_eq!(state.parts[0].content, before);
    // An independent metadata revision does not invalidate an otherwise
    // identical output ETag; the previously verified preview can stay visible.
    assert!(state.finish_tool_detail_load(image_detail(1, "new-hash")));
    assert_eq!(state.parts[0].content, before);
    assert!(state.finish_tool_detail_load(image_detail(2, "new-hash")));
    assert!(!state.finish_tool_detail_load(image_detail(1, "new-hash")));
}

#[test]
fn switching_sessions_drops_preview_and_pending_detail_ownership() {
    let mut state = TranscriptState::default();
    state.reset(46, "first".into());
    state.merge_parts(vec![image_part(1, "same-hash", true)]);
    let pending = state
        .begin_tool_detail_load(874, ToolDetailSection::Output)
        .unwrap();
    state.reset(47, "unrelated".into());
    state.merge_parts(vec![image_part(1, "same-hash", false)]);
    assert!(!state.accept_tool_detail_load(874, ToolDetailSection::Output, pending));
    assert!(state.finish_tool_detail_load(image_detail(1, "same-hash")));
    assert_eq!(
        state.parts[0].content["output"]["attachments"][0]["source"]["source"],
        "local_path"
    );
}

fn image_presentation(hash: &str) -> agena_domain::PartDocument {
    serde_json::from_value(json!({"title":"Image","summary":"","blocks":[{
        "type":"media","artifact":{
            "uri":"file:///server/image.png","mime":"image/png",
            "sha256":hash,"size_bytes":123,"name":"same-name.png"
        }
    }]}))
    .unwrap()
}

#[test]
fn older_loaded_presentation_cannot_restore_media_from_a_previous_image_revision() {
    let mut previous = image_part(3, "image-a", false);
    previous.presentation = Some(image_presentation("image-a"));
    previous.sections.push(LoadedPartSection {
        section: ToolDetailSection::Presentation,
        revision: 3,
    });
    for presentation in [None, Some(image_presentation("image-b"))] {
        let mut incoming = image_part(4, "image-b", false);
        incoming.presentation = presentation.clone();
        merge_part_snapshot(&previous, &mut incoming);
        assert_eq!(incoming.presentation, presentation);
        assert!(
            !incoming
                .sections
                .iter()
                .any(|section| section.section == ToolDetailSection::Presentation)
        );
    }
    // Only the envelope changed: identical current raw image identity proves
    // that the independently cached presentation is still valid.
    let mut same_image = image_part(4, "image-a", false);
    merge_part_snapshot(&previous, &mut same_image);
    assert_eq!(same_image.presentation, previous.presentation);
    assert_eq!(same_image.sections[0].revision, 3);
}

#[test]
fn delayed_presentation_details_cannot_replace_the_current_image_but_same_image_etags_work() {
    let mut current = image_part(4, "image-b", false);
    current.presentation = Some(image_presentation("image-b"));
    let mut state = TranscriptState::default();
    state.merge_parts(vec![current]);
    let detail = |hash| agena_api::live::ToolDetailResource {
        part_id: 874,
        revision: 3,
        updated_at_ms: 3,
        section: ToolDetailSection::Presentation,
        part_state: None,
        value: serde_json::to_value(image_presentation(hash)).unwrap(),
    };
    assert!(!state.finish_tool_detail_load(detail("image-a")));
    assert_eq!(
        state.parts[0].presentation,
        Some(image_presentation("image-b"))
    );
    assert!(state.finish_tool_detail_load(detail("image-b")));
    assert_eq!(
        state.parts[0].presentation,
        Some(image_presentation("image-b"))
    );
    assert_eq!(state.parts[0].sections[0].revision, 3);
}

#[test]
fn a_write_acknowledgement_cannot_insert_unloaded_history_above_the_reader() {
    // The initial page is two messages; the POST /messages acknowledgement
    // carries a much wider recent window. Merging that window verbatim used to
    // prepend unread turns, which moved the reader off the reply they just
    // sent.
    let recent = vec![
        part(310, 310, "user", "text", "question two"),
        part(311, 311, "assistant", "text", "answer two"),
    ];
    let mut older = (300..310)
        .map(|id| part(id, id, "user", "text", "old turn"))
        .collect::<Vec<_>>();
    older.extend(recent.clone());

    let mut pinned = TranscriptState {
        session_id: Some(1),
        ..TranscriptState::default()
    };
    pinned.merge_parts(recent.clone());
    pinned.clamp_scroll(80, 8);
    pinned.scroll_to_bottom(80, 8);
    let lines_before = pinned.rendered(80).lines.len();
    pinned.merge_execution_parts(older.clone());
    assert_eq!(pinned.parts.len(), recent.len());
    assert_eq!(pinned.rendered(80).lines.len(), lines_before);
    pinned.clamp_scroll(80, 8);
    assert!(pinned.viewport.follow_tail);
    let max_scroll = pinned.max_scroll(80, 8);
    assert_eq!(pinned.viewport.top, max_scroll);

    let mut scrolled = TranscriptState {
        session_id: Some(1),
        ..TranscriptState::default()
    };
    scrolled.merge_parts(recent);
    scrolled.clamp_scroll(80, 3);
    scrolled.scroll_viewport_by_lines(80, 3, false, 1);
    let top_before = scrolled.viewport.top;
    let cursor_before = scrolled.interaction_line();
    scrolled.merge_execution_parts(older);
    scrolled.clamp_scroll(80, 3);
    assert_eq!(scrolled.parts.len(), 2);
    assert_eq!(scrolled.viewport.top, top_before);
    assert_eq!(scrolled.interaction_line(), cursor_before);
    assert!(!scrolled.viewport.follow_tail);
}

#[test]
fn a_write_acknowledgement_still_updates_loaded_parts_and_appends_new_ones() {
    let mut state = TranscriptState {
        session_id: Some(1),
        ..TranscriptState::default()
    };
    state.merge_parts(vec![
        part(310, 310, "user", "text", "question two"),
        part(311, 311, "assistant", "text", "answer two"),
    ]);
    let mut revised = part(311, 311, "assistant", "text", "answer two, longer");
    revised.revision = 2;
    revised.updated_at_ms = 2;
    let mut newer = part(312, 312, "user", "text", "question three");
    newer.created_at_ms = 312;
    state.merge_execution_parts(vec![
        part(300, 300, "user", "text", "old turn"),
        revised,
        newer,
    ]);
    assert_eq!(
        state
            .parts
            .iter()
            .map(|part| part.part_id)
            .collect::<Vec<_>>(),
        vec![310, 311, 312]
    );
    assert_eq!(state.parts[1].content["text"], "answer two, longer");
    assert_eq!(state.parts[2].content["text"], "question three");
}

fn distinct_part(id: i64, run: i64, role: &str, kind: &str, text: &str) -> PartResource {
    let mut result = part(id, run, role, kind, text);
    result.message_id = Some(run);
    result
}

fn find_line_containing(state: &mut TranscriptState, width: u16, needle: &str) -> usize {
    state
        .rendered(width)
        .lines
        .iter()
        .position(|line| line.text.contains(needle) || line.copy_text.contains(needle))
        .unwrap_or_else(|| panic!("missing rendered line containing {needle:?}"))
}

fn terminal_row_containing(
    terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
    needle: &str,
) -> usize {
    let buffer = terminal.backend().buffer();
    for y in buffer.area.y..buffer.area.bottom() {
        let mut row = String::new();
        let mut x = buffer.area.x;
        while x < buffer.area.right() {
            let symbol = buffer[(x, y)].symbol();
            row.push_str(symbol);
            x = x.saturating_add(symbol.width().max(1) as u16);
        }
        if row.contains(needle) {
            return usize::from(y);
        }
    }
    panic!("missing terminal row containing {needle:?}");
}

#[test]
fn viewport_anchor_survives_prepend_while_bottom_streaming_concurrently() {
    let width = 80;
    let height = 10;
    let mut state = TranscriptState {
        session_id: Some(1),
        ..TranscriptState::default()
    };
    let mut initial = Vec::new();
    for id in 100..112 {
        let role = if id % 2 == 0 { "user" } else { "assistant" };
        initial.push(part(id, id, role, "text", &format!("turn-marker-{id}")));
    }
    state.merge_parts(initial);
    state.clamp_scroll(width, height);

    // Scroll up into the middle of the transcript so follow_tail is off and
    // place the cursor on an anchored line inside the viewport.
    let anchor_text = "turn-marker-104";
    let anchor_line_before = find_line_containing(&mut state, width, anchor_text);
    let top_before = anchor_line_before.saturating_sub(2);
    state.viewport.follow_tail = false;
    state.viewport.top = top_before;
    state.install_cursor(width, height, anchor_line_before, None, false);
    state.ensure_visual_focus(width, height);
    let screen_row_before = find_line_containing(&mut state, width, anchor_text)
        .checked_sub(state.viewport_top())
        .expect("anchored line must be visible before prepend");

    // Simultaneously stream extra lines onto the tail part AND prepend older
    // history above the viewport. A naive global line-count diff would shift
    // the viewport downward by the streamed tail lines.
    let mut streamed_tail = part(
        111,
        111,
        "assistant",
        "text",
        "turn-marker-111\nstreamed line 1\nstreamed line 2\nstreamed line 3\nstreamed line 4\nstreamed line 5",
    );
    streamed_tail.revision = 2;
    streamed_tail.updated_at_ms = 2;
    state.parts.pop();
    state.parts.push(streamed_tail);

    let older = (50..60)
        .map(|id| {
            let role = if id % 2 == 0 { "user" } else { "assistant" };
            part(id, id, role, "text", &format!("older-history-{id}"))
        })
        .collect::<Vec<_>>();
    assert!(state.prepend_transcript_parts(older, vec![], width, height));

    let anchor_line_after = find_line_containing(&mut state, width, anchor_text);
    let screen_row_after = anchor_line_after
        .checked_sub(state.viewport_top())
        .expect("anchored line must stay visible after prepend");
    assert_eq!(screen_row_after, screen_row_before);
    assert_eq!(state.interaction_line(), Some(anchor_line_after));
    assert!(!state.viewport.follow_tail);
}

#[test]
fn viewport_anchor_survives_fold_expansion_and_grows_upward() {
    let width = 100;
    let height = 14;
    let mut state = TranscriptState {
        session_id: Some(1),
        detail_expanded_by_default: TranscriptDetailDefaults {
            activity_default_expanded: true,
            kind_defaults: BTreeMap::new(),
        },
        ..TranscriptState::default()
    };
    let mut parts = vec![distinct_part(1, 1, "assistant", "think", "step 1")];
    for id in 38..=40 {
        parts.push(distinct_part(
            id,
            1,
            "assistant",
            "think",
            &format!("step {id}"),
        ));
    }
    parts.push(distinct_part(
        41,
        1,
        "assistant",
        "text",
        "final-answer-below-fold",
    ));
    for id in 50..58 {
        parts.push(distinct_part(
            id,
            id,
            "user",
            "text",
            &format!("followup-{id}"),
        ));
    }
    state.parts = parts;
    state.transcript_folds.push(agena_tui_transcript::TranscriptFold {
        run_id: 1,
        run_ids: vec![1],
        anchor_part_id: 38,
        hidden_count: 36,
        next_cursor: Some("older-38".into()),
    });
    state.invalidate_render();

    // Position the viewport so the fold marker is at the top of the screen and
    // `step 38` is immediately below it.
    let fold_line = state
        .rendered(width)
        .nodes
        .iter()
        .find(|node| {
            matches!(
                node.key,
                TranscriptNodeKey::Activity {
                    content_id: TranscriptContentId::TranscriptFold { .. },
                    ..
                }
            )
        })
        .expect("fold marker node")
        .start_line;
    state.viewport.follow_tail = false;
    state.viewport.top = fold_line;
    state.install_cursor(width, height, fold_line, None, false);
    state.ensure_visual_focus(width, height);

    let anchor_text = "step 38";
    let screen_row_before = find_line_containing(&mut state, width, anchor_text)
        .checked_sub(state.viewport_top())
        .expect("step 38 must be visible before fold expand");

    // Partial fold reveal inserts older parts above `step 38`.
    let revealed_batch = (28..=37)
        .map(|id| distinct_part(id, 1, "assistant", "think", &format!("step {id}")))
        .collect::<Vec<_>>();
    assert!(state.merge_fold_parts(1, 38, revealed_batch, Some("older-28".into()), true));
    state.ensure_visual_focus(width, height);

    let screen_row_after_partial = find_line_containing(&mut state, width, anchor_text)
        .checked_sub(state.viewport_top())
        .expect("step 38 must stay visible after partial fold expand");
    assert_eq!(screen_row_after_partial, screen_row_before);

    // Full fold reveal removes the fold marker completely.
    let remaining_batch = (2..=27)
        .map(|id| distinct_part(id, 1, "assistant", "think", &format!("step {id}")))
        .collect::<Vec<_>>();
    assert!(state.merge_fold_parts(1, 28, remaining_batch, None, false));
    state.ensure_visual_focus(width, height);

    let screen_row_after_full = find_line_containing(&mut state, width, anchor_text)
        .checked_sub(state.viewport_top())
        .expect("step 38 must stay visible after full fold expand");
    assert_eq!(screen_row_after_full, screen_row_before);
}

#[tokio::test]
async fn expand_all_fold_batches_pages_into_single_commit_and_flushes_on_error() {
    let temp = tempfile::tempdir().unwrap();
    let backend = crate::TuiBackend::isolated_test_backend(temp.path().to_path_buf());
    let mut app = crate::App::new_with_backend(
        backend,
        crate::LaunchOptions::default(),
        I18n::english(),
    );
    app.transcript.session_id = Some(7);
    app.transcript.detail_expanded_by_default.activity_default_expanded = true;
    app.layout.transcript_body = ratatui::layout::Rect::new(0, 0, 100, 16);

    let mut parts = vec![distinct_part(1, 1, "assistant", "think", "step 1")];
    for id in 38..=40 {
        parts.push(distinct_part(
            id,
            1,
            "assistant",
            "think",
            &format!("step {id}"),
        ));
    }
    parts.push(distinct_part(
        41,
        1,
        "assistant",
        "text",
        "anchor-after-fold",
    ));
    for id in 50..60 {
        let role = if id % 2 == 0 { "user" } else { "assistant" };
        parts.push(distinct_part(
            id,
            id,
            role,
            "text",
            &format!("followup-{id}"),
        ));
    }
    app.transcript.parts = parts;
    app.transcript
        .transcript_folds
        .push(agena_tui_transcript::TranscriptFold {
            run_id: 1,
            run_ids: vec![1],
            anchor_part_id: 38,
            hidden_count: 10,
            next_cursor: Some("cursor-1".into()),
        });
    app.transcript.invalidate_render();

    let anchor_text = "step 38";
    let anchor_line = find_line_containing(&mut app.transcript, 100, anchor_text);
    app.transcript.viewport.follow_tail = false;
    app.transcript.viewport.top = anchor_line.saturating_sub(2);
    app.transcript
        .install_cursor(100, 16, anchor_line, None, false);
    app.transcript.ensure_visual_focus(100, 16);
    let screen_row_before = find_line_containing(&mut app.transcript, 100, anchor_text)
        .checked_sub(app.transcript.viewport_top())
        .unwrap();

    // First page arrives with has_more=true: must buffer without mutating parts.
    let initial_part_count = app.transcript.parts.len();
    app.handle_transcript_fold_parts_loaded(
        7,
        1,
        38,
        true,
        Ok(crate::app_backend::SessionTranscriptPage {
            parts: (33..=37)
                .map(|id| distinct_part(id, 1, "assistant", "think", &format!("step {id}")))
                .collect(),
            folds: vec![],
            next_cursor: Some("cursor-2".into()),
            has_more: true,
        }),
    );
    assert_eq!(app.transcript.parts.len(), initial_part_count);
    assert!(app.transcript.pending_fold_expand_all.contains_key(&1));

    // Final page arrives with has_more=false: commits all buffered pages once
    // while keeping `step 38` at the exact same screen row.
    app.handle_transcript_fold_parts_loaded(
        7,
        1,
        38,
        true,
        Ok(crate::app_backend::SessionTranscriptPage {
            parts: (28..=32)
                .map(|id| distinct_part(id, 1, "assistant", "think", &format!("step {id}")))
                .collect(),
            folds: vec![],
            next_cursor: None,
            has_more: false,
        }),
    );
    assert!(!app.transcript.pending_fold_expand_all.contains_key(&1));
    assert!(app.transcript.transcript_folds.is_empty());
    assert_eq!(app.transcript.parts.len(), initial_part_count + 10);
    app.transcript.ensure_visual_focus(100, 16);
    let screen_row_after = find_line_containing(&mut app.transcript, 100, anchor_text)
        .checked_sub(app.transcript.viewport_top())
        .unwrap();
    assert_eq!(screen_row_after, screen_row_before);

    // Error flush path: buffer one page for a second fold, then fail the next
    // page; the buffered parts must flush cleanly without losing progress.
    app.transcript
        .transcript_folds
        .push(agena_tui_transcript::TranscriptFold {
            run_id: 2,
            run_ids: vec![2],
            anchor_part_id: 200,
            hidden_count: 6,
            next_cursor: Some("c2-1".into()),
        });
    app.transcript
        .parts
        .push(part(200, 2, "assistant", "think", "run2-step-200"));
    app.transcript.invalidate_render();
    app.handle_transcript_fold_parts_loaded(
        7,
        2,
        200,
        true,
        Ok(crate::app_backend::SessionTranscriptPage {
            parts: vec![part(198, 2, "assistant", "think", "run2-step-198")],
            folds: vec![],
            next_cursor: Some("c2-2".into()),
            has_more: true,
        }),
    );
    assert!(app.transcript.pending_fold_expand_all.contains_key(&2));
    app.handle_transcript_fold_parts_loaded(
        7,
        2,
        200,
        true,
        Err(crate::UiFailure::internal("network timeout")),
    );
    assert!(!app.transcript.pending_fold_expand_all.contains_key(&2));
    assert!(app.transcript.parts.iter().any(|p| p.part_id == 198));
    assert!(app.transcript.transcript_fold_errors.contains_key(&2));
}

#[test]
fn viewport_anchor_survives_async_tool_detail_expansion_above_viewport() {
    let width = 90;
    let height = 10;
    let mut state = TranscriptState {
        session_id: Some(1),
        detail_expanded_by_default: TranscriptDetailDefaults {
            activity_default_expanded: true,
            kind_defaults: BTreeMap::new(),
        },
        ..TranscriptState::default()
    };
    let mut tool_part = distinct_part(10, 10, "assistant", "tool_call", "");
    tool_part.content = json!({
        "name": "shell.exec",
        "call_id": 1,
        "state": "completed",
        "lifecycle": { "start_ms": 0 },
    });
    let mut parts = vec![tool_part];
    for id in 20..30 {
        let role = if id % 2 == 0 { "user" } else { "assistant" };
        parts.push(distinct_part(
            id,
            id,
            role,
            "text",
            &format!("below-tool-msg-{id}"),
        ));
    }
    state.merge_parts(parts);
    // Expand the tool's Details and Output sections before the async detail
    // payload arrives so the newly loaded output expands above the viewport.
    if let Some(details_key) = state
        .rendered(width)
        .nodes
        .iter()
        .find(|node| {
            matches!(
                node.key,
                TranscriptNodeKey::ActivitySection {
                    section: agena_tui_transcript::TranscriptActivitySection::TechnicalDetails,
                    ..
                }
            )
        })
        .map(|node| node.key.clone())
    {
        state.node_expansions.insert(details_key, true);
        state.invalidate_render();
    }
    if let Some(output_key) = state
        .rendered(width)
        .nodes
        .iter()
        .find(|node| {
            matches!(
                node.key,
                TranscriptNodeKey::ActivitySection {
                    section: agena_tui_transcript::TranscriptActivitySection::Output,
                    ..
                }
            )
        })
        .map(|node| node.key.clone())
    {
        state.node_expansions.insert(output_key, true);
        state.invalidate_render();
    }
    state.clamp_scroll(width, height);

    let anchor_text = "below-tool-msg-24";
    let anchor_line_before = find_line_containing(&mut state, width, anchor_text);
    state.viewport.follow_tail = false;
    state.viewport.top = anchor_line_before.saturating_sub(2);
    state.install_cursor(width, height, anchor_line_before, None, false);
    state.ensure_visual_focus(width, height);
    let screen_row_before = find_line_containing(&mut state, width, anchor_text)
        .checked_sub(state.viewport_top())
        .expect("anchored message must be visible before tool detail load");

    // Expand the tool output section above the viewport with 20 lines of text.
    let big_output = (1..=20)
        .map(|i| format!("stdout line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.finish_tool_detail_load(agena_api::live::ToolDetailResource {
        part_id: 10,
        revision: 2,
        updated_at_ms: 2,
        section: ToolDetailSection::Output,
        part_state: Some("completed".into()),
        value: json!({
            "payload": { "text": big_output },
            "truncated": false,
        }),
    });
    state.ensure_visual_focus(width, height);

    let anchor_line_after = find_line_containing(&mut state, width, anchor_text);
    assert!(
        anchor_line_after > anchor_line_before,
        "tool detail above viewport should increase line indices below it"
    );
    let screen_row_after = anchor_line_after
        .checked_sub(state.viewport_top())
        .expect("anchored message must stay visible after tool detail load");
    assert_eq!(screen_row_after, screen_row_before);
}

#[test]
fn viewport_anchor_survives_terminal_width_resize_reflowing_markdown_above() {
    let temp = tempfile::tempdir().unwrap();
    let backend = crate::TuiBackend::isolated_test_backend(temp.path().to_path_buf());
    let mut app = crate::App::new_with_backend(
        backend,
        crate::LaunchOptions::default(),
        I18n::english(),
    );
    app.transcript.session_id = Some(1);
    app.transcript.session_title = "Resize Anchor".into();

    let long_markdown = (1..=6)
        .map(|i| {
            format!(
                "Paragraph {i}: semantic viewport anchoring must survive terminal width resize reflow without shifting the user's visible reading line."
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut parts = vec![
        distinct_part(1, 1, "user", "text", "explain reflow"),
        distinct_part(2, 2, "assistant", "text", &long_markdown),
    ];
    for id in 3..14 {
        let role = if id % 2 == 1 { "user" } else { "assistant" };
        parts.push(distinct_part(
            id,
            id,
            role,
            "text",
            &format!("anchor-row-{id}"),
        ));
    }
    app.transcript.merge_parts(parts);

    let height = 24;
    let wide_width = 100;
    let narrow_width = 48;
    let body_wide = wide_width - 1;
    let anchor_text = "anchor-row-6";

    let anchor_line_wide = find_line_containing(&mut app.transcript, body_wide, anchor_text);
    app.transcript.viewport.follow_tail = false;
    app.transcript.viewport.top = anchor_line_wide.saturating_sub(3);
    app.transcript
        .install_cursor(body_wide, height, anchor_line_wide, None, false);

    let mut wide_terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(wide_width, height)).unwrap();
    wide_terminal
        .draw(|frame| {
            let area = frame.area();
            app.render_transcript_surface(frame, area);
        })
        .unwrap();
    let y_before = terminal_row_containing(&wide_terminal, anchor_text);

    // Resize terminal narrower so the Markdown paragraphs above the viewport
    // reflow into many more lines.
    let mut narrow_terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(narrow_width, height)).unwrap();
    narrow_terminal
        .draw(|frame| {
            let area = frame.area();
            app.render_transcript_surface(frame, area);
        })
        .unwrap();
    let y_after = terminal_row_containing(&narrow_terminal, anchor_text);
    let anchor_line_narrow = find_line_containing(&mut app.transcript, narrow_width - 1, anchor_text);

    assert!(
        anchor_line_narrow > anchor_line_wide,
        "narrower width must reflow Markdown above the viewport into more lines (narrow={anchor_line_narrow}, wide={anchor_line_wide})"
    );
    assert_eq!(
        y_after, y_before,
        "anchored line must remain at the exact same terminal screen row across resize"
    );
}

#[test]
fn pending_nav_target_lands_deterministically_on_prepended_previous_message() {
    let width = 100;
    let height = 16;
    let mut state = TranscriptState {
        session_id: Some(1),
        ..TranscriptState::default()
    };

    let mut initial_parts = Vec::new();
    for (idx, id) in (104..114).enumerate() {
        let is_user = idx % 2 == 0;
        let role = if is_user { "user" } else { "assistant" };
        let mut p = distinct_part(id, id, role, "text", &format!("loaded-msg-{id}"));
        if is_user {
            p.user_message_ordinal = Some(4 + (idx as u64 / 2));
        }
        initial_parts.push(p);
    }
    state.merge_parts(initial_parts);
    state.transcript_has_more = true;

    let top_line = find_line_containing(&mut state, width, "loaded-msg-104");
    state.viewport.follow_tail = false;
    state.viewport.top = 0;
    state.install_cursor(width, height, top_line, None, false);

    // Already at the topmost loaded message: in-page previous-message jump
    // reports no movement and plans a cross-page target.
    assert!(!state.move_cursor_by_messages(width, height, TranscriptMoveDirection::Up, 1));
    let planned = state
        .plan_previous_message_cross_page_nav(width)
        .expect("should plan cross-page previous-message navigation target");
    assert_eq!(planned.user_message_ordinal, Some(3));
    assert_eq!(
        planned.previous_before_entry_id,
        Some(agena_tui_transcript::TranscriptEntryId::StoredMessage(104))
    );
    assert_eq!(planned.screen_row, 2);

    state.pending_nav_target = Some(planned);

    // An intermediate render before older history arrives must preserve
    // pending_nav_target rather than consuming it prematurely.
    state.invalidate_render();
    let _ = state.rendered(width);
    assert!(state.pending_nav_target.is_some());

    // Prepend older turns (ordinals 2 and 3, ending with assistant reply 103
    // right before 104).
    let mut older = Vec::new();
    for (idx, id) in (98..=103).enumerate() {
        let is_user = idx % 2 == 0;
        let role = if is_user { "user" } else { "assistant" };
        let mut p = distinct_part(id, id, role, "text", &format!("older-msg-{id}"));
        if is_user {
            p.user_message_ordinal = Some(1 + (idx as u64 / 2));
        }
        older.push(p);
    }
    assert!(state.prepend_transcript_parts(older, vec![], width, height));

    assert!(
        state.pending_nav_target.is_none(),
        "pending_nav_target should be consumed on the single post-prepend render"
    );
    let expected_line = {
        let rendered = state.rendered(width);
        let target_node = rendered
            .nodes
            .iter()
            .find(|node| {
                node.key
                    == TranscriptNodeKey::Entry {
                        entry_id: agena_tui_transcript::TranscriptEntryId::StoredMessage(103),
                    }
            })
            .expect("prepended previous message 103 should be rendered");
        let line = message_target_line(rendered, target_node);
        assert!(
            rendered.lines[line].text.contains("older-msg-103"),
            "target line should be inside older-msg-103, got: {:?}",
            rendered.lines[line].text
        );
        line
    };
    assert_eq!(state.interaction_line(), Some(expected_line));
    assert_eq!(
        expected_line.checked_sub(state.viewport_top()),
        Some(2),
        "newly loaded previous message should land at deterministic screen_row = 2"
    );
    assert!(!state.viewport.follow_tail);
}
