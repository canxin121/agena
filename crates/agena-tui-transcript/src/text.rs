//! Transcript text measurement and wrapping helpers.

use std::path::Path;

use agena_api::resource::{
    PendingInteractiveRequest, RunRole, RunStatus, SessionExecutionResource, SessionState,
    SessionStateKind,
};
use agena_domain::PermissionReplyKind;
use agena_plugin_sdk::AttachmentKind;
use agena_tui_components::text::clip_grapheme_chars;
use chrono::{DateTime, Local, Utc};

use agena_tui::{
    fl_args,
    i18n::{FluentArgs, FluentValue, I18n},
};

/// Looks up a localized message string by `key`.
pub fn t(i18n: &I18n, key: &str) -> String {
    i18n.text(key)
}

/// Fluent arguments carrying one NUMBER, not a coerced string.
///
/// [`fl_args`] stringifies every value, which turns off Fluent's plural
/// category matching. Catalog entries that select on a plural (`{ $count ->
/// [one] … *[other] … }`) need a real number, so counts that feed such an
/// entry go through this helper instead.
pub fn count_args(key: &'static str, count: usize) -> FluentArgs {
    let mut args = FluentArgs::new();
    args.insert(
        std::borrow::Cow::Borrowed(key),
        FluentValue::from(count as i64),
    );
    args
}

/// Catalog key for one chrome-only activity headline.
///
/// These are the fixed English headlines the canonical activity presenter
/// composes for rows that carry no stored title of their own. Content-bearing
/// titles (a resource name, a skill name, a notice's own title) have no key
/// and keep their own text.
pub fn activity_title_key(canonical: &str) -> Option<&'static str> {
    match canonical {
        "Answer" => Some("activity-title-answer"),
        "Thinking" => Some("activity-title-thinking"),
        "Text" => Some("activity-title-text"),
        "Error" => Some("activity-title-error"),
        "Notice" => Some("activity-title-notice"),
        "Hook" => Some("activity-title-hook"),
        "Compaction" => Some("activity-title-compaction"),
        "Provider retry" => Some("activity-title-provider-retry"),
        "Turn limit" => Some("activity-title-turn-limit"),
        "User input requested" => Some("activity-title-user-input"),
        "Pasted text" => Some("activity-title-pasted-text"),
        "Attachment" => Some("message-input-activity-attachment"),
        "Skill" => Some("message-input-activity-skill"),
        "System notification" => Some("activity-title-system-notification"),
        _ => None,
    }
}

/// Localize one chrome-only activity headline. A catalog without the key keeps
/// the canonical English text, so a partially translated locale degrades to the
/// stored wording instead of a placeholder.
pub fn localized_activity_title(i18n: &I18n, canonical: &str) -> String {
    activity_title_key(canonical)
        .and_then(|key| i18n.try_text(key))
        .unwrap_or_else(|| canonical.to_owned())
}

/// Returns the trimmed display label for a thinking mode value.
pub fn thinking_mode_display_value(value: &str) -> String {
    value.trim().to_owned()
}

/// Formats a speed mode identifier for display.
pub fn speed_mode_display_value(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("no-speed") {
        return "off".to_owned();
    }
    prefixed_mode_display_value(trimmed, &["speed-"])
}

/// Formats a speed mode using its optional display name or raw value.
pub fn speed_mode_display_value_with_name(value: &str, display_name: Option<&str>) -> String {
    if let Some(display_name) = display_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return display_name.to_owned();
    }
    speed_mode_display_value(value)
}

fn prefixed_mode_display_value(value: &str, prefixes: &[&str]) -> String {
    prefixes
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
        .unwrap_or(value)
        .to_owned()
}

/// Formats the transcript pane header title.
pub fn transcript_header_title(
    i18n: &I18n,
    session_id: Option<i64>,
    session_title: &str,
) -> String {
    match session_id {
        Some(id) => format!(" #{}  {} ", id, session_title),
        None => format!(" {} ", t(i18n, "pane-transcript")),
    }
}

