//! Semantic headlines shared by transcript rows and history previews. A
//! headline is a bounded preview; it never replaces or rewrites the body.

use agena_api::resource::{PartAttachment, PartAttachmentSource};
use agena_domain::{ActivityPayload, NoticeActivity};
use agena_runtime_contracts::part_content::{
    CompactionContent, HookContent, SystemNotificationContent,
};
use agena_tui::i18n::I18n;
use std::borrow::Cow;

use crate::{
    PartExecutionStatusResource, TranscriptActivityContent as Activity,
    TranscriptAssistantReplyLifecycle, TranscriptEntryPart, TranscriptPartContent,
    TranscriptPartHeadline, ui_text,
};

/// First meaningful source line for a compact part summary. The full source
/// remains authoritative for body rendering and copying.
pub fn first_content_line(text: &str) -> Option<String> {
    crate::sanitize_terminal_text(text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find_map(|line| {
            // Markdown headings are useful summaries, but their block marker
            // does not belong in a one-line headline.
            let heading = line.trim_start_matches('#');
            let line = if line.len() > heading.len()
                && line.len() - heading.len() <= 6
                && (heading.is_empty() || heading.starts_with(' '))
            {
                heading.trim()
            } else {
                line
            };
            // Fence and rule lines describe Markdown structure, not the
            // snippet's subject. Preview the first content line after them.
            let rule = line
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect::<String>();
            if line.is_empty()
                || line.starts_with("```")
                || line.starts_with("~~~")
                || (rule.len() >= 3
                    && ['-', '*', '_']
                        .iter()
                        .any(|marker| rule.chars().all(|character| character == *marker)))
            {
                None
            } else {
                Some(line.to_owned())
            }
        })
}

fn first_content(texts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    texts
        .into_iter()
        .find_map(|text| first_content_line(text.as_ref()))
        .unwrap_or_default()
}

fn first_literal(texts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    texts
        .into_iter()
        .map(|text| crate::sanitize_terminal_text(text.as_ref()))
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn status_summary(status: PartExecutionStatusResource, i18n: &I18n) -> String {
    ui_text::t(
        i18n,
        match status {
            PartExecutionStatusResource::Pending => "activity-summary-pending",
            PartExecutionStatusResource::InProgress => "activity-summary-streaming",
            PartExecutionStatusResource::Completed => "activity-summary-empty",
            PartExecutionStatusResource::Failed => "message-activity-response-failed",
            PartExecutionStatusResource::Cancelled => "message-activity-response-cancelled",
            PartExecutionStatusResource::PolicyDenied => "activity-summary-policy-denied",
            PartExecutionStatusResource::UserDeclined => "activity-summary-user-declined",
            PartExecutionStatusResource::CapabilityUnavailable
            | PartExecutionStatusResource::ToolUnavailable => "activity-summary-unavailable",
        },
    )
}

pub(crate) fn operation_outcome<'a>(
    part: &'a TranscriptEntryPart,
    tool: &'a crate::ToolCallView,
    i18n: &I18n,
) -> Option<Cow<'a, str>> {
    use PartExecutionStatusResource::{
        CapabilityUnavailable, Failed, PolicyDenied, ToolUnavailable, UserDeclined,
    };

    if !matches!(
        part.status,
        Failed | PolicyDenied | UserDeclined | CapabilityUnavailable | ToolUnavailable
    ) {
        return None;
    }
    let reply_reason = if part.status == UserDeclined {
        tool.operation
            .authorization
            .permissions
            .iter()
            .rev()
            .find_map(|record| {
                let reply = record.reply.as_ref()?;
                matches!(
                    reply.kind,
                    agena_domain::PermissionReplyKind::DenyOnce
                        | agena_domain::PermissionReplyKind::DenyAlways
                )
                .then_some(reply.reason.as_deref())
                .flatten()
                .filter(|reason| !reason.trim().is_empty())
            })
    } else {
        None
    };
    [
        tool.error_message().unwrap_or_default(),
        reply_reason.unwrap_or_default(),
        &part.headline.summary,
        tool.summary(),
    ]
    .into_iter()
    .map(str::trim)
    .find(|text| !text.is_empty())
    .map(Cow::Borrowed)
    .or_else(|| {
        Some(Cow::Owned(if part.status == Failed {
            ui_text::t(i18n, "tool-error-unavailable")
        } else {
            status_summary(part.status, i18n)
        }))
    })
}

