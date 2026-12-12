use super::super::{
    DIFF_PREVIEW_ROWS, DiffPatch, I18n, Modifier, RenderedLine, Style, command_cwd_line,
    compact_tool_invocation_name, literal_json, operation_block_copy_text,
    push_actionable_activity_headline, push_activity_headline, push_code_block, push_diff_patch,
    push_expanded_markdown, push_expanded_tool_text, push_label_value, push_multiline,
    push_section_heading, push_single_line, stream_label, table_markdown, tool_invocation_input,
    tool_status_color,
};
use super::request_render::render_file_changes;
use crate::layout::{BODY_PREFIX, DETAIL_PREFIX, NESTED_PREFIX};
use crate::part_headline::{
    attachment_fallback_label, operation_outcome, operation_title, part_headline,
};
use crate::ui_text;
use crate::{PartExecutionStatusResource, ToolCallView, TranscriptEntryPart};
use agena_domain::{AttachmentItem, AttachmentSource, CommandOutputStream, ViewBlock};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub(crate) struct ToolExecutionSectionRender {
    pub start_line: usize,
    pub end_line: usize,
    pub copy_text: String,
    pub expanded: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolExecutionRender {
    pub headline_end: usize,
    pub details: Option<ToolExecutionSectionRender>,
    pub render_data: Option<ToolExecutionSectionRender>,
    pub metadata: Option<ToolExecutionSectionRender>,
    pub input: Option<ToolExecutionSectionRender>,
    pub output: Option<ToolExecutionSectionRender>,
    pub presentation: Option<ToolExecutionSectionRender>,
    pub visible_copy_text: String,
}

#[derive(Clone, Copy)]
pub(crate) struct ToolSectionExpansions {
    pub details: bool,
    pub input: bool,
    pub output: bool,
    pub metadata: bool,
    pub render_data: bool,
    /// Export and pager requests render the complete primary presentation.
    pub full_presentation: bool,
}

pub(crate) fn render_tool_execution_with_sections(
    part: &TranscriptEntryPart,
    sections: ToolSectionExpansions,
    tool: &ToolCallView,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    expanded: bool,
) -> ToolExecutionRender {
    let outcome = operation_outcome(part, tool, i18n);
    let notification =
        part.status == PartExecutionStatusResource::Completed && is_interaction_notification(tool);
    let summary_body = expanded
        .then(|| presentation_summary(tool, notification, outcome.as_deref()))
        .flatten();
    let body_is_primary = outcome.is_some()
        || summary_body.is_some()
        || !tool.presentation.blocks.is_empty()
        || !tool.attachments().is_empty();
    let mut title;
    let summary;
    if expanded && body_is_primary {
        title = operation_title(part, tool, i18n);
        trim_repeated_title_fact(&mut title, outcome.as_deref());
        trim_repeated_title_fact(&mut title, summary_body.as_deref());
        for block in &tool.presentation.blocks {
            if let ViewBlock::Command {
                command,
                stdout,
                stderr,
                ..
            } = block
            {
                trim_repeated_title_fact(&mut title, Some(command));
                for output in [stdout, stderr] {
                    let first_line = output.lines().find(|line| !line.trim().is_empty());
                    trim_repeated_title_fact(&mut title, first_line);
                }
            }
        }
        summary = String::new();
    } else {
        let headline = part_headline(part, i18n);
        title = headline.title;
        summary = headline.summary;
        trim_repeated_title_fact(&mut title, outcome.as_deref());
    }
    if title.is_empty() {
        title = compact_tool_invocation_name(&tool.operation.invocation);
    }

    let headline_start = out.len();
    if !expanded && outcome.is_some() {
        push_actionable_activity_headline(out, part.status, false, &title, &summary, width, i18n);
    } else {
        push_activity_headline(
            out,
            part.status,
            expanded,
            true,
            &title,
            &summary,
            width,
            i18n,
        );
    }
    if notification {
        patch_notification_icon(&mut out[headline_start], tool);
    }
    let details = render_tool_detail_sections(
        part,
        sections,
        tool,
        out,
        width,
        i18n,
        expanded,
        outcome.as_deref(),
        summary_body.as_deref(),
    );
    let visible_copy_text = if expanded {
        [title, details.visible_copy_text]
            .into_iter()
            .filter(|section| !section.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    } else {
        String::new()
    };
    ToolExecutionRender {
        visible_copy_text,
        ..details
    }
}

fn trim_repeated_title_fact(title: &mut String, fact: Option<&str>) {
    let Some(fact) = fact.filter(|fact| !fact.trim().is_empty()) else {
        return;
    };
    let fact = crate::content::content_status_text(fact);
    if *title == fact {
        title.clear();
        return;
    }
    let segment = format!(" · {fact}");
    if let Some((action, tail)) = title.split_once(&segment)
        && (tail.is_empty() || tail.starts_with(" · "))
    {
        *title = format!("{action}{tail}");
    }
}

/// Interaction operations have already rendered their own headline and controls.
pub(crate) fn render_tool_detail_sections_with_sections(
    part: &TranscriptEntryPart,
    sections: ToolSectionExpansions,
    tool: &ToolCallView,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    expanded: bool,
) -> ToolExecutionRender {
    let outcome = expanded
        .then(|| operation_outcome(part, tool, i18n))
        .flatten();
    let summary = expanded
        .then(|| presentation_summary(tool, false, outcome.as_deref()))
        .flatten();
    render_tool_detail_sections(
        part,
        sections,
        tool,
        out,
        width,
        i18n,
        expanded,
        outcome.as_deref(),
        summary.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_tool_detail_sections(
    part: &TranscriptEntryPart,
    sections: ToolSectionExpansions,
    tool: &ToolCallView,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    expanded: bool,
    outcome: Option<&str>,
    summary: Option<&str>,
) -> ToolExecutionRender {
    let headline_end = out.len();
    if !expanded {
        return ToolExecutionRender {
            headline_end,
            details: None,
            render_data: None,
            metadata: None,
            input: None,
            output: None,
            presentation: None,
            visible_copy_text: String::new(),
        };
    }

    let mut visible_copy_sections = Vec::new();
    let permission_copy = render_resolved_permissions(tool, out, width, i18n, outcome);
    visible_copy_sections.push(permission_copy);
    if let Some(reason) = outcome {
        let title_key = if part.status == PartExecutionStatusResource::Failed {
            "activity-section-error"
        } else {
            "activity-section-outcome"
        };
        let title = ui_text::t(i18n, title_key);
        let style = Style::default().fg(tool_status_color(part.status));
        push_section_heading(
            out,
            &format!("  › {title}"),
            style.add_modifier(Modifier::BOLD),
            width,
        );
        let prefix = if usize::from(width) > DETAIL_PREFIX.len() {
            DETAIL_PREFIX
        } else {
            ""
        };
        push_expanded_tool_text(out, prefix, reason, style, width);
        visible_copy_sections.push(format!("{title}\n{reason}"));
    }

    // Human output is visible as soon as the operation opens. Each technical
    // disclosure below owns the work of formatting its own payload.
    let presentation_start = out.len();
    let presentation_text = render_tool_presentation_body(
        tool,
        out,
        width,
        i18n,
        outcome,
        summary,
        sections.full_presentation,
    );
    let presentation = ToolExecutionSectionRender {
        start_line: presentation_start,
        end_line: out.len(),
        copy_text: presentation_text.clone(),
        expanded: true,
    };
    visible_copy_sections.push(presentation_text);
    let details = render_detail_section_with_body(
        out,
        &ui_text::t(i18n, "tool-technical-details"),
        sections.details,
        width,
        |out| {
            let Some(error) = &tool.operation.error else {
                return String::new();
            };
            let failure = &error.failure;
            let text = literal_json(&serde_json::json!({
                "id": failure.id,
                "code": failure.code,
                "category": failure.category,
                "responsibility": failure.responsibility,
                "retry": failure.retry,
                "recovery": failure.recovery,
                "impact": failure.impact,
            }));
            let title = ui_text::t(i18n, "failure-detail-section-title");
            push_section_heading(
                out,
                &format!("    › {title}"),
                Style::default().add_modifier(Modifier::BOLD),
                width,
            );
            push_expanded_tool_text(out, NESTED_PREFIX, &text, Style::default(), width);
            format!("{title}\n{text}")
        },
    );
    visible_copy_sections.push(details.copy_text.clone());
    if !sections.details {
        return ToolExecutionRender {
            headline_end,
            details: Some(details),
            render_data: None,
            metadata: None,
            input: None,
            output: None,
            presentation: Some(presentation),
            visible_copy_text: join_copy_sections(visible_copy_sections),
        };
    }

    let nested_start = out.len();
    let width = width.saturating_sub(2);
    let input = render_payload_section(
        out,
        "tool-detail-input",
        sections.input,
        width,
        i18n,
        || {
            tool.input_loaded
                .then(|| tool_invocation_input(&tool.operation.invocation))
        },
    );
    let output = render_payload_section(
        out,
        "tool-detail-output",
        sections.output,
        width,
        i18n,
        || {
            tool.output_loaded.then(|| {
                serde_json::to_value(&tool.operation.output)
                    .expect("raw tool output is JSON serializable")
            })
        },
    );
    let metadata = render_payload_section(
        out,
        "tool-detail-metadata",
        sections.metadata,
        width,
        i18n,
        || {
            tool.metadata_loaded.then(|| {
                serde_json::to_value(&tool.operation.metadata)
                    .expect("tool metadata is JSON serializable")
            })
        },
    );
    let render_data = render_payload_section(
        out,
        "tool-presentation-data",
        sections.render_data,
        width,
        i18n,
        || Some(technical_presentation(tool, outcome)),
    );
    visible_copy_sections.extend(
        [&input, &output, &metadata, &render_data].map(|section| section.copy_text.clone()),
    );

    for line in &mut out[nested_start..] {
        line.text.insert_str(0, "  ");
        if let Some(rich) = &mut line.rich_line {
            rich.spans.insert(0, ratatui::text::Span::raw("  "));
        }
        line.copy_column += 2;
        for placement in &mut line.math {
            placement.column = placement.column.saturating_add(2);
        }
        for segment in &mut line.copy_segments {
            segment.display_column += 2;
        }
    }
    ToolExecutionRender {
        headline_end,
        details: Some(details),
        render_data: Some(render_data),
        metadata: Some(metadata),
        input: Some(input),
        output: Some(output),
        presentation: Some(presentation),
        visible_copy_text: join_copy_sections(visible_copy_sections),
    }
}

fn join_copy_sections(mut sections: Vec<String>) -> String {
    sections.retain(|section| !section.trim().is_empty());
    sections.join("\n\n")
}

fn render_detail_section_with_body(
    out: &mut Vec<RenderedLine>,
    title: &str,
    expanded: bool,
    width: u16,
    render_body: impl FnOnce(&mut Vec<RenderedLine>) -> String,
) -> ToolExecutionSectionRender {
    let start_line = out.len();
    push_section_heading(
        out,
        &format!("  {} {title}", if expanded { "▾" } else { "▸" }),
        Style::default()
            .fg(agena_tui_components::theme::special_color())
            .add_modifier(Modifier::BOLD),
        width,
    );
    let copy_text = if expanded {
        render_body(out)
    } else {
        String::new()
    };
    ToolExecutionSectionRender {
        start_line,
        end_line: out.len(),
        copy_text,
        expanded,
    }
}

fn render_payload_section(
    out: &mut Vec<RenderedLine>,
    title_key: &str,
    expanded: bool,
    width: u16,
    i18n: &I18n,
    load_value: impl FnOnce() -> Option<Value>,
) -> ToolExecutionSectionRender {
    let title = ui_text::t(i18n, title_key);
    render_detail_section_with_body(out, &title, expanded, width, |out| {
        if let Some(value) = load_value() {
            let text = technical_json_text(value);
            push_expanded_tool_text(out, DETAIL_PREFIX, &text, Style::default(), width);
            format!("{title}\n{text}")
        } else {
            push_expanded_tool_text(
                out,
                DETAIL_PREFIX,
                &ui_text::t(i18n, "content-loading"),
                Style::default(),
                width,
            );
            String::new()
        }
    })
}

fn technical_json_text(mut value: Value) -> String {
    fn summarize_inline_data(value: &mut Value) {
        match value {
            Value::String(text) if text.starts_with("data:") => {
                if let Some((header, body)) = text.split_once(',') {
                    let mime: String = header["data:".len()..]
                        .split(';')
                        .next()
                        .unwrap_or("application/octet-stream")
                        .chars()
                        .take(128)
                        .collect();
                    *text = format!(
                        "[embedded {mime} data: {} encoded bytes omitted]",
                        body.len()
                    );
                }
            }
            Value::Array(values) => {
                for value in values {
                    summarize_inline_data(value);
                }
            }
            Value::Object(object) => {
                for value in object.values_mut() {
                    summarize_inline_data(value);
                }
            }
            _ => {}
        }
    }
    // Pixel bytes stay in the bounded preview cache. Technical rows and their
    // copy projection retain metadata without materializing megabytes of text.
    summarize_inline_data(&mut value);
    literal_json(&value)
}

fn technical_presentation(tool: &ToolCallView, outcome: Option<&str>) -> Value {
    let presentation = &tool.presentation;
    if outcome.is_none() {
        return serde_json::to_value(presentation).expect("presentation is serializable");
    }
    let mut title = presentation.title.clone();
    trim_repeated_title_fact(&mut title, outcome);
    let summary = if Some(presentation.summary.trim()) == outcome {
        ""
    } else {
        &presentation.summary
    };
    serde_json::json!({
        "title": title,
        "summary": summary,
        "blocks": presentation.blocks.iter().filter(|block| !repeats_outcome(block, outcome)).collect::<Vec<_>>(),
    })
}

fn presentation_summary<'a>(
    tool: &'a ToolCallView,
    notification: bool,
    outcome: Option<&str>,
) -> Option<std::borrow::Cow<'a, str>> {
    if tool.presentation.blocks.iter().any(|block| {
        !matches!(
            block,
            ViewBlock::ShellProcess { .. }
                | ViewBlock::MonitorSubscription { .. }
                | ViewBlock::AgentSession { .. }
                | ViewBlock::BrowserPage { .. }
        )
    }) {
        return None;
    }
    if notification {
        let text = tool.model_text();
        if !text.trim().is_empty() {
            return Some(std::borrow::Cow::Owned(text));
        }
    }
    let summary = tool.summary().trim();
    (!summary.is_empty() && Some(summary) != outcome)
        .then(|| std::borrow::Cow::Borrowed(tool.summary()))
}

fn repeats_outcome(block: &ViewBlock, outcome: Option<&str>) -> bool {
    matches!(
        block,
        ViewBlock::Text { .. } | ViewBlock::Markdown { .. } | ViewBlock::Log { .. }
    ) && outcome.is_some_and(|reason| block.text_value().is_some_and(|text| text.trim() == reason))
}

fn render_tool_presentation_body(
    tool: &ToolCallView,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    outcome: Option<&str>,
    summary: Option<&str>,
    full_presentation: bool,
) -> String {
    let mut copy_sections = Vec::new();
    if let Some(summary) = summary {
        push_expanded_markdown(out, BODY_PREFIX, summary, width, i18n);
        copy_sections.push(summary.to_owned());
    }
    let blocks = prepare_operation_blocks(tool.presentation.blocks.iter().filter(|block| {
        if repeats_outcome(block, outcome) {
            return false;
        }
        if let ViewBlock::Media { artifact, .. } = block
            && media_has_output_descriptor(tool, artifact)
        {
            return false;
        }
        tool.operation.user_input.requests.is_empty()
            || !matches!(
                block.block_id(),
                Some("answers" | "interaction-answers" | "interaction-meta")
            )
    }));
    let diff_paths = diff_paths(&blocks);
    render_prepared_blocks(
        &blocks,
        out,
        width,
        i18n,
        &diff_paths,
        ContentObservation {
            frames: &tool.contents,
            errors: &tool.content_errors,
        },
        if full_presentation {
            usize::MAX
        } else {
            DIFF_PREVIEW_ROWS
        },
    );
    copy_sections.extend(blocks.iter().map(|block| {
        match (block.view, &block.diff) {
            (_, Some(diff)) => diff.source.clone(),
            (ViewBlock::Content { resource, .. }, None) => {
                tool_content_copy_text(tool, resource, i18n)
            }
            (ViewBlock::FileChanges { changes, .. }, None) => changes
                .iter()
                .filter(|change| !diff_paths.contains(change.path.as_str()))
                .map(|change| super::super::file_change_list_item_text(change, i18n))
                .collect::<Vec<_>>()
                .join("\n"),
            (ViewBlock::Media { artifact, .. }, None) => {
                attachment_fallback_label(&output_attachment(&artifact.clone().into()), i18n)
            }
            (view, None) => operation_block_copy_text(view, i18n),
        }
    }));
    for attachment in tool.attachments() {
        copy_sections.push(render_output_attachment(attachment, out, width, i18n));
    }
    join_copy_sections(copy_sections)
}

fn render_resolved_permissions(
    tool: &ToolCallView,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    outcome: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    for record in &tool.operation.authorization.permissions {
        let Some(reply) = &record.reply else {
            continue;
        };
        let title = ui_text::t(i18n, "overlay-permission-studio-title");
        let decision = ui_text::permission_reply_label(i18n, reply.kind);
        let mut line = format!("{title} · {decision}");
        if let Some(reason) = [
            reply.reason.as_deref().unwrap_or_default(),
            &record.request.reason,
            &record.request.explanation,
        ]
        .into_iter()
        .map(str::trim)
        .find(|reason| !reason.is_empty())
            && Some(reason) != outcome
        {
            line.push_str(" · ");
            line.push_str(&crate::content::content_status_text(reason));
        }
        push_expanded_tool_text(
            out,
            BODY_PREFIX,
            &line,
            Style::default().fg(agena_tui_components::theme::muted_color()),
            width,
        );
        lines.push(line);
    }
    lines.join("\n")
}

fn output_attachment(item: &agena_domain::AttachmentItem) -> agena_api::resource::PartAttachment {
    use agena_api::resource::{PartAttachment, PartAttachmentKind, PartAttachmentSource};
    use agena_domain::AttachmentKind;

    PartAttachment {
        kind: match item.kind {
            AttachmentKind::Image => PartAttachmentKind::Image,
            AttachmentKind::Audio => PartAttachmentKind::Audio,
            AttachmentKind::Video => PartAttachmentKind::Video,
            AttachmentKind::Pdf => PartAttachmentKind::Pdf,
            AttachmentKind::File => PartAttachmentKind::File,
        },
        mime: item.mime.clone(),
        source: PartAttachmentSource::from(&item.source),
        filename: item.filename.clone(),
        title: item.title.clone(),
        size_bytes: item.size_bytes,
        sha256: item.sha256.clone(),
        width: item.width,
        height: item.height,
        duration_ms: item.duration_ms,
        page_count: item.page_count,
    }
}

fn render_output_attachment(
    item: &AttachmentItem,
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
) -> String {
    let item = output_attachment(item);
    let label = attachment_fallback_label(&item, i18n);
    if !super::super::transcript_ast::render_attachment_image(out, BODY_PREFIX, &item, width, i18n)
    {
        push_label_value(
            out,
            "  - ",
            &label,
            Style::default().fg(agena_tui_components::theme::muted_color()),
            width,
        );
    }
    label
}

fn artifact_matches_attachment(
    artifact: &agena_domain::ArtifactRef,
    attachment: &agena_domain::AttachmentItem,
) -> bool {
    if artifact
        .sha256
        .as_ref()
        .filter(|hash| !hash.is_empty())
        .is_some_and(|hash| attachment.sha256.as_ref() == Some(hash))
    {
        return true;
    }
    match &attachment.source {
        AttachmentSource::Url { url } | AttachmentSource::DataUrl { url } => artifact.uri == *url,
        AttachmentSource::LocalPath { path } => {
            artifact
                .uri
                .strip_prefix("file://")
                .unwrap_or(&artifact.uri)
                == path
        }
        _ => false,
    }
}

fn media_has_output_descriptor(tool: &ToolCallView, artifact: &agena_domain::ArtifactRef) -> bool {
    let canonical = tool
        .raw_output()
        .map_or(&[][..], |raw| raw.attachments.as_slice());
    if canonical
        .iter()
        .chain(tool.attachments())
        .any(|attachment| artifact_matches_attachment(artifact, attachment))
    {
        return true;
    }

    // Unavailable descriptors can lose their source and checksum. Match a
    // unique remaining name and MIME so a stale Media block can't resurrect it.
    let Some(name) = artifact.name.as_deref().filter(|name| !name.is_empty()) else {
        return false;
    };
    let mut matches = tool.attachments().iter().filter(|attachment| {
        artifact.mime.eq_ignore_ascii_case(&attachment.mime)
            && (attachment.filename.as_deref() == Some(name)
                || attachment.title.as_deref() == Some(name))
    });
    matches
        .next()
        .is_some_and(|attachment| attachment.source.is_unavailable())
        && matches.next().is_none()
}

fn tool_content_copy_text(
    tool: &ToolCallView,
    resource: &agena_domain::ContentRef,
    i18n: &I18n,
) -> String {
    let frame = tool.contents.get(&resource.resource_id);
    let mut text = String::new();
    if let Some(frame) = frame {
        if let Some(notice) = frame.truncation_notice() {
            text.push_str(&format!("[{}]\n", i18n.text(notice)));
        }
        if let Some(document) = &frame.document {
            let document_text = join_copy_sections(
                document
                    .blocks
                    .iter()
                    .map(|block| operation_block_copy_text(block, i18n))
                    .collect(),
            );
            if !document_text.is_empty() {
                text.push_str(&document_text);
                if !frame.lines.is_empty() || !frame.text.is_empty() {
                    text.push_str("\n\n");
                }
            }
        }
        if frame.resource.kind == agena_domain::ContentKind::Text {
            text.push_str(&frame.text);
        }
        for (index, line) in frame.lines.iter().enumerate() {
            if index > 0 && !frame.wrapped.get(index - 1).copied().unwrap_or(false) {
                text.push('\n');
            }
            for span in &line.spans {
                text.push_str(&span.content);
            }
        }
    }
    let error = tool
        .content_errors
        .get(&resource.resource_id)
        .map(String::as_str)
        .or_else(|| frame.and_then(|frame| frame.resource.capture_error.as_deref()));
    if let Some(error) = error {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&crate::content::content_status_text(error));
    }
    crate::sanitize_terminal_text(&text)
}

fn is_interaction_notification(tool: &ToolCallView) -> bool {
    tool.metadata_value("agena.effect")
        .and_then(Value::as_str)
        .is_some_and(|effect| effect == "notification")
        || matches!(
            compact_tool_invocation_name(&tool.operation.invocation).as_str(),
            "interaction.notify" | "agena_interaction_notify" | "interaction_notify"
        )
}

fn patch_notification_icon(line: &mut RenderedLine, tool: &ToolCallView) {
    if let Some((icon, color)) = match tool
        .metadata_value("agena.notification.level")
        .and_then(Value::as_str)
    {
        Some("warning") => Some(("▲", agena_tui_components::theme::warning_color())),
        Some("error") => Some(("◆", agena_tui_components::theme::danger_color())),
        Some("success") => Some(("●", agena_tui_components::theme::success_color())),
        _ => None,
    } && let Some(rich) = &mut line.rich_line
        && let Some(span) = rich.spans.get_mut(2)
    {
        span.content = icon.into();
        span.style = Style::default().fg(color);
        line.text = agena_tui_components::text::line_plain_text(rich);
    }
}

struct PreparedBlock<'a> {
    view: &'a ViewBlock,
    diff: Option<DiffPatch>,
}