/// Formats the session metadata summary line (ID, message count, and relative update time).
pub fn session_meta(i18n: &I18n, id: i64, message_count: u64, updated_at: DateTime<Utc>) -> String {
    i18n.text_args(
        "session-meta",
        &fl_args!(
            "id" => id,
            "message_count" => message_count,
            "updated" => format_relative_time(i18n, updated_at),
        ),
    )
}

/// Localized label for the server-derived processing state shown in session
/// pickers. This is deliberately based on the shared API value rather than a
/// TUI-local request flag, so reconnecting clients describe the server's
/// current durable truth. Ready means idle (no active run or pending input),
/// not that a task was recently completed or completed successfully.
/// Returns the localized label for a `SessionState`.
pub fn session_state_label(i18n: &I18n, state: &SessionState) -> String {
    let key = match state.kind() {
        SessionStateKind::Creating => "session-state-creating",
        SessionStateKind::Ready => "session-state-ready",
        SessionStateKind::Running => "session-state-running",
        SessionStateKind::AwaitingInteraction => "session-state-awaiting-interaction",
        SessionStateKind::Failed => "session-state-failed",
    };
    t(i18n, key)
}

/// Formats the transcript search match counter summary.
pub fn transcript_search_summary(i18n: &I18n, query: &str, current: usize, total: usize) -> String {
    i18n.text_args(
        "transcript-header-find",
        &fl_args!(
            "query" => query,
            "current" => current as i64,
            "total" => total as i64,
        ),
    )
}

/// Joins a prefix and trimmed query string, returning just `prefix` when empty.
pub fn prefixed_query(prefix: &str, query: &str) -> String {
    let query = query.trim();
    if query.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}{query}")
    }
}

/// Formats `timestamp` as a localized relative time string from now.
pub fn format_relative_time(i18n: &I18n, timestamp: DateTime<Utc>) -> String {
    let now = Utc::now();
    let delta = now.signed_duration_since(timestamp);
    if delta.num_seconds() < 60 {
        t(i18n, "time-just-now")
    } else if delta.num_minutes() < 60 {
        i18n.text_args(
            "time-minutes-ago",
            &fl_args!("count" => delta.num_minutes()),
        )
    } else if delta.num_hours() < 24 {
        i18n.text_args("time-hours-ago", &fl_args!("count" => delta.num_hours()))
    } else {
        i18n.text_args("time-days-ago", &fl_args!("count" => delta.num_days()))
    }
}

/// Returns the localized display label for a `RunRole`.
pub fn role_label(i18n: &I18n, role: RunRole) -> String {
    match role {
        RunRole::User => t(i18n, "message-role-user"),
        RunRole::Assistant => t(i18n, "message-role-assistant"),
        RunRole::System => t(i18n, "message-role-system"),
        RunRole::Tool => t(i18n, "message-role-tool"),
    }
}

/// Returns the localized display label for a `RunStatus`.
pub fn message_state_label(i18n: &I18n, state: RunStatus) -> String {
    match state {
        RunStatus::Pending => t(i18n, "message-state-pending"),
        RunStatus::InProgress => t(i18n, "message-state-in-progress"),
        RunStatus::Completed => t(i18n, "message-state-completed"),
        RunStatus::PolicyDenied => t(i18n, "message-state-policy-denied"),
        RunStatus::UserDeclined => t(i18n, "message-state-user-declined"),
        RunStatus::CapabilityUnavailable => t(i18n, "message-state-capability-unavailable"),
        RunStatus::ToolUnavailable => t(i18n, "message-state-tool-unavailable"),
        RunStatus::Failed => t(i18n, "message-state-failed"),
        RunStatus::Cancelled => t(i18n, "todo-status-cancelled"),
    }
}

/// Returns the localized display label for a `PermissionReplyKind`.
pub fn permission_reply_label(i18n: &I18n, kind: PermissionReplyKind) -> String {
    match kind {
        PermissionReplyKind::AllowOnce => t(i18n, "permission-label-allow-once"),
        PermissionReplyKind::AllowAlways => t(i18n, "permission-label-allow-always"),
        PermissionReplyKind::DenyOnce => t(i18n, "permission-label-deny-once"),
        PermissionReplyKind::DenyAlways => t(i18n, "permission-label-deny-always"),
        PermissionReplyKind::AutoApprove => t(i18n, "permission-label-auto-approve"),
    }
}