pub(crate) fn attachment_label(item: &PartAttachment, i18n: &I18n) -> String {
    let source = match &item.source {
        PartAttachmentSource::Url { url } => url.as_str(),
        PartAttachmentSource::LocalPath { path } => path.as_str(),
        PartAttachmentSource::FileId { file_id } => file_id.as_str(),
        // Opaque/base64 data must never become a headline.
        _ => "",
    };
    let label = first_literal([
        item.title.as_deref().unwrap_or_default(),
        item.filename.as_deref().unwrap_or_default(),
        source,
        item.mime.as_str(),
    ]);
    if label.is_empty() {
        ui_text::t(i18n, "message-input-activity-attachment")
    } else {
        label
    }
}

pub(crate) fn attachment_fallback_label(item: &PartAttachment, i18n: &I18n) -> String {
    let label = attachment_label(item, i18n);
    if let PartAttachmentSource::Unavailable { reason } = &item.source {
        let reason = first_literal([reason]);
        let unavailable = ui_text::t(i18n, "activity-summary-unavailable");
        return if reason.is_empty() {
            format!("{label} · {unavailable}")
        } else {
            format!("{label} · {unavailable} · {reason}")
        };
    }
    label
}

pub(crate) fn hook_notice(hook: &HookContent) -> NoticeActivity {
    NoticeActivity {
        kind: "hook".into(),
        title: None,
        summary: if !hook.summary.trim().is_empty() {
            hook.summary.clone()
        } else {
            first_content([
                hook.summary.as_str(),
                hook.message.as_deref().unwrap_or_default(),
                hook.detail.as_deref().unwrap_or_default(),
                hook.hook.as_str(),
                hook.plugin_id.as_deref().unwrap_or_default(),
            ])
        },
        detail: hook
            .message
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .or(hook.detail.as_ref())
            .cloned(),
        occurred_at_ms: None,
    }
}

pub(crate) fn notification_notice(
    notification: &SystemNotificationContent,
    i18n: &I18n,
) -> NoticeActivity {
    let agent_message = notification.agent_message_body();
    let title = agent_message.map(|_| {
        let label = ui_text::t(i18n, "activity-title-agent-message");
        match notification
            .extra
            .get("sender_name")
            .and_then(serde_json::Value::as_str)
        {
            Some(name) if !name.is_empty() => format!("{label} · {name}"),
            _ if !notification.operation_id.is_empty() => {
                format!("{label} · #{}", notification.operation_id)
            }
            _ => label,
        }
    });
    let body = agent_message.unwrap_or(&notification.body);
    NoticeActivity {
        kind: "system_notification".into(),
        title,
        summary: notification.summary.clone(),
        detail: notification
            .detail
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .or_else(|| (!body.trim().is_empty()).then(|| body.to_owned())),
        occurred_at_ms: None,
    }
}

pub(crate) fn compaction_notice(compaction: &CompactionContent, i18n: &I18n) -> NoticeActivity {
    let summary = if let Some(label) = match compaction.outcome.as_deref() {
        Some("running") => Some("message-activity-compact-running"),
        Some("unchanged") => Some("message-compaction-unchanged"),
        Some("failed") => Some("message-activity-compact-failed"),
        Some("cancelled") => Some("message-activity-compact-cancelled"),
        _ => None,
    } {
        i18n.text(label)
    } else if let Some(text) = compaction
        .summary_text()
        .filter(|text| !text.trim().is_empty())
    {
        text.to_owned()
    } else if let Some((before, after)) = compaction.checkpoint.as_ref().and_then(|checkpoint| {
        Some((
            checkpoint.get("before_tokens")?.as_u64()?,
            checkpoint.get("after_tokens")?.as_u64()?,
        ))
    }) {
        let percent = before
            .saturating_sub(after)
            .saturating_mul(100)
            .checked_div(before)
            .unwrap_or_default();
        i18n.text_args(
            "message-compaction-token-summary",
            &agena_tui::fl_args!("before" => before, "after" => after, "percent" => percent),
        )
    } else {
        first_content([compaction.detail.as_deref().unwrap_or_default()])
    };
    NoticeActivity {
        kind: "compaction".into(),
        title: None,
        summary: if summary.is_empty() {
            i18n.text("message-compaction-title-manual")
        } else {
            summary
        },
        // Failure details and the completed summary remain inspectable even
        // when the outcome supplies the headline.
        detail: compaction
            .detail
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .or_else(|| {
                compaction
                    .problem
                    .as_ref()
                    .map(|problem| problem.user.fallback.clone())
            })
            .or_else(|| {
                matches!(
                    compaction.outcome.as_deref(),
                    Some("running" | "unchanged" | "failed" | "cancelled")
                )
                .then(|| compaction.summary_text().map(str::to_owned))
                .flatten()
            }),
        occurred_at_ms: None,
    }
}