fn prepare_operation_blocks<'a>(
    blocks: impl IntoIterator<Item = &'a ViewBlock>,
) -> Vec<PreparedBlock<'a>> {
    blocks
        .into_iter()
        .map(|view| PreparedBlock {
            view,
            diff: match view {
                ViewBlock::Diff { diff, .. } => Some(DiffPatch::parse(diff)),
                _ => None,
            },
        })
        .collect()
}

fn diff_paths<'a>(blocks: &'a [PreparedBlock<'_>]) -> BTreeSet<&'a str> {
    blocks
        .iter()
        .filter_map(|block| block.diff.as_ref())
        .flat_map(|diff| &diff.files)
        .flat_map(|file| [file.path.as_str(), file.old_path.as_str()])
        .filter(|path| !path.is_empty())
        .collect()
}

struct ContentObservation<'a> {
    pub frames: &'a std::collections::BTreeMap<
        agena_domain::ContentId,
        std::sync::Arc<crate::content::ContentFrame>,
    >,
    pub errors: &'a std::collections::BTreeMap<agena_domain::ContentId, String>,
}

pub(crate) fn render_operation_blocks(
    blocks: &[ViewBlock],
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
) {
    let blocks = prepare_operation_blocks(blocks);
    render_prepared_blocks(
        &blocks,
        out,
        width,
        i18n,
        &diff_paths(&blocks),
        ContentObservation {
            frames: &Default::default(),
            errors: &Default::default(),
        },
        usize::MAX,
    );
}