/// Generates a localized default session title stamped with the current local time.
pub fn default_session_title(i18n: &I18n) -> String {
    i18n.text_args(
        "session-default-title",
        &fl_args!("time" => Local::now().format("%H:%M").to_string()),
    )
}

/// Formats a fallback session title using its numeric `session_id`.
pub fn session_fallback_title(i18n: &I18n, session_id: i64) -> String {
    i18n.text_args("session-fallback-title", &fl_args!("id" => session_id))
}

/// Returns the default localized title for exported transcripts.
pub fn transcript_export_default_title(i18n: &I18n) -> String {
    t(i18n, "transcript-export-title")
}

/// Formats the session ID metadata line for a transcript export.
pub fn transcript_export_session_id_line(i18n: &I18n, session_id: i64) -> String {
    i18n.text_args(
        "transcript-export-session-id",
        &fl_args!("id" => session_id),
    )
}

/// Formats the export timestamp metadata line for a transcript export.
pub fn transcript_export_exported_at_line(i18n: &I18n, exported_at: DateTime<Local>) -> String {
    i18n.text_args(
        "transcript-export-exported-at",
        &fl_args!("time" => exported_at.format("%Y-%m-%d %H:%M:%S %z").to_string()),
    )
}

/// Formats the loaded message count line for a transcript export.
pub fn transcript_export_messages_loaded_line(i18n: &I18n, count: usize) -> String {
    i18n.text_args(
        "transcript-export-messages-loaded",
        &fl_args!("count" => count as i64),
    )
}

/// Formats the parent session ID line for a transcript export.
pub fn transcript_export_parent_session_line(i18n: &I18n, parent_id: i64) -> String {
    i18n.text_args(
        "transcript-export-parent-session",
        &fl_args!("id" => parent_id),
    )
}

/// Formats the child session count line for a transcript export.
pub fn transcript_export_child_sessions_line(i18n: &I18n, count: u64) -> String {
    i18n.text_args(
        "transcript-export-child-sessions",
        &fl_args!("count" => count as i64),
    )
}

/// Returns the localized placeholder line for an empty transcript export.
pub fn transcript_export_empty_line(i18n: &I18n) -> String {
    t(i18n, "transcript-export-empty")
}

/// Formats an error message when the export target path is a directory.
pub fn transcript_export_path_is_directory_error(i18n: &I18n, path: &Path) -> String {
    i18n.text_args(
        "transcript-export-path-is-directory",
        &fl_args!("path" => path.display()),
    )
}

/// Returns the localized empty-state message shown when no session is selected.
pub fn no_session_selected_text(i18n: &I18n) -> String {
    [
        t(i18n, "no-session-selected"),
        t(i18n, "no-session-selected-hint"),
    ]
    .join("\n")
}

/// Formats a plugin-contributed footer block for transcript display.
pub fn transcript_footer_plugin_block(i18n: &I18n, label: &str, body: &str) -> String {
    let label = label.trim();
    let body = body.trim();
    if label.is_empty() {
        body.to_string()
    } else {
        i18n.text_args(
            "transcript-footer-plugin-block",
            &fl_args!("label" => label, "body" => body),
        )
    }
}

/// Returns the localized workflow state label for a session execution resource.
pub fn session_workflow_state_label(i18n: &I18n, execution: &SessionExecutionResource) -> String {
    match execution
        .session
        .state
        .pending_interactive_requests()
        .first()
        .map(|resource| &resource.request)
    {
        Some(PendingInteractiveRequest::Permission { .. }) => t(i18n, "session-awaiting-approval"),
        Some(PendingInteractiveRequest::UserInput { .. }) => t(i18n, "session-awaiting-user-input"),
        None if execution.session.state.is_awaiting_interaction() => {
            t(i18n, "session-awaiting-user-input")
        }
        None if execution.session.state.active_execution().is_some() => t(i18n, "session-running"),
        None if matches!(execution.session.state, SessionState::Failed { .. }) => {
            t(i18n, "session-state-interrupted")
        }
        None => t(i18n, "session-idle"),
    }
}