fn canonical_headline(payload: &ActivityPayload, i18n: &I18n) -> TranscriptPartHeadline {
    let (_, title, summary, _) = crate::activity_presentation::activity_presentation(payload);
    let summary = if summary.trim().is_empty() {
        match payload {
            ActivityPayload::Notice(notice) => {
                first_content([notice.detail.as_deref().unwrap_or_default()])
            }
            _ => summary,
        }
    } else {
        summary
    };
    TranscriptPartHeadline {
        title: ui_text::localized_activity_title(i18n, &title),
        summary,
    }
}

pub(crate) fn operation_title(
    part: &TranscriptEntryPart,
    tool: &crate::ToolCallView,
    i18n: &I18n,
) -> String {
    let supplied = first_literal([&part.headline.title]);
    if !supplied.is_empty() && tool.operation.invocation.name != "image_generation" {
        return ui_text::localized_activity_title(i18n, &supplied);
    }
    let title = crate::renderer::tool_display_label_localized(tool, i18n);
    if title.trim().is_empty() {
        ui_text::t(i18n, "activity-title-tool-call")
    } else {
        title
    }
}

fn operation_headline(
    part: &TranscriptEntryPart,
    tool: &crate::ToolCallView,
    i18n: &I18n,
) -> TranscriptPartHeadline {
    let title = operation_title(part, tool, i18n);
    if let Some(reason) = operation_outcome(part, tool, i18n) {
        let summary = crate::sanitize_terminal_text(&reason)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned();
        return TranscriptPartHeadline { title, summary };
    }

    let records = &tool.operation.user_input.requests;
    let primary = crate::interaction_view::interaction_request_id_for_part(part)
        .and_then(|id| {
            records
                .iter()
                .find(|record| record.request.request_id == id)
        })
        .or_else(|| records.first());
    let question = primary
        .and_then(|record| {
            record
                .request
                .questions
                .iter()
                .find_map(|question| first_content_line(&question.question))
        })
        .unwrap_or_default();
    let request_title = primary.map_or("", |record| record.request.title.as_str());
    let image = tool.operation.invocation.name == "image_generation";
    let mut summary = first_content([
        if image { "" } else { &part.headline.summary },
        question.as_str(),
        request_title,
        tool.summary(),
    ]);
    if summary.is_empty() && !image {
        let invocation = &tool.operation.invocation;
        let subject = agena_tool::invocation_title_subject(
            invocation.name.as_str(),
            &serde_json::Value::from(invocation.input.clone()),
        );
        if !title.contains(subject.as_str()) {
            summary = subject;
        }
        if summary.is_empty() {
            summary = if part.status == PartExecutionStatusResource::Completed {
                ui_text::t(i18n, "activity-summary-completed")
            } else {
                status_summary(part.status, i18n)
            };
        }
    }
    TranscriptPartHeadline { title, summary }
}