fn render_prepared_blocks(
    blocks: &[PreparedBlock],
    out: &mut Vec<RenderedLine>,
    width: u16,
    i18n: &I18n,
    diff_paths: &BTreeSet<&str>,
    observation: ContentObservation<'_>,
    mut diff_rows: usize,
) {
    let ContentObservation {
        frames: contents,
        errors: content_errors,
    } = observation;
    let mut omitted_diff_rows = 0;
    for block in blocks {
        if let Some(diff) = &block.diff {
            let start = out.len();
            omitted_diff_rows += push_diff_patch(out, BODY_PREFIX, diff, width, i18n, diff_rows);
            diff_rows = diff_rows.saturating_sub(out.len() - start);
            continue;
        }
        match block.view {
            ViewBlock::Progress {
                completed, total, ..
            } => {
                let label = operation_block_copy_text(block.view, i18n);
                push_single_line(
                    out,
                    BODY_PREFIX,
                    &label,
                    Style::default().fg(agena_tui_components::theme::accent_color()),
                    width,
                );
                if let Some(total) = total.filter(|total| *total > 0) {
                    let columns = usize::from(width)
                        .saturating_sub(BODY_PREFIX.len() + 2)
                        .min(36);
                    let filled = (u128::from(*completed).saturating_mul(columns as u128)
                        / u128::from(total)) as usize;
                    push_single_line(
                        out,
                        BODY_PREFIX,
                        &format!(
                            "[{}{}]",
                            "━".repeat(filled.min(columns)),
                            "─".repeat(columns.saturating_sub(filled))
                        ),
                        Style::default().fg(agena_tui_components::theme::accent_color()),
                        width,
                    );
                }
            }
            ViewBlock::Content {
                resource, format, ..
            } => crate::content::render_content_with_diff_limit(
                contents
                    .get(&resource.resource_id)
                    .map(std::sync::Arc::as_ref),
                out,
                width,
                i18n,
                content_errors
                    .get(&resource.resource_id)
                    .map(String::as_str),
                *format,
                &mut diff_rows,
            ),
            ViewBlock::Text { text, .. } => {
                push_expanded_tool_text(out, BODY_PREFIX, text, Style::default(), width);
            }
            ViewBlock::Markdown { text, .. } => {
                push_expanded_markdown(out, BODY_PREFIX, text, width, i18n);
            }
            ViewBlock::Command {
                command,
                cwd,
                exit_code,
                stdout,
                stderr,
                ..
            } => {
                let command = crate::sanitize_terminal_text(command);
                if !command.trim().is_empty() {
                    let lines = command.lines().collect::<Vec<_>>();
                    push_code_block(out, BODY_PREFIX, &lines, "sh", width, i18n);
                }
                if let Some(cwd) = command_cwd_line(cwd.as_deref(), i18n) {
                    push_expanded_tool_text(
                        out,
                        DETAIL_PREFIX,
                        &cwd,
                        Style::default().fg(agena_tui_components::theme::muted_color()),
                        width,
                    );
                }
                push_expanded_tool_text(out, DETAIL_PREFIX, stdout, Style::default(), width);
                if !stderr.trim().is_empty() {
                    let style = Style::default().fg(agena_tui_components::theme::danger_color());
                    push_label_value(
                        out,
                        DETAIL_PREFIX,
                        stream_label(&CommandOutputStream::Stderr),
                        style,
                        width,
                    );
                    push_expanded_tool_text(out, DETAIL_PREFIX, stderr, style, width);
                }
                if let Some(exit_code) = exit_code
                    && *exit_code != 0
                {
                    push_label_value(
                        out,
                        DETAIL_PREFIX,
                        &ui_text::operation_command_exit_line(i18n, *exit_code),
                        Style::default().fg(agena_tui_components::theme::muted_color()),
                        width,
                    );
                }
            }
            ViewBlock::Diff { .. } => unreachable!("diffs are parsed before rendering"),
            ViewBlock::FileChanges { changes, .. } => {
                let remaining = changes
                    .iter()
                    .filter(|change| !diff_paths.contains(change.path.as_str()));
                render_file_changes(remaining, out, width, i18n);
            }
            ViewBlock::SearchResults { items, .. } => {
                let heading = ui_text::operation_search_heading(i18n, None);
                push_section_heading(
                    out,
                    &format!("  {heading}"),
                    Style::default()
                        .fg(agena_tui_components::theme::accent_color())
                        .add_modifier(Modifier::BOLD),
                    width,
                );
                for result in items {
                    push_label_value(
                        out,
                        "    - ",
                        result.title.as_str(),
                        Style::default(),
                        width,
                    );
                    push_multiline(
                        out,
                        NESTED_PREFIX,
                        result.url.as_str(),
                        Style::default().fg(agena_tui_components::theme::muted_color()),
                        width,
                    );
                    if let Some(snippet) = &result.snippet
                        && !snippet.trim().is_empty()
                    {
                        push_multiline(out, NESTED_PREFIX, snippet, Style::default(), width);
                    }
                }
            }
            ViewBlock::Media { artifact, .. } => {
                render_output_attachment(&artifact.clone().into(), out, width, i18n);
            }
            ViewBlock::Table { columns, rows, .. } => {
                push_expanded_markdown(
                    out,
                    BODY_PREFIX,
                    &table_markdown(columns, rows),
                    width,
                    i18n,
                );
            }
            ViewBlock::Log { stream, text, .. } => {
                let style = Style::default().fg(match stream {
                    CommandOutputStream::Stderr => agena_tui_components::theme::danger_color(),
                    CommandOutputStream::Stdout => agena_tui_components::theme::muted_color(),
                });
                push_label_value(
                    out,
                    BODY_PREFIX,
                    stream_label(stream),
                    Style::default().fg(agena_tui_components::theme::accent_color()),
                    width,
                );
                push_expanded_tool_text(out, DETAIL_PREFIX, text, style, width);
            }
            ViewBlock::Json { .. }
            | ViewBlock::ShellProcess { .. }
            | ViewBlock::MonitorSubscription { .. }
            | ViewBlock::AgentSession { .. }
            | ViewBlock::BrowserPage { .. }
            | ViewBlock::Custom { .. } => {
                let text = operation_block_copy_text(block.view, i18n);
                push_expanded_tool_text(out, BODY_PREFIX, &text, Style::default(), width);
            }
        }
    }
    if omitted_diff_rows > 0 {
        super::super::push_diff_preview_notice(out, BODY_PREFIX, omitted_diff_rows, width, i18n);
    }
}