fn strip_request_id_tags(message: &str) -> &str {
    let mut current = message.trim();
    while let Some(without_bracket) = current.strip_suffix(']') {
        let Some(open) = without_bracket.rfind(" [") else {
            break;
        };
        let tag = &without_bracket[open + 2..];
        let Some((name, _)) = tag.split_once('=') else {
            break;
        };
        if matches!(
            name,
            "x-request-id"
                | "request-id"
                | "openai-request-id"
                | "x-goog-request-id"
                | "x-amzn-requestid"
                | "x-amz-request-id"
                | "cf-ray"
        ) {
            current = without_bracket[..open].trim_end();
        } else {
            break;
        }
    }
    current
}

fn fluent_key_for_static_problem_key(key: &str) -> Option<&'static str> {
    match key {
        "provider.model_not_available" => Some("failure-msg-provider-model-not-available"),
        "provider.media_rejected" => Some("failure-msg-provider-media-rejected"),
        "provider.content_filtered" => Some("failure-msg-provider-content-filtered"),
        "provider.tools_unsupported" => Some("failure-msg-provider-tools-unsupported"),
        "provider.unsupported_operation" => Some("failure-msg-provider-unsupported-operation"),
        "provider.billing_required" => Some("failure-msg-provider-billing-required"),
        "provider.quota_exceeded" => Some("failure-msg-provider-quota-exceeded"),
        "provider.rate_limited" => Some("failure-msg-provider-rate-limited"),
        "provider.authentication_required" => Some("failure-msg-provider-authentication-required"),
        "provider.context_overflow" => Some("failure-msg-provider-context-overflow"),
        "provider.request_too_large" => Some("failure-msg-provider-request-too-large"),
        "provider.timeout" => Some("failure-msg-provider-timeout"),
        "provider.stream_interrupted" => Some("failure-msg-provider-stream-interrupted"),
        "provider.tls_error" => Some("failure-msg-provider-tls-error"),
        "provider.service_unavailable" => Some("failure-msg-provider-service-unavailable"),
        "provider.refused" => Some("failure-msg-provider-refused"),
        "provider.misconfigured" => Some("failure-msg-provider-misconfigured"),
        "provider.empty_response" => Some("failure-msg-provider-empty-response"),
        "database.busy" => Some("failure-msg-database-busy"),
        "session.busy" => Some("failure-msg-session-busy"),
        "session.conflict" => Some("failure-msg-session-conflict"),
        _ => None,
    }
}