pub(crate) fn part_headline(part: &TranscriptEntryPart, i18n: &I18n) -> TranscriptPartHeadline {
    let (title, summary) = match &part.content {
        TranscriptPartContent::UserDocument(document) => (String::new(), document.plain_text()),
        TranscriptPartContent::InlineUi(reply) => (String::new(), reply.copy_text()),
        TranscriptPartContent::Text(text) => (String::new(), text.text.clone()),
        TranscriptPartContent::Activity(activity) => match activity {
            Activity::Canonical(payload) => {
                let headline = canonical_headline(payload, i18n);
                (headline.title, headline.summary)
            }
            Activity::TextArtifact(artifact) => {
                let headline = canonical_headline(
                    &ActivityPayload::TextArtifact(artifact.as_ref().clone()),
                    i18n,
                );
                (headline.title, headline.summary)
            }
            Activity::TextSegment(segment) | Activity::Answer(segment) => (
                ui_text::localized_activity_title(
                    i18n,
                    if matches!(activity, Activity::Answer(_)) {
                        "Answer"
                    } else {
                        "Text"
                    },
                ),
                segment.text.clone(),
            ),
            Activity::Reasoning(reasoning) => (
                ui_text::localized_activity_title(i18n, "Thinking"),
                first_content_line(&reasoning.summary_text())
                    .or_else(|| first_content_line(&reasoning.raw_text()))
                    .unwrap_or_default(),
            ),
            Activity::AssistantDocument {
                document,
                reasoning,
                answer,
            } => (
                ui_text::localized_activity_title(
                    i18n,
                    if *reasoning {
                        "Thinking"
                    } else if *answer {
                        "Answer"
                    } else {
                        "Text"
                    },
                ),
                first_content_line(&document.plain_text()).unwrap_or_default(),
            ),
            Activity::Attachment(attachment) => (
                ui_text::t(i18n, "message-input-activity-attachment"),
                attachment
                    .attachments
                    .iter()
                    .map(|item| attachment_label(item, i18n))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Activity::SkillReference(reference) => (
                ui_text::t(i18n, "message-input-activity-skill"),
                reference
                    .skills
                    .iter()
                    .map(|skill| {
                        first_literal([
                            skill.name.as_str(),
                            skill.description.as_str(),
                            skill.source.as_str(),
                        ])
                    })
                    .filter(|label| !label.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Activity::Error(error) => (
                ui_text::localized_activity_title(i18n, "Error"),
                ui_text::localize_problem_message(&error.problem, i18n),
            ),
            Activity::Operation(tool) => return operation_headline(part, tool, i18n),
            Activity::Notice(notice) => {
                let headline = canonical_headline(
                    &ActivityPayload::Notice(NoticeActivity {
                        kind: notice.kind.clone(),
                        title: notice.title.clone(),
                        summary: notice.summary.clone(),
                        detail: notice.detail.clone(),
                        occurred_at_ms: None,
                    }),
                    i18n,
                );
                (headline.title, headline.summary)
            }
            Activity::Hook(hook) => {
                let headline =
                    canonical_headline(&ActivityPayload::Notice(hook_notice(hook)), i18n);
                (headline.title, headline.summary)
            }
            Activity::Compaction(compaction) => {
                let headline = canonical_headline(
                    &ActivityPayload::Notice(compaction_notice(compaction, i18n)),
                    i18n,
                );
                (headline.title, headline.summary)
            }
            Activity::SystemNotification(notification) => {
                let headline = canonical_headline(
                    &ActivityPayload::Notice(notification_notice(notification, i18n)),
                    i18n,
                );
                let summary = first_content([
                    headline.summary.as_str(),
                    notification.status.as_str(),
                    notification.operation_id.as_str(),
                ]);
                (headline.title, summary)
            }
            Activity::AssistantReplyLifecycle(status) => (
                ui_text::t(
                    i18n,
                    match status {
                        TranscriptAssistantReplyLifecycle::Running => {
                            "message-activity-response-running"
                        }
                        TranscriptAssistantReplyLifecycle::Completed => {
                            "message-activity-response-completed"
                        }
                        TranscriptAssistantReplyLifecycle::Cancelled => {
                            "message-activity-response-cancelled"
                        }
                    },
                ),
                String::new(),
            ),
            Activity::Fold { hidden_count } => (
                String::new(),
                crate::renderer::fold_marker_summary(i18n, *hidden_count),
            ),
        },
    };
    let supplied_title = crate::sanitize_terminal_text(&part.headline.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title = if supplied_title.is_empty() {
        title
    } else {
        ui_text::localized_activity_title(i18n, &supplied_title)
    };
    let literal_summary = matches!(
        part.content,
        TranscriptPartContent::Activity(Activity::Attachment(_) | Activity::SkillReference(_))
    );
    let summary = if literal_summary {
        [part.headline.summary.as_str(), summary.as_str()]
            .into_iter()
            .find(|text| !text.trim().is_empty())
            .unwrap_or_default()
            .to_owned()
    } else {
        first_content([part.headline.summary.as_str(), summary.as_str()])
    };
    let summary = if summary.is_empty()
        && !matches!(
            part.content,
            TranscriptPartContent::Activity(Activity::AssistantReplyLifecycle(_))
        ) {
        if matches!(&part.content, TranscriptPartContent::Activity(Activity::Reasoning(reasoning))
            if reasoning.encrypted_content.as_ref().is_some_and(|text| !text.is_empty()))
        {
            ui_text::t(i18n, "activity-summary-reasoning-private")
        } else if part.status == PartExecutionStatusResource::Completed
            && matches!(
                part.content,
                TranscriptPartContent::Activity(
                    Activity::Attachment(_) | Activity::SkillReference(_)
                )
            )
        {
            ui_text::t(i18n, "activity-summary-completed")
        } else {
            status_summary(part.status, i18n)
        }
    } else {
        summary
    };
    TranscriptPartHeadline { title, summary }
}

#[cfg(test)]
mod image_headline_tests {
    use super::*;
    use crate::{ToolCallView, TranscriptContentId};
    use agena_domain::{PartDocument, ToolResultState, ViewBlock};
    use agena_runtime_contracts::part_content::{ToolCallContent, operation_from_tool_call};
    use serde_json::json;

    fn image_part(summary: &str) -> TranscriptEntryPart<'static> {
        let content = ToolCallContent {
            name: "image_generation".into(),
            input: json!({"description": "A stale copy of the image prompt"}),
            state: ToolResultState::Completed,
            ..Default::default()
        };
        let tool = ToolCallView::from_operation(
            operation_from_tool_call(&content),
            Some(PartDocument {
                title: "Generate image · 1 image".into(),
                summary: summary.into(),
                blocks: vec![ViewBlock::Markdown {
                    id: Some("text".into()),
                    text: "A rose in a vase, lit from the left".into(),
                }],
            }),
        );
        TranscriptEntryPart {
            id: TranscriptContentId::StoredPart(557),
            status: PartExecutionStatusResource::Completed,
            headline: TranscriptPartHeadline {
                title: "Image generation · an older prompt".into(),
                summary: "A stale copy of the image prompt".into(),
            },
            content: TranscriptPartContent::Activity(Activity::Operation(Box::new(tool))),
        }
    }

    #[test]
    fn image_headline_keeps_the_projected_summary_including_intentional_empty() {
        for summary in ["", "The provider adjusted the requested dimensions"] {
            let part = image_part(summary);
            let headline = part_headline(&part, &I18n::english());
            assert_eq!(headline.title, "Generate image · 1 image");
            assert_eq!(headline.summary, summary);
        }
    }

    #[test]
    fn image_headline_still_exposes_a_real_failure() {
        use agena_failure::*;
        let mut part = image_part("");
        part.status = PartExecutionStatusResource::Failed;
        let TranscriptPartContent::Activity(Activity::Operation(tool)) = &mut part.content else {
            panic!("expected an image operation");
        };
        tool.operation.state = ToolResultState::Failed;
        tool.operation.error = Some(agena_domain::OperationError {
            failure: Failure::new(
                FailureCode::new("test.image_connection"),
                FailureCategory::DependencyUnavailable,
                FailureResponsibility::Dependency,
                RetryDirective::Backoff,
                RecoveryDirective::Retry,
                FailureImpact::OperationFailed,
                UserPresentation::new("test-image-error", "The image provider connection closed"),
            ),
        });
        tool.presentation.title = "Generate image · 1 image · failed".into();
        let headline = part_headline(&part, &I18n::english());
        assert_eq!(headline.title, "Generate image · 1 image · failed");
        assert_eq!(headline.summary, "The image provider connection closed");
    }
}