fn fluent_key_for_stock_fallback(cleaned_lower: &str) -> Option<&'static str> {
    match cleaned_lower {
        "the selected model is not available on this provider. refresh models or choose another model." => {
            Some("failure-msg-provider-model-not-available")
        }
        "the provider rejected an unsupported or invalid media attachment." => {
            Some("failure-msg-provider-media-rejected")
        }
        "the provider blocked this request under its content or safety policy." => {
            Some("failure-msg-provider-content-filtered")
        }
        "the selected model or provider does not support tool calling." => {
            Some("failure-msg-provider-tools-unsupported")
        }
        "this provider endpoint does not support the requested operation." => {
            Some("failure-msg-provider-unsupported-operation")
        }
        "provider account balance or billing is insufficient. check your billing settings or choose another provider." => {
            Some("failure-msg-provider-billing-required")
        }
        "provider quota exceeded. check the plan and billing settings."
        | "provider quota exceeded. check the quota settings."
        | "the provider quota has been reached. review the provider plan or choose another provider." => {
            Some("failure-msg-provider-quota-exceeded")
        }
        "provider rate limit exceeded."
        | "provider is temporarily enforcing a quota."
        | "the provider is rate-limiting requests. try again shortly." => {
            Some("failure-msg-provider-rate-limited")
        }
        "provider rejected authentication."
        | "provider authentication failed. sign in again or review the provider settings."
        | "provider authentication failed. review the provider settings." => {
            Some("failure-msg-provider-authentication-required")
        }
        "input exceeds the model context window."
        | "the conversation is too large for the selected model. compact the conversation or choose a model with a larger context window." => {
            Some("failure-msg-provider-context-overflow")
        }
        "the request exceeds the provider's payload size limit. remove or reduce large attachments, or shorten the request."
        | "http request payload exceeds the provider's size limit." => {
            Some("failure-msg-provider-request-too-large")
        }
        "provider request timed out."
        | "the provider timed out before completing the response. check the connection and try again."
        | "the provider could not be reached in time. check the connection and try again."
        | "error decoding response body: operation timed out" => {
            Some("failure-msg-provider-timeout")
        }
        "provider connection failed."
        | "could not connect to the provider. check the endpoint url and network connection." => {
            Some("failure-msg-provider-connection-failed")
        }
        "the connection to the provider was interrupted before the response completed. try again."
        | "provider reported a stream error." => Some("failure-msg-provider-stream-interrupted"),
        "could not verify the provider's tls certificate. check the endpoint url and certificate settings." => {
            Some("failure-msg-provider-tls-error")
        }
        "provider service is unavailable." => Some("failure-msg-provider-service-unavailable"),
        "provider rejected the request."
        | "the provider rejected the request."
        | "the provider rejected the request. review the model settings or choose another model." => {
            Some("failure-msg-provider-invalid-request")
        }
        "the provider returned an invalid or unexpected response. try again or choose another model."
        | "the provider returned an incomplete or unreadable response. try again." => {
            Some("failure-msg-provider-invalid-response")
        }
        "the provider could not complete the response. try again or choose another model." => {
            Some("failure-msg-provider-request-failed")
        }
        "the provider refused or filtered the response." => Some("failure-msg-provider-refused"),
        "the provider is not configured correctly. review the provider settings." => {
            Some("failure-msg-provider-misconfigured")
        }
        "the model returned an empty response. it may be temporarily unavailable or misconfigured; try again or choose another model." => {
            Some("failure-msg-provider-empty-response")
        }
        "the database is busy. try again in a moment." => Some("failure-msg-database-busy"),
        "this session is busy applying another change. try again shortly." => {
            Some("failure-msg-session-busy")
        }
        "the session changed while the request was running. refresh and try again." => {
            Some("failure-msg-session-conflict")
        }
        "an internal error occurred. review the logs for details."
        | "the operation failed. review the logs for details." => {
            Some("failure-msg-internal-unexpected")
        }
        _ => None,
    }
}

/// Resolves a localized message for a public [`agena_failure::UserProblem`].
///
/// Known self-contained semantic keys and legacy stock English fallbacks are
/// translated into the active locale while specific per-instance messages
/// (tool parameter errors, permission reasons, model-specific quotas, etc.)
/// remain intact.
pub fn localize_problem_message(problem: &agena_failure::UserProblem, i18n: &I18n) -> String {
    let cleaned = strip_request_id_tags(&problem.user.fallback);
    let lowered = cleaned.to_ascii_lowercase();
    if let Some(fluent_key) = fluent_key_for_stock_fallback(&lowered)
        && let Some(localized) = i18n.try_text(fluent_key)
    {
        return localized;
    }
    if (lowered.contains("operation timed out") || lowered.contains("timed out"))
        && (lowered.starts_with("error decoding response body")
            || lowered.starts_with("error sending request"))
        && let Some(localized) = i18n.try_text("failure-msg-provider-timeout")
    {
        return localized;
    }
    if let Some(fluent_key) = fluent_key_for_static_problem_key(problem.user.key.as_str())
        && let Some(localized) = i18n.try_text(fluent_key)
    {
        return localized;
    }
    if !cleaned.is_empty() {
        return cleaned.to_owned();
    }
    if let Some(fluent_key) = fluent_key_for_static_problem_key(problem.code.as_str())
        && let Some(localized) = i18n.try_text(fluent_key)
    {
        return localized;
    }
    t(i18n, "activity-title-error")
}

/// Formats the heading for a search tool operation.
pub fn operation_search_heading(i18n: &I18n, query: Option<&str>) -> String {
    match query {
        Some(query) => i18n.text_args("operation-search-heading", &fl_args!("query" => query)),
        None => t(i18n, "operation-search-results-heading"),
    }
}

/// Formats the command exit-code line for a shell operation.
pub fn operation_command_exit_line(i18n: &I18n, exit_code: i32) -> String {
    i18n.text_args(
        "operation-command-exit-code",
        &fl_args!("code" => exit_code),
    )
}

/// Formats a summary of file count, additions, and deletions for a diff operation.
pub fn operation_diff_summary(
    i18n: &I18n,
    file_count: usize,
    additions: usize,
    deletions: usize,
    renames: usize,
    line_count: usize,
) -> String {
    if file_count == 0 {
        return i18n.text_args(
            "operation-diff-summary",
            &fl_args!("count" => line_count as i64),
        );
    }

    let key = if file_count == 1 && renames > 0 {
        "operation-diff-summary-detailed-one-rename"
    } else if file_count == 1 {
        "operation-diff-summary-detailed-one"
    } else if renames > 0 {
        "operation-diff-summary-detailed-renames"
    } else {
        "operation-diff-summary-detailed"
    };

    i18n.text_args(
        key,
        &fl_args!(
            "files" => file_count as i64,
            "added" => additions as i64,
            "deleted" => deletions as i64,
            "renamed" => renames as i64,
        ),
    )
}

/// Formats a localized error line containing an error `code` and `message`.
pub fn message_error_text(i18n: &I18n, code: &str, message: &str) -> String {
    i18n.text_args(
        "message-error",
        &fl_args!("code" => code, "message" => message),
    )
}

/// Returns the localized heading for a permission prompt block in the transcript.
pub fn message_permission_heading(i18n: &I18n) -> String {
    t(i18n, "message-permission")
}

/// Returns the localized title for the snapshot picker overlay.
pub fn snapshot_picker_title(i18n: &I18n) -> String {
    t(i18n, "overlay-snapshot-title")
}

/// Returns the localized prompt text for the snapshot picker overlay.
pub fn snapshot_picker_prompt(i18n: &I18n) -> String {
    t(i18n, "command-snapshot-summary")
}

/// Formats a flash message announcing that a workspace snapshot is ready.
pub fn snapshot_ready_message(i18n: &I18n, path: &str, branch: Option<&str>) -> String {
    let branch = branch
        .map(str::to_owned)
        .unwrap_or_else(|| t(i18n, "value-unknown"));
    i18n.text_args(
        "flash-snapshot-ready",
        &fl_args!("path" => path, "branch" => branch),
    )
}

/// Formats a flash message announcing that a workspace snapshot was attached.
pub fn snapshot_attached_message(i18n: &I18n, path: &str, branch: Option<&str>) -> String {
    let branch = branch
        .map(str::to_owned)
        .unwrap_or_else(|| t(i18n, "value-unknown"));
    i18n.text_args(
        "flash-snapshot-attached",
        &fl_args!("path" => path, "branch" => branch),
    )
}

/// Formats a flash message announcing exit from a workspace snapshot.
pub fn snapshot_exit_message(i18n: &I18n, action: Option<&str>, path: &str) -> String {
    i18n.text_args(
        "flash-snapshot-exited",
        &fl_args!(
            "action" => snapshot_action_label(i18n, action),
            "path" => path,
        ),
    )
}

/// Formats a flash message announcing a newly created Git commit.
pub fn commit_created_message(i18n: &I18n, sha: &str, summary: &str) -> String {
    i18n.text_args(
        "flash-commit-created",
        &fl_args!("sha" => sha, "summary" => summary),
    )
}

/// Formats a flash message announcing a newly created pull request URL.
pub fn pull_request_created_message(i18n: &I18n, url: &str) -> String {
    i18n.text_args("flash-pr-created", &fl_args!("url" => url))
}

/// Formats a flash message reporting a failure while inspecting an attachment.
pub fn attachment_inspect_failed_message(i18n: &I18n, path: &Path, error: &str) -> String {
    i18n.text_args(
        "flash-attachment-inspect-failed",
        &fl_args!("path" => path.display(), "error" => error),
    )
}

/// Formats a flash message reporting a failure while saving composer drafts.
pub fn composer_drafts_save_failed_message(i18n: &I18n, error: &str) -> String {
    i18n.text_args(
        "flash-composer-drafts-save-failed",
        &fl_args!("error" => error),
    )
}

/// Formats a flash message reporting a failure while saving prompt history.
pub fn prompt_history_save_failed_message(i18n: &I18n, error: &str) -> String {
    i18n.text_args(
        "flash-prompt-history-save-failed",
        &fl_args!("error" => error),
    )
}

/// Returns the localized error for an invalid composer attachment placeholder range.
pub fn composer_placeholder_range_invalid_error(i18n: &I18n) -> String {
    t(i18n, "composer-placeholder-range-invalid")
}

/// Returns the localized error when composer attachment placeholders are out of sync.
pub fn composer_placeholder_out_of_sync_error(i18n: &I18n) -> String {
    t(i18n, "composer-placeholder-out-of-sync")
}

/// Formats an error when a composer placeholder references a missing staged item.
pub fn composer_missing_staged_item_error(i18n: &I18n, placeholder: &str) -> String {
    i18n.text_args(
        "composer-missing-staged-item",
        &fl_args!("placeholder" => placeholder),
    )
}

/// Formats an indented localized question line for a user-input transcript block.
pub fn message_question_line(i18n: &I18n, question: &str) -> String {
    format!(
        "    {}",
        i18n.text_args("message-question-line", &fl_args!("question" => question),)
    )
}

/// Returns the localized label for an `AttachmentKind`.
pub fn attachment_kind_label(i18n: &I18n, kind: AttachmentKind) -> String {
    match kind {
        AttachmentKind::Image => t(i18n, "attachment-kind-image"),
        AttachmentKind::Audio => t(i18n, "attachment-kind-audio"),
        AttachmentKind::Video => t(i18n, "attachment-kind-video"),
        AttachmentKind::Pdf => t(i18n, "attachment-kind-pdf"),
        AttachmentKind::File => t(i18n, "attachment-kind-file"),
    }
}

/// Returns the localized display label for an attachment, distinguishing directories.
pub fn attachment_display_kind_label(
    i18n: &I18n,
    kind: AttachmentKind,
    is_directory: bool,
) -> String {
    if is_directory {
        t(i18n, "attachment-kind-directory")
    } else {
        attachment_kind_label(i18n, kind)
    }
}

/// Formats the inline chip label representing an attached file or directory.
pub fn attachment_chip_label(
    i18n: &I18n,
    path: &Path,
    kind: AttachmentKind,
    is_directory: bool,
    width: Option<u32>,
    height: Option<u32>,
    size_bytes: u64,
) -> String {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let kind_label = attachment_display_kind_label(i18n, kind, is_directory);
    let size = format_bytes(i18n, size_bytes);

    match (kind, width, height) {
        (AttachmentKind::Image, Some(width), Some(height)) => i18n.text_args(
            "attachment-chip-image",
            &fl_args!(
                "kind" => kind_label,
                "filename" => filename,
                "width" => width as i64,
                "height" => height as i64,
                "size" => size,
            ),
        ),
        _ => i18n.text_args(
            "attachment-chip-other",
            &fl_args!(
                "kind" => kind_label,
                "filename" => filename,
                "size" => size,
            ),
        ),
    }
}

/// Maximum length of a pasted-text artifact's inline placeholder. Large
/// pastes can carry a long persisted summary (the message-part summary is
/// truncated to 240 chars); showing that whole string as the inline
/// `[placeholder]` overflows the composer and transcript rows. Display a
/// compact prefix of the actual pasted text plus the remaining character
/// count (e.g. `abc… +997 chars`) so the placeholder identifies the content
/// instead of a generic `paste N chars` label.
pub fn text_artifact_display_label(text: &str, label: Option<&str>) -> String {
    const MAX_PLACEHOLDER_CHARS: usize = 24;
    const TEXT_PREFIX_CHARS: usize = 12;
    let count = text.chars().count();
    if count > TEXT_PREFIX_CHARS {
        let prefix = clip_grapheme_chars(text, TEXT_PREFIX_CHARS);
        return format!("{prefix}… +{} chars", count - prefix.chars().count());
    }
    if count > 0 {
        return text.to_owned();
    }
    let base = label
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| t(&I18n::english(), "activity-title-pasted-text"));
    let prefix = clip_grapheme_chars(&base, MAX_PLACEHOLDER_CHARS);
    if prefix.len() < base.len() {
        return format!("{prefix}…");
    }
    base
}

/// Formats the base placeholder token inserted into the composer for an attachment.
pub fn attachment_placeholder_base(
    i18n: &I18n,
    path: &Path,
    kind: AttachmentKind,
    is_directory: bool,
) -> String {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| t(i18n, "attachment-generic"));
    let kind_label = attachment_display_kind_label(i18n, kind, is_directory);
    i18n.text_args(
        "attachment-placeholder",
        &fl_args!("kind" => kind_label, "filename" => filename),
    )
}

/// Formats a byte count into a localized human-readable size string (B, KB, MB, GB).
pub fn format_bytes(i18n: &I18n, bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let bytes_f = bytes as f64;
    if bytes_f >= GB {
        i18n.text_args(
            "bytes-gb",
            &fl_args!("value" => format!("{:.1}", bytes_f / GB)),
        )
    } else if bytes_f >= MB {
        i18n.text_args(
            "bytes-mb",
            &fl_args!("value" => format!("{:.1}", bytes_f / MB)),
        )
    } else if bytes_f >= KB {
        i18n.text_args(
            "bytes-kb",
            &fl_args!("value" => format!("{:.1}", bytes_f / KB)),
        )
    } else {
        i18n.text_args("bytes-b", &fl_args!("value" => bytes as i64))
    }
}

fn snapshot_action_label(i18n: &I18n, action: Option<&str>) -> String {
    match action.unwrap_or_default().to_ascii_lowercase().as_str() {
        "" => t(i18n, "snapshot-action-exit"),
        "keep" => t(i18n, "snapshot-action-keep"),
        "remove" => t(i18n, "snapshot-action-remove"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod problem_localization_tests {
    use super::*;
    use agena_failure::{
        Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
        RecoveryDirective, RetryDirective, UserPresentation, UserProblem,
    };

    fn make_problem(code: &str, key: &str, fallback: &str) -> UserProblem {
        Failure::new(
            FailureCode::new(code),
            FailureCategory::InvalidInput,
            FailureResponsibility::Caller,
            RetryDirective::AfterUserAction,
            RecoveryDirective::ChooseAlternative,
            FailureImpact::RequestRejected,
            UserPresentation {
                key: key.to_owned(),
                fallback: fallback.to_owned(),
                detail_key: None,
            },
        )
        .into()
    }

    #[test]
    fn localizes_semantic_and_legacy_provider_errors_in_zh_cn_and_preserves_custom_text() {
        let zh = I18n::resolve(Some("zh-CN"), None);
        let en = I18n::english();

        let missing_model = make_problem(
            "provider.invalid_request",
            "provider.model_not_available",
            "The selected model is not available on this provider. Refresh models or choose another model.",
        );
        assert_eq!(
            localize_problem_message(&missing_model, &zh),
            "当前服务商不支持所选模型，请刷新模型列表或切换其他模型。"
        );
        assert_eq!(
            localize_problem_message(&missing_model, &en),
            "The selected model is not available on this provider. Refresh models or choose another model."
        );

        let legacy_timeout = make_problem(
            "provider.connection_failed",
            "provider.connection_failed",
            "error decoding response body: operation timed out",
        );
        assert_eq!(
            localize_problem_message(&legacy_timeout, &zh),
            "服务商响应超时，请检查网络连接后重试。"
        );

        let custom = make_problem(
            "tool.invalid_input",
            "tool.invalid_input",
            "The required file_path argument is missing.",
        );
        assert_eq!(
            localize_problem_message(&custom, &zh),
            "The required file_path argument is missing."
        );
    }
}
