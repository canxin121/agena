//! Membership-scoped, bounded transcript projections shared by every transport.
use crate::{
    Application, ApplicationError,
    pagination::{decode_cursor, encode_cursor},
};
use agena_api::{
    live::{
        MessageIndexEntryResource, RunSummaryResource, SessionMessageIndexResource,
        SessionPartsResource, ToolDetailSection,
    },
    part::PartResource,
    queries::{ReadPartsParams, ReadRunsParams},
};
use agena_storage::kernel::{
    CaptureState, EntryPayload, EntryView, HistoryCursor, KernelReader, OwnedToolCursor, SessionId,
    ToolPhase,
};
use std::collections::HashSet;

/// One bounded, ascending page of owned tool facts. Its opaque continuation
/// binds the session, live membership, and control version for the whole read.
#[derive(Debug)]
pub struct OwnedToolPartsPage {
    pub parts: Vec<PartResource>,
    pub control_version: i64,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

pub(crate) fn decode_part_cursor(
    session_id: i64,
    cursor: Option<&str>,
) -> Result<Option<HistoryCursor>, ApplicationError> {
    let cursor = cursor.map(decode_cursor::<HistoryCursor>).transpose()?;
    if cursor.is_some_and(|cursor| cursor.session.get() != session_id) {
        return Err(ApplicationError::bad_request(
            "The cursor belongs to a different session.",
        ));
    }
    Ok(cursor)
}
pub(crate) fn encode_part_cursor(
    _session_id: i64,
    cursor: Option<HistoryCursor>,
) -> Result<Option<String>, ApplicationError> {
    cursor.map(|cursor| encode_cursor(&cursor)).transpose()
}

/// Project an execution's failed round or missing final failure notice into the
/// current public error contract. The durable execution facts remain unchanged.
pub(crate) async fn append_execution_failures(
    reader: &KernelReader,
    session: SessionId,
    entries: &[EntryView],
    parts: &mut Vec<PartResource>,
) -> Result<(), ApplicationError> {
    use agena_storage::kernel::ExecutionPhase;

    // A paged transcript gives independent notices their own run anchors when
    // an attempt has no assistant reply. Those anchors still share one failure.
    // User entries describe the current attempt; other entries describe the
    // generation that owns them, including inherited entries from a fork.
    let attempt = |entry: &EntryView| {
        (
            entry.origin_session_id,
            entry.execution_id,
            entry.execution_generation,
        )
    };
    let error_entries: HashSet<_> = parts
        .iter()
        .filter(|part| part.kind == "error" && part.content["projection_error"] != true)
        .map(|part| part.part_id)
        .collect();
    let displayed_failures: HashSet<_> = entries
        .iter()
        .filter(|entry| {
            matches!(entry.payload, EntryPayload::Notice { .. })
                && error_entries.contains(&entry.id.get())
        })
        .map(attempt)
        .collect();
    let attempts_with_reply: HashSet<_> = entries
        .iter()
        .filter(|entry| {
            entry.response_entry_id.is_some() && !matches!(entry.payload, EntryPayload::User { .. })
        })
        .map(attempt)
        .collect();
    let mut candidates = Vec::new();
    let mut seen_attempts = HashSet::new();
    let mut seen_runs: HashSet<_> = parts
        .iter()
        .filter(|part| error_entries.contains(&part.part_id))
        .filter_map(|part| part.run_id)
        .collect();
    for entry in entries {
        if entry.execution_phase != ExecutionPhase::Failed {
            continue;
        }
        let key = attempt(entry);
        if displayed_failures.contains(&key) {
            continue;
        }
        let (run_id, standalone) = if matches!(entry.payload, EntryPayload::User { .. }) {
            if attempts_with_reply.contains(&key) {
                continue;
            }
            match entry
                .response_entry_id
                .filter(|_| entry.generation == entry.execution_generation)
            {
                Some(reply) => (reply.get(), false),
                None => (entry.id.get(), true),
            }
        } else if let Some(reply) = entry.response_entry_id {
            (reply.get(), false)
        } else {
            continue;
        };
        if !seen_attempts.insert(key) {
            continue;
        }
        candidates.push((
            run_id,
            entry.execution_id,
            entry.execution_generation,
            entry.origin_session_id,
            entry.created_at_ms,
            entry.message_id.get(),
            standalone,
        ));
    }
    let mut failures = Vec::new();
    for (run_id, execution, generation, owner, candidate_created_at_ms, message_id, standalone) in
        candidates
    {
        if seen_runs.contains(&run_id) {
            continue;
        }
        if reader
            .has_failure_notice(session, execution, generation)
            .await
            .map_err(crate::kernel_error)?
        {
            // The durable error will be projected when its own page is read.
            continue;
        }
        let round = reader
            .failed_round(session, execution, generation)
            .await
            .map_err(crate::kernel_error)?;
        // A failed attempt does not always leave a failed provider round:
        // manager-level stops (repeat guard, continuation limit, prompt
        // budget) finish after a succeeded round. Keep the run's error part
        // visible even when only the attempt phase records the failure.
        let (content, source_id, created_at_ms) = match &*round {
            Some(round) => match round
                .provider_state
                .as_ref()
                .and_then(|state| state.get("failure"))
                .cloned()
            {
                Some(value) => match serde_json::from_value::<agena_failure::Failure>(value) {
                    Ok(failure) => (
                        failure_content(&failure)?,
                        round.id.get(),
                        // The error follows the content produced by the failed
                        // request, before any later attempt's response.
                        round.finished_at_ms.unwrap_or(round.created_at_ms),
                    ),
                    Err(error) => {
                        tracing::warn!(
                            round_id = round.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode provider round failure for transcript projection",
                                &error,
                            ),
                            "failed provider round could not be projected as a transcript error"
                        );
                        (manager_failure_content()?, run_id, candidate_created_at_ms)
                    }
                },
                None => (manager_failure_content()?, run_id, candidate_created_at_ms),
            },
            None => (manager_failure_content()?, run_id, candidate_created_at_ms),
        };
        seen_runs.insert(run_id);
        failures.push((
            run_id,
            source_id,
            created_at_ms,
            content,
            owner,
            message_id,
            standalone,
        ));
    }

    let mut used_ids = parts
        .iter()
        .map(|part| part.part_id)
        .collect::<std::collections::HashSet<_>>();
    for (run_id, round_id, created_at_ms, content, owner, message_id, standalone) in failures {
        // Synthetic ids stay out of the durable entry range while remaining
        // decimal, which the Web message index requires. A pathological
        // durable-id collision simply advances to the next free value.
        let mut part_id = 2_000_000_000 + round_id;
        while !used_ids.insert(part_id) {
            part_id += 1;
        }
        // A run that never committed assistant content has no reply entry to
        // attach the failure to. The error part must then stand on its own as
        // that run's assistant message, otherwise the transcript shows a
        // failed session with nothing in it. Clients attach content by
        // `run_id == marker.part_id`, so the synthetic identity is both.
        let standalone_reply = standalone.then_some(part_id);
        parts.push(PartResource {
            part_id,
            kind: "error".into(),
            role: "assistant".into(),
            state: "failed".into(),
            run_state: Some("failed".into()),
            content,
            visibility: "both".into(),
            message_boundary: standalone,
            run_id: standalone_reply.or(Some(run_id)),
            message_id: Some(message_id),
            origin_session_id: owner.get(),
            revision: 1,
            started_at_ms: created_at_ms,
            finished_at_ms: Some(created_at_ms),
            created_at_ms,
            updated_at_ms: created_at_ms,
            ..PartResource::default()
        });
    }
    // Synthetic ids are identities, not timeline positions. This projection is
    // shared by transports, including clients which preserve server order.
    parts.sort_by_key(|part| (part.created_at_ms, part.run_id, part.part_id));
    Ok(())
}

fn failure_content(
    failure: &agena_failure::Failure,
) -> Result<serde_json::Value, ApplicationError> {
    let problem = agena_failure::UserProblem::from(failure);
    let category = serde_json::to_value(problem.category)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned));
    let mut extra = std::collections::BTreeMap::new();
    extra.insert(
        "problem".to_owned(),
        serde_json::to_value(&problem).map_err(|error| ApplicationError::internal_error(&error))?,
    );
    Ok(agena_runtime_contracts::part_content::ErrorContent {
        category,
        message: problem.user.fallback.clone(),
        detail: None,
        retry: None,
        extra,
    }
    .as_value())
}

/// Recovery or a malformed failure notice may leave only a failed attempt.
/// Preserve that known outcome without inventing an unavailable failure reason.
fn manager_failure_content() -> Result<serde_json::Value, ApplicationError> {
    use agena_failure::{
        Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
        RecoveryDirective, RetryDirective, UserPresentation,
    };
    failure_content(&Failure::new(
        FailureCode::new("runtime.execution_failure_unavailable"),
        FailureCategory::Internal,
        FailureResponsibility::System,
        RetryDirective::Never,
        RecoveryDirective::None,
        FailureImpact::OperationFailed,
        UserPresentation::new(
            "runtime.execution_failure_unavailable",
            "The response ended unexpectedly before a final answer was produced. \
             Its exact failure reason is unavailable. Send a new message to continue.",
        ),
    ))
}

fn requested_sections(sections: &[ToolDetailSection]) -> &[ToolDetailSection] {
    if sections.is_empty() {
        &[ToolDetailSection::Presentation]
    } else {
        sections
    }
}

/// Only presentation decoding is recoverable here. Membership, storage and
/// permission failures must still propagate from their authoritative readers.
#[derive(Debug)]
struct ToolResultProjectionError {
    field: &'static str,
    source: serde_json::Error,
}

fn decode_tool_result_field<T: serde::de::DeserializeOwned>(
    field: &'static str,
    value: Option<serde_json::Value>,
) -> Result<Option<T>, ToolResultProjectionError> {
    value
        .filter(|value| !value.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|source| ToolResultProjectionError { field, source })
}

fn tool_result_projection_error_content(
    tool_id: i64,
    result: Option<&serde_json::Value>,
    error: &ToolResultProjectionError,
) -> Result<serde_json::Value, ApplicationError> {
    tracing::warn!(
        tool_id,
        field = error.field,
        category = ?error.source.classify(),
        line = error.source.line(),
        column = error.source.column(),
        "stored tool result could not be displayed; preserving the record and other transcript parts"
    );
    let message = format!(
        "This stored tool result cannot be displayed because its {} field is invalid. \
         The original record has been preserved; other messages can still be opened.",
        error.field,
    );
    // A malformed output/metadata field must not erase a valid execution
    // failure. Keep its public identity and failure reason, and append only the
    // reviewed projection context. Never expose the private raw result.
    let failure = result
        .and_then(|value| value.get("failure"))
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value::<agena_failure::Failure>(value.clone()).ok());
    let mut content = if let Some(failure) = failure {
        let mut content = failure_content(&failure)?;
        content["message"] = serde_json::Value::String(format!(
            "{}\n\n{message}",
            content["message"].as_str().unwrap_or_default(),
        ));
        // Clients render UserProblem, not ErrorContent's internal headline.
        content["problem"]["user"]["fallback"] = content["message"].clone();
        content["detail"] = serde_json::Value::String(message);
        content
    } else {
        use agena_failure::{
            Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
            RecoveryDirective, RetryDirective, UserPresentation,
        };
        // Clients consume the public problem contract even when the stored
        // result carries no valid execution failure. Only the field name enters
        // this reviewed message; stored values and decoder diagnostics stay private.
        failure_content(&Failure::new(
            FailureCode::new("runtime.tool_result_projection_failed"),
            FailureCategory::Internal,
            FailureResponsibility::System,
            RetryDirective::Never,
            RecoveryDirective::None,
            FailureImpact::OperationFailed,
            UserPresentation::validated("runtime.tool_result_projection_failed", message),
        ))?
    };
    content["projection_error"] = serde_json::Value::Bool(true);
    content["tool_call_id"] = serde_json::Value::from(tool_id);
    content["invalid_field"] = serde_json::Value::from(error.field);
    Ok(content)
}

pub(crate) async fn project_kernel_entry(
    reader: &KernelReader,
    session: SessionId,
    entry: &EntryView,
) -> Result<PartResource, ApplicationError> {
    let run_state = match entry.execution_phase {
        agena_storage::kernel::ExecutionPhase::Queued => "pending",
        agena_storage::kernel::ExecutionPhase::Running => "running",
        agena_storage::kernel::ExecutionPhase::Succeeded => "completed",
        agena_storage::kernel::ExecutionPhase::Failed => "failed",
        agena_storage::kernel::ExecutionPhase::Cancelled => "cancelled",
        agena_storage::kernel::ExecutionPhase::Interrupted => "failed",
    };
    // A running attempt usually has several finished reasoning/text streams.
    // Only an open capture is still producing tokens; treating every part of a
    // running attempt as running leaves completed thoughts spinning forever.
    let content_state = match entry.execution_phase {
        agena_storage::kernel::ExecutionPhase::Queued => "pending",
        agena_storage::kernel::ExecutionPhase::Running
            if entry.content_state == Some(CaptureState::Open) =>
        {
            "running"
        }
        _ => "completed",
    };
    let is_user_or_interaction = matches!(
        entry.payload,
        EntryPayload::User { .. } | EntryPayload::Interaction { .. }
    );
    let effective_run_id = if is_user_or_interaction {
        entry.response_entry_id
    } else {
        entry.response_entry_id.or(Some(entry.id))
    };
    let message_boundary = effective_run_id == Some(entry.id);
    let mut part = PartResource {
        part_id: entry.id.get(),
        role: "assistant".into(),
        state: content_state.into(),
        run_state: message_boundary.then(|| run_state.to_owned()),
        visibility: "both".into(),
        run_id: effective_run_id.map(|id| id.get()),
        message_id: Some(entry.message_id.get()),
        message_boundary,
        origin_session_id: entry.origin_session_id.get(),
        revision: entry.revision.get(),
        created_at_ms: entry.created_at_ms,
        started_at_ms: entry.created_at_ms,
        updated_at_ms: entry.created_at_ms.saturating_add(entry.revision.get()),
        finished_at_ms: entry
            .execution_phase
            .is_terminal()
            .then_some(entry.created_at_ms),
        ..PartResource::default()
    };
    match &entry.payload {
        EntryPayload::User {
            document,
            author,
            origin,
            ..
        } => {
            part.author = author.clone().map(Box::new);
            part.origin = origin.clone().map(Box::new);
            part.kind = "text".into();
            part.role = "user".into();
            part.run_id = Some(entry.id.get());
            part.message_boundary = true;
            part.run_state = Some(
                match entry.execution_phase {
                    agena_storage::kernel::ExecutionPhase::Queued if !entry.execution_started => {
                        "pending"
                    }
                    agena_storage::kernel::ExecutionPhase::Cancelled
                        if !entry.execution_started =>
                    {
                        "cancelled"
                    }
                    _ => "completed",
                }
                .into(),
            );
            part.content = serde_json::json!({"text":document.text(),"document":document,
                "execution_id":entry.execution_id,"run_kind":"user_send",
                "queue_only":!entry.execution_started});
        }
        EntryPayload::Text { content_id } | EntryPayload::Reasoning { content_id } => {
            let reasoning = matches!(&entry.payload, EntryPayload::Reasoning { .. });
            if let Some(phase) = entry.compaction_phase {
                let (outcome, state) = match phase {
                    agena_storage::kernel::ProviderRoundPhase::Running => ("running", "running"),
                    agena_storage::kernel::ProviderRoundPhase::Succeeded
                        if entry.compaction_committed =>
                    {
                        ("compacted", "completed")
                    }
                    agena_storage::kernel::ProviderRoundPhase::Succeeded => {
                        ("unchanged", "completed")
                    }
                    agena_storage::kernel::ProviderRoundPhase::Failed
                        if entry.execution_phase
                            == agena_storage::kernel::ExecutionPhase::Cancelled =>
                    {
                        ("cancelled", "cancelled")
                    }
                    agena_storage::kernel::ProviderRoundPhase::Failed => ("failed", "failed"),
                    agena_storage::kernel::ProviderRoundPhase::Interrupted => {
                        ("cancelled", "cancelled")
                    }
                };
                part.kind = "compaction".into();
                part.visibility = "user".into();
                part.state = state.into();
                part.content = serde_json::json!({"outcome":outcome,"run_kind":"compaction",
                    "resources":[agena_domain::ContentRef {
                        resource_id:*content_id, kind:agena_domain::ContentKind::Text }]});
                return Ok(part);
            }
            part.kind = if reasoning { "think" } else { "text" }.into();
            if entry.content_kind == Some(agena_domain::ContentKind::Structured) {
                let snapshot = reader
                    .event_snapshot(session, *content_id)
                    .await
                    .map_err(crate::kernel_error)?;
                if let Some(document) = &snapshot.document {
                    let text = document.plain_text();
                    part.revision = part.revision.max(snapshot.through.sequence as i64);
                    part.content = if reasoning {
                        serde_json::json!({"raw":[text],"external_agent_document":true})
                    } else {
                        serde_json::json!({"text":text,"external_agent_document":true})
                    };
                    if document.blocks.iter().any(|block| {
                        matches!(
                            block,
                            agena_domain::ViewBlock::Media { .. }
                                | agena_domain::ViewBlock::Text { .. }
                        )
                    }) {
                        part.presentation = Some(agena_domain::PartDocument {
                            title: String::new(),
                            summary: String::new(),
                            blocks: document.blocks.clone(),
                        });
                    }
                }
            } else {
                part.content = serde_json::json!({"text":"","resources":[agena_domain::ContentRef {
                    resource_id:*content_id,kind:agena_domain::ContentKind::Text }],
                    "execution_id":entry.execution_id});
            }
        }
        EntryPayload::Compaction { summary, through } => {
            part.kind = "compaction".into();
            part.visibility = "user".into();
            part.content = serde_json::json!({"outcome":"compacted","resources":[agena_domain::ContentRef {
                resource_id:*summary, kind:agena_domain::ContentKind::Text }],"compaction_through":through,
                "run_kind":"compaction"});
        }
        // Starting the context over is not a summary: nothing was produced and
        // the earlier turns stay readable, so it has its own kind and carries
        // no resource.
        EntryPayload::ContextCleared { through } => {
            part.kind = "context_cleared".into();
            part.visibility = "user".into();
            part.state = "completed".into();
            part.content =
                serde_json::json!({"cleared_through":through,"run_kind":"clear_context"});
        }
        EntryPayload::Notice { text } => {
            match agena_runtime_contracts::part_content::decode_notice(text) {
                agena_runtime_contracts::part_content::DecodedNotice::Hook(decoded) => {
                    match decoded {
                        Ok(hook) => {
                            apply_hook_content(&mut part, hook);
                        }
                        Err(error) => {
                            tracing::warn!(
                                entry_id = entry.id.get(),
                                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                    "decode plugin hook notice for transcript projection",
                                    &error,
                                ),
                                "plugin hook notice could not be decoded; hiding its marker"
                            );
                            apply_unreadable_notice(
                                &mut part,
                                "Plugin hook activity could not be decoded.",
                            );
                        }
                    }
                }
                agena_runtime_contracts::part_content::DecodedNotice::SystemNotification(
                    decoded,
                ) => match decoded {
                    Ok(notification) => apply_system_notification(&mut part, notification),
                    Err(error) => {
                        tracing::warn!(
                            entry_id = entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode background notification for transcript projection",
                                &error,
                            ),
                            "background notification could not be decoded; hiding its marker"
                        );
                        apply_unreadable_notice(
                            &mut part,
                            "Background notification could not be decoded.",
                        );
                    }
                },
                agena_runtime_contracts::part_content::DecodedNotice::Failure(decoded) => {
                    match decoded {
                        Ok(failure) => {
                            part.kind = "error".into();
                            part.state = "failed".into();
                            part.run_state = Some("failed".into());
                            part.content = failure_content(&failure)?;
                        }
                        Err(error) => {
                            tracing::warn!(
                                entry_id = entry.id.get(),
                                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                    "decode execution failure notice for transcript projection",
                                    &error,
                                ),
                                "execution failure notice could not be decoded; hiding its marker"
                            );
                            apply_unreadable_notice(
                                &mut part,
                                "Execution failure details could not be decoded.",
                            );
                        }
                    }
                }
                agena_runtime_contracts::part_content::DecodedNotice::Compaction(decoded) => {
                    match decoded {
                        Ok(compaction) => apply_compaction_notice(&mut part, compaction),
                        Err(error) => {
                            tracing::warn!(
                                entry_id = entry.id.get(),
                                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                    "decode compaction notice for transcript projection",
                                    &error,
                                ),
                                "compaction notice could not be decoded; hiding its marker"
                            );
                            apply_unreadable_notice(
                                &mut part,
                                "Compaction details could not be decoded.",
                            );
                        }
                    }
                }
                agena_runtime_contracts::part_content::DecodedNotice::UserSteer(decoded) => {
                    match decoded {
                        Ok(steer) => apply_notice_part(
                            &mut part,
                            agena_runtime_contracts::NoticePart {
                                kind: "user_steer".into(),
                                summary: steer.summary_text(),
                                detail: None,
                                title: Some("Additional instruction".into()),
                            },
                        ),
                        Err(error) => {
                            tracing::warn!(
                                entry_id = entry.id.get(),
                                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                    "decode user steering notice for transcript projection",
                                    &error,
                                ),
                                "user steering notice could not be decoded; hiding its marker"
                            );
                            apply_unreadable_notice(
                                &mut part,
                                "Additional instruction could not be decoded.",
                            );
                        }
                    }
                }
                agena_runtime_contracts::part_content::DecodedNotice::StructuredNotice(notice) => {
                    apply_notice_part(&mut part, notice);
                }
                agena_runtime_contracts::part_content::DecodedNotice::Plain(text) => {
                    apply_notice_text(&mut part, text);
                }
            }
        }
        EntryPayload::Tool { tool_id } => 'tool_projection: {
            let tool = reader
                .tool(session, *tool_id)
                .await
                .map_err(crate::kernel_error)?;
            let state = match tool.phase {
                ToolPhase::Preparing => agena_domain::ToolResultState::Pending,
                ToolPhase::Running => agena_domain::ToolResultState::Running,
                ToolPhase::Succeeded => agena_domain::ToolResultState::Completed,
                ToolPhase::Cancelled => agena_domain::ToolResultState::Cancelled,
                ToolPhase::Failed | ToolPhase::Interrupted => agena_domain::ToolResultState::Failed,
            };
            part.state = match tool.phase {
                ToolPhase::Preparing => "pending",
                ToolPhase::Running => "running",
                ToolPhase::Succeeded => "completed",
                ToolPhase::Cancelled => "cancelled",
                _ => "failed",
            }
            .into();
            part.revision = part.revision.max(tool.revision.get());
            // Tool lifetimes are independent of the enclosing execution. A
            // finished tool can belong to a still-running attempt, and an old
            // terminal record may have no recorded end. Preserve those facts
            // even if its result later fails the presentation projection.
            part.started_at_ms = tool.created_at_ms;
            part.finished_at_ms = match tool.phase {
                ToolPhase::Preparing | ToolPhase::Running => None,
                _ => tool.finished_at_ms,
            };
            part.updated_at_ms = part.finished_at_ms.unwrap_or(tool.created_at_ms);
            // Authoritative reads and interaction validation are deliberately
            // outside the recoverable result-presentation boundary below.
            let mut authorization = agena_domain::OperationAuthorization::default();
            let mut user_input = agena_domain::OperationUserInput::default();
            for id in &tool.interactions {
                let interaction = reader
                    .interaction(session, *id)
                    .await
                    .map_err(crate::kernel_error)?;
                project_interaction(session, &interaction, &mut authorization, &mut user_input)?;
            }
            let result = tool.result.as_ref();
            let decode = |key: &str| {
                result
                    .and_then(|value| value.get(key))
                    .filter(|value| !value.is_null())
                    .cloned()
            };
            let decoded = (|| -> Result<_, ToolResultProjectionError> {
                if result.is_some_and(|value| !value.is_null() && !value.is_object()) {
                    return Err(ToolResultProjectionError {
                        field: "result",
                        source: <serde_json::Error as serde::de::Error>::custom(
                            "stored tool result must be a JSON object",
                        ),
                    });
                }
                let output = if let Some(raw_output) = decode("raw_output") {
                    // Executed tools own their RawOutput. Catalog queries use
                    // the separate Tool API response contract below.
                    Some(raw_output)
                } else {
                    let response = decode_tool_result_field::<
                        serde_json::Map<String, serde_json::Value>,
                    >(
                        "tool_api_response", decode("tool_api_response")
                    )?;
                    let text = decode_tool_result_field::<String>(
                        "tool_api_response.output_text",
                        response.and_then(|mut response| response.remove("output_text")),
                    )?;
                    text.map(|text| serde_json::json!({"payload": {"text": text}}))
                };
                let output =
                    decode_tool_result_field::<agena_domain::RawOutput>("raw_output", output)?;
                let invocation = decode_tool_result_field::<agena_domain::ToolInvocation>(
                    "invocation",
                    decode("invocation"),
                )?;
                let tool_api_call = decode_tool_result_field::<agena_domain::ToolApiCall>(
                    "tool_api_call",
                    decode("tool_api_call"),
                )?;
                let error = decode_tool_result_field::<agena_failure::Failure>(
                    "failure",
                    decode("failure"),
                )?
                .map(|failure| agena_domain::OperationError { failure });
                let metadata = decode_tool_result_field::<
                    std::collections::BTreeMap<String, serde_json::Value>,
                >("metadata", decode("metadata"))?
                .unwrap_or_default();
                Ok((output, invocation, tool_api_call, error, metadata))
            })();
            let (output, invocation, tool_api_call, error, metadata) = match decoded {
                Ok(fields) => fields,
                Err(error) => {
                    // Keep the durable part identity, history ordering and
                    // execution state. This is a visible projection failure,
                    // not a fabricated successful tool or a rewritten record.
                    part.kind = "error".into();
                    part.state = "failed".into();
                    part.content =
                        tool_result_projection_error_content(tool.id.get(), result, &error)?;
                    break 'tool_projection;
                }
            };
            let tool_api_call = tool_api_call.or_else(|| {
                agena_domain::ToolApiFunction::from_function_name(&tool.call.name).and_then(
                    |function| {
                        agena_domain::StructuredObject::try_from(tool.call.input.clone())
                            .ok()
                            .map(|arguments| agena_domain::ToolApiCall {
                                function,
                                arguments,
                            })
                    },
                )
            });
            let (name, plugin, input) = if let Some(invocation) = invocation {
                (
                    invocation.name,
                    invocation.plugin_name,
                    serde_json::Value::from(invocation.input),
                )
            } else if tool_api_call
                .as_ref()
                .is_some_and(|call| call.function == agena_domain::ToolApiFunction::Call)
                && let Some(name) = tool
                    .call
                    .input
                    .get("tool")
                    .and_then(serde_json::Value::as_str)
            {
                let input = tool
                    .call
                    .input
                    .get("input")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                // The durable protocol call keeps the model's exact wire input,
                // while every transcript consumer expects execution arguments.
                // Decode accepted strings here just as dispatch does, including
                // before a result has supplied a normalized invocation. Invalid
                // inputs stay intact for failure details instead of becoming {}.
                let input = agena_tool_api::normalize_tool_call_input(name, input.clone())
                    .map(serde_json::Value::Object)
                    .unwrap_or(input);
                (name.to_owned(), None, input)
            } else {
                (tool.call.name.clone(), None, tool.call.input.clone())
            };
            part.summary = result
                .and_then(|value| value.get("summary"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            // Once the provider publishes its final result the live document
            // is superseded by the complete presentation of that result.
            let external_preview: Option<agena_domain::ContentId> = output
                .as_ref()
                .filter(|_| {
                    tool.execution_kind == agena_storage::kernel::ToolExecutionKind::ProviderHosted
                })
                .and_then(|raw| raw.payload.as_ref()?.pointer("/external_agent/preview_id"))
                .and_then(serde_json::Value::as_str)
                .and_then(|id| id.parse().ok());
            part.kind = "tool_call".into();
            part.content = agena_runtime_contracts::part_content::ToolCallContent {
                name,
                plugin,
                input,
                tool_api_call,
                call_id: tool.id.get(),
                state,
                output,
                resources: tool
                    .outputs
                    .iter()
                    .filter(|source| Some(source.id) != external_preview)
                    .map(|source| agena_domain::ContentRef {
                        resource_id: source.id,
                        kind: source.kind,
                    })
                    .collect(),
                authorization,
                user_input,
                error,
                metadata,
                lifecycle: agena_domain::TimeRange {
                    start_ms: part.started_at_ms,
                    end_ms: part.finished_at_ms,
                },
            }
            .as_value();
        }
        EntryPayload::Interaction { interaction_id } => {
            let interaction = reader
                .interaction(session, *interaction_id)
                .await
                .map_err(crate::kernel_error)?;
            part.kind = "interaction".into();
            part.visibility = "user".into();
            part.content = serde_json::to_value(&*interaction)
                .map_err(|error| ApplicationError::internal_error(&error))?;
        }
    }
    if part.kind != "tool_call" && part.kind != "error" {
        part.content["execution_id"] = serde_json::to_value(entry.execution_id)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        part.content["execution_phase"] = serde_json::to_value(entry.execution_phase)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        part.content["generation"] = serde_json::to_value(entry.generation)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        if entry.execution_phase == agena_storage::kernel::ExecutionPhase::Interrupted {
            part.content["abort_reason"] = serde_json::json!("process_restart");
        }
    }
    // A boundary's execution state can advance without editing its content
    // entry. Give those snapshots increasing revisions too, so a refresh or
    // delayed live event cannot leave a claimed input pending in client caches.
    // Phase ranks are monotonic within one attempt; eight slots leave every
    // retry newer than its predecessor's terminal state.
    let phase_revision = match entry.execution_phase {
        agena_storage::kernel::ExecutionPhase::Queued => 0,
        agena_storage::kernel::ExecutionPhase::Running => 1,
        agena_storage::kernel::ExecutionPhase::Succeeded => 2,
        agena_storage::kernel::ExecutionPhase::Failed => 3,
        agena_storage::kernel::ExecutionPhase::Cancelled => 4,
        agena_storage::kernel::ExecutionPhase::Interrupted => 5,
    };
    part.revision = part.revision.saturating_add(
        (entry.execution_generation.get() - 1)
            .saturating_mul(8)
            .saturating_add(phase_revision),
    );
    if !matches!(&entry.payload, EntryPayload::Tool { .. }) {
        part.updated_at_ms = part.created_at_ms.saturating_add(part.revision);
    }
    if part.kind == "text"
        && part.role == "assistant"
        && let Some(text) = part.content.get("text").and_then(serde_json::Value::as_str)
    {
        part.inline_ui = crate::application_inline_ui::resolve_inline_text(reader, session, text)
            .await
            .map_err(crate::kernel_error)?;
    }
    Ok(part)
}

fn apply_hook_content(
    part: &mut PartResource,
    hook: agena_runtime_contracts::part_content::HookContent,
) {
    part.kind = agena_runtime_contracts::part_content::HookContent::kind().into();
    part.summary = Some(hook.summary.clone());
    part.content = hook.as_value();
}

fn apply_system_notification(
    part: &mut PartResource,
    mut notification: agena_runtime_contracts::part_content::SystemNotificationContent,
) {
    if let Some(body) = notification.agent_message_body()
        && body != notification.body
    {
        notification.detail = Some(body.to_owned());
    }
    part.kind = agena_runtime_contracts::part_content::SystemNotificationContent::kind().into();
    part.summary = Some(notification.summary.clone());
    part.content = notification.as_value();
}

fn apply_compaction_notice(
    part: &mut PartResource,
    mut compaction: agena_runtime_contracts::part_content::CompactionContent,
) {
    let state = match compaction.outcome.as_deref() {
        Some("running" | "in_progress") => "running",
        Some("failed" | "error") => "failed",
        Some("cancelled" | "canceled") => "cancelled",
        _ => "completed",
    };
    compaction
        .extra
        .entry("run_kind".into())
        .or_insert_with(|| serde_json::json!("compaction"));
    part.kind = agena_runtime_contracts::part_content::CompactionContent::kind().into();
    part.visibility = "user".into();
    part.state = state.into();
    if part.message_boundary {
        part.run_state = Some(state.into());
    }
    part.summary = compaction
        .summary_text()
        .map(str::to_owned)
        .or_else(|| compaction.detail.clone());
    part.content = compaction.as_value();
}

fn apply_notice_part(part: &mut PartResource, notice: agena_runtime_contracts::NoticePart) {
    part.kind = agena_runtime_contracts::part_content::NoticeContent::kind().into();
    if notice.kind == "external_agent_error" {
        part.state = "failed".into();
        if part.message_boundary {
            part.run_state = Some("failed".into());
        }
    }
    part.summary = Some(notice.summary.clone());
    part.content = agena_runtime_contracts::part_content::NoticeContent {
        kind: notice.kind,
        summary: notice.summary,
        detail: notice.detail,
        title: notice.title,
        extra: Default::default(),
    }
    .as_value();
}

fn apply_notice_text(part: &mut PartResource, text: &str) {
    part.kind = agena_runtime_contracts::part_content::TextContent::kind().into();
    part.content = agena_runtime_contracts::part_content::TextContent {
        text: text.to_owned(),
        synthetic: true,
        ..Default::default()
    }
    .as_value();
}

fn apply_unreadable_notice(part: &mut PartResource, text: &str) {
    apply_notice_text(part, text);
}

fn project_interaction(
    session: SessionId,
    interaction: &agena_storage::kernel::InteractionView,
    authorization: &mut agena_domain::OperationAuthorization,
    user_input: &mut agena_domain::OperationUserInput,
) -> Result<(), ApplicationError> {
    use agena_storage::kernel::{InteractionDecision, InteractionRequest};
    let request_id = interaction.id.get().to_string();
    match &interaction.request {
        InteractionRequest::Permission {
            action_key,
            description,
        } => {
            let request = agena_domain::PermissionRequest {
                request_id: request_id.clone(),
                session_id: Some(session.get()),
                action: serde_json::from_str(action_key)
                    .map_err(|error| ApplicationError::internal_error(&error))?,
                related_actions: Vec::new(),
                requested_actions: Vec::new(),
                reason: description.clone(),
                explanation: String::new(),
                source: Some("kernel".into()),
                scope: None,
                operator: None,
                trace: Vec::new(),
                created_at: chrono::DateTime::from_timestamp_millis(interaction.created_at_ms)
                    .unwrap_or(chrono::DateTime::UNIX_EPOCH),
            };
            let reply = match &interaction.decision {
                Some(InteractionDecision::Permission { reply, .. }) => Some(reply.clone()),
                Some(InteractionDecision::Cancel) => Some(agena_domain::PermissionReply {
                    request_id,
                    kind: agena_domain::PermissionReplyKind::DenyOnce,
                    reason: None,
                    scope: None,
                }),
                Some(_) => {
                    return Err(ApplicationError::internal(
                        "A permission interaction has an invalid decision.",
                    ));
                }
                None => None,
            };
            authorization
                .permissions
                .push(agena_domain::OperationPermission {
                    request,
                    reply,
                    replied_at_ms: interaction.decided_at_ms,
                });
        }
        InteractionRequest::Input { request } => {
            let mut request = request.clone();
            request.request_id = request_id.clone();
            request.session_id = Some(session.get());
            let reply = match &interaction.decision {
                Some(InteractionDecision::Input(value)) => {
                    let mut reply: agena_domain::UserInputReply = serde_json::from_str(value)
                        .map_err(|error| ApplicationError::internal_error(&error))?;
                    reply.request_id = request_id;
                    Some(reply)
                }
                Some(_) => Some(agena_domain::UserInputReply {
                    request_id,
                    kind: agena_domain::UserInputReplyKind::Cancel,
                    answers: Default::default(),
                    reason: None,
                }),
                None => None,
            };
            user_input
                .requests
                .push(agena_domain::OperationUserInputRecord {
                    request,
                    reply,
                    replied_at_ms: interaction.decided_at_ms,
                });
        }
    }
    Ok(())
}

impl Application {
    /// Read only live tool entries owned by this session. Non-tool history and
    /// inherited tools are excluded by the indexed kernel query before bodies
    /// are loaded. File evidence uses raw facts, so no presentation is rendered.
    pub async fn read_owned_tool_parts(
        &self,
        session_id: i64,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<OwnedToolPartsPage, ApplicationError> {
        let session = crate::kernel_session_id(session_id)?;
        let cursor = cursor.map(decode_cursor::<OwnedToolCursor>).transpose()?;
        if cursor.is_some_and(|cursor| cursor.session != session) {
            return Err(ApplicationError::bad_request(
                "The cursor belongs to a different session.",
            ));
        }
        let reader = &self.session_kernel()?.reader;
        let page = reader
            .owned_tool_entries(session, cursor, limit.clamp(1, 128))
            .await
            .map_err(crate::kernel_error)?;
        let mut parts = Vec::with_capacity(page.entries.len());
        for entry in &page.entries {
            parts.push(project_kernel_entry(reader, session, entry).await?);
        }
        // Each tool detail is an authoritative read. Session control changes
        // (titles, rounds, text, etc.) do not invalidate durable tool evidence.
        // Transports retain the resource token captured before this read, so
        // concurrent edits get a trailing validation rather than a false 409.
        Ok(OwnedToolPartsPage {
            parts,
            control_version: page.control_version,
            next_cursor: page.next.map(|cursor| encode_cursor(&cursor)).transpose()?,
            has_more: page.has_more,
        })
    }

    /// Projects a single stored session entry into its API part resource representation.
    pub async fn project_entry(
        &self,
        session_id: i64,
        entry: &EntryView,
        sections: &[ToolDetailSection],
    ) -> Result<PartResource, ApplicationError> {
        let mut part = project_kernel_entry(
            &self.session_kernel()?.reader,
            crate::kernel_session_id(session_id)?,
            entry,
        )
        .await?;
        self.project_part_resource(&mut part, sections).await;
        Ok(part)
    }

    /// Reads a paginated slice of projected transcript parts for a session.
    pub async fn read_parts(
        &self,
        request: ReadPartsParams,
    ) -> Result<SessionPartsResource, ApplicationError> {
        if request.ids.len() > 256
            || request.run_ids.len() > 32
            || request
                .ids
                .iter()
                .chain(&request.run_ids)
                .any(|id| *id <= 0)
        {
            return Err(ApplicationError::bad_request(
                "The entry selection exceeds its limit or contains an invalid identity.",
            ));
        }
        let session = crate::kernel_session_id(request.session_id)?;
        let reader = &self.session_kernel()?.reader;
        let page = if request.ids.is_empty() {
            let max_limit = if request.run_ids.is_empty() {
                256
            } else {
                1024
            };
            reader
                .history_window(
                    session,
                    decode_part_cursor(request.session_id, request.cursor.as_deref())?,
                    &request.run_ids,
                    request.limit.unwrap_or(64).clamp(1, max_limit) as usize,
                )
                .await
        } else {
            if !request.run_ids.is_empty() || request.cursor.is_some() || request.limit.is_some() {
                return Err(ApplicationError::bad_request(
                    "Explicit entry identities cannot be combined with a history range.",
                ));
            }
            reader.history_by_ids(session, &request.ids).await
        }
        .map_err(crate::kernel_error)?;
        let entries = &page.entries;
        let mut parts = Vec::with_capacity(entries.len());
        for entry in entries {
            if !matches!(entry.payload, EntryPayload::Interaction { .. }) {
                parts.push(
                    self.project_entry(
                        request.session_id,
                        entry,
                        requested_sections(&request.sections),
                    )
                    .await?,
                );
            }
        }
        append_execution_failures(reader, session, entries, &mut parts).await?;
        let summary = reader.summary(session).await.map_err(crate::kernel_error)?;
        Ok(SessionPartsResource {
            session_id: request.session_id,
            version: page.metadata.metadata_version.get(),
            page: agena_api::pagination::PageInfo {
                returned: parts.len() as u64,
                has_more: page.has_more,
                next_cursor: encode_part_cursor(request.session_id, page.next)?,
                ..Default::default()
            },
            parts,
            runs: Vec::new(),
            user_message_count: Some(summary.user_message_count),
        })
    }

    /// Reads a paginated slice of run summaries for a session.
    ///
    /// When `until_part_id` or `until_user_message_ordinal` is specified,
    /// continues paging older runs until the target is included (capped at 64
    /// runs and 2048 parts per request) and returns a single contiguous
    /// `SessionPartsResource`.
    pub async fn read_runs(
        &self,
        request: ReadRunsParams,
    ) -> Result<SessionPartsResource, ApplicationError> {
        const MAX_TARGETED_RUNS: usize = 64;
        const MAX_TARGETED_PARTS: usize = 2048;

        if request.until_part_id.is_some() && request.until_user_message_ordinal.is_some() {
            return Err(ApplicationError::bad_request(
                "Cannot combine until_part_id and until_user_message_ordinal.",
            ));
        }
        if request.until_part_id.is_some_and(|id| id <= 0) {
            return Err(ApplicationError::bad_request(
                "Invalid target part identity.",
            ));
        }
        if request.until_user_message_ordinal == Some(0) {
            return Err(ApplicationError::bad_request(
                "Target user message ordinal must be at least 1.",
            ));
        }

        let session = crate::kernel_session_id(request.session_id)?;
        let reader = &self.session_kernel()?.reader;
        let initial_cursor = decode_part_cursor(request.session_id, request.cursor.as_deref())?;
        let page_limit = request.limit.unwrap_or(8).clamp(1, 32) as usize;
        let part_limit = request.part_limit.unwrap_or(32).clamp(1, 128) as usize;
        let sections = requested_sections(&request.sections);

        let target: Option<(i64, i64)> = if let Some(ordinal) = request.until_user_message_ordinal {
            let index = reader
                .message_index(session)
                .await
                .map_err(crate::kernel_error)?;
            index
                .entries
                .iter()
                .find(|entry| entry.ordinal == Some(ordinal))
                .map(|entry| (entry.anchor_part_id.get(), entry.run_id.get()))
        } else if let Some(part_id) = request.until_part_id {
            let lookup = reader
                .history_by_ids(session, &[part_id])
                .await
                .map_err(crate::kernel_error)?;
            lookup.entries.first().map(|entry| {
                let run_id = entry.response_entry_id.unwrap_or(entry.id).get();
                (part_id, run_id)
            })
        } else {
            None
        };

        let mut pages = Vec::new();
        let mut cursor = initial_cursor;
        let mut total_runs = 0usize;
        let mut total_parts = 0usize;
        loop {
            let remaining_runs = if target.is_some() {
                MAX_TARGETED_RUNS.saturating_sub(total_runs)
            } else {
                page_limit
            };
            if remaining_runs == 0 {
                break;
            }
            let chunk_limit = page_limit.min(remaining_runs);
            let page = reader
                .message_history(session, cursor, chunk_limit, part_limit)
                .await
                .map_err(crate::kernel_error)?;
            let found = target.is_some_and(|(target_part_id, target_run_id)| {
                page.entries
                    .iter()
                    .any(|entry| entry.id.get() == target_part_id)
                    || page
                        .messages
                        .iter()
                        .any(|message| message.id.get() == target_run_id)
            });
            total_runs += page.messages.len();
            total_parts += page.entries.len();
            let has_more = page.has_more;
            let next = page.next;
            pages.push(page);
            if target.is_none()
                || found
                || !has_more
                || next.is_none()
                || total_parts >= MAX_TARGETED_PARTS
            {
                break;
            }
            cursor = next;
        }

        let version = pages[0].metadata.metadata_version.get();
        let user_message_count = pages[0].user_message_count;
        let oldest = pages.last().expect("at least one page is fetched");
        let has_more = oldest.has_more;
        let next_cursor = encode_part_cursor(request.session_id, oldest.next)?;

        let mut parts = Vec::with_capacity(total_parts);
        let mut runs = Vec::with_capacity(total_runs);
        for page in pages.iter().rev() {
            for entry in &page.entries {
                parts.push(
                    self.project_entry(request.session_id, entry, sections)
                        .await?,
                );
            }
            append_execution_failures(reader, session, &page.entries, &mut parts).await?;
            for message in &page.messages {
                runs.push(RunSummaryResource {
                    run_id: message.id.get(),
                    part_count: message.entry_count,
                    page: agena_api::pagination::PageInfo {
                        returned: message.loaded_count,
                        has_more: message.loaded_count < message.entry_count,
                        next_cursor: encode_part_cursor(request.session_id, message.next)?,
                        ..Default::default()
                    },
                });
            }
        }

        let returned = runs.len() as u64;
        Ok(SessionPartsResource {
            session_id: request.session_id,
            version,
            parts,
            runs,
            user_message_count: Some(user_message_count),
            page: agena_api::pagination::PageInfo {
                returned,
                has_more,
                next_cursor,
                ..Default::default()
            },
        })
    }

    /// Reads the lightweight ordered navigation index of all visible message
    /// boundaries in a session.
    pub async fn read_message_index(
        &self,
        session_id: i64,
    ) -> Result<SessionMessageIndexResource, ApplicationError> {
        let session = crate::kernel_session_id(session_id)?;
        let reader = &self.session_kernel()?.reader;
        let page = reader
            .message_index(session)
            .await
            .map_err(crate::kernel_error)?;
        let entries = page
            .entries
            .iter()
            .map(|entry| MessageIndexEntryResource {
                ordinal: entry.ordinal,
                message_id: entry.message_id.get(),
                anchor_part_id: entry.anchor_part_id.get(),
                run_id: entry.run_id.get(),
                role: if entry.is_user {
                    "user".to_owned()
                } else {
                    "assistant".to_owned()
                },
            })
            .collect();
        Ok(SessionMessageIndexResource {
            session_id,
            version: page.metadata.metadata_version.get(),
            user_message_count: page.user_message_count,
            entries,
        })
    }
}

#[cfg(test)]
mod tool_input_projection_tests {
    #[test]
    fn unavailable_execution_failure_uses_the_public_problem_contract() {
        let content = super::manager_failure_content().unwrap();
        let problem: agena_failure::UserProblem =
            serde_json::from_value(content["problem"].clone()).unwrap();
        assert_eq!(content["message"], problem.user.fallback);
        assert!(
            problem
                .user
                .fallback
                .contains("exact failure reason is unavailable")
        );
        assert!(content["problem"].get("model").is_none());
        assert!(content["problem"].get("diagnostic").is_none());
    }

    use super::*;
    use agena_domain::{
        ComposerDocument, ComposerNode, StructuredObject, ToolApiCall, ToolApiFunction,
    };
    use agena_runtime_contracts::part_content::{
        HookContent, NoticeContent, SystemNotificationContent, ToolCallContent, hook_notice_text,
        system_notification_notice_text,
    };
    use agena_storage::kernel::{RequestId, ToolHandle, ToolResult, ToolStart};
    use serde_json::{Value, json};

    async fn read_tool_part(
        reader: &KernelReader,
        session: SessionId,
        tool: &ToolHandle,
        arguments: &Value,
    ) -> PartResource {
        let stored = reader.tool(session, tool.id()).await.unwrap();
        assert_eq!(
            &stored.call.input, arguments,
            "projection must not rewrite the protocol call"
        );
        let entry = reader.entry(session, stored.entry_id).await.unwrap();
        project_kernel_entry(reader, session, &entry).await.unwrap()
    }

    fn assert_input_projection(
        part: &PartResource,
        arguments: &Value,
        input: &Value,
        state: &str,
    ) -> ToolCallContent {
        assert_eq!(part.kind, "tool_call");
        assert_eq!(part.state, state);
        let content = ToolCallContent::try_from(&part.content).unwrap();
        assert_eq!(content.name, "shell.exec");
        assert_eq!(&content.input, input);
        assert_eq!(
            Value::from(content.tool_api_call.as_ref().unwrap().arguments.clone()),
            *arguments,
        );
        let details =
            agena_api::live::project_tool_call_content(&part.content, &[ToolDetailSection::Input]);
        assert_eq!(&details["input"], input);
        assert_eq!(details["tool_api_call"], part.content["tool_api_call"]);
        let presentation = agena_api::live::project_tool_call_content(
            &part.content,
            &[ToolDetailSection::Presentation],
        );
        assert!(presentation.get("input").is_none());
        let deferred_call: agena_domain::ToolApiCall =
            serde_json::from_value(presentation["tool_api_call"].clone()).unwrap();
        assert_eq!(deferred_call.function, agena_domain::ToolApiFunction::Call);
        assert_eq!(
            deferred_call
                .arguments
                .get("tool")
                .and_then(|v| v.as_text()),
            Some("shell.exec")
        );
        assert!(deferred_call.arguments.get("input").is_none());
        assert_eq!(presentation["resources"], part.content["resources"]);
        content
    }

    #[tokio::test]
    async fn tool_timing_projection_preserves_stored_lifetimes_and_membership() {
        use agena_storage::kernel::ExecutionPhase;

        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/tool-timing-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let foreign = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "B".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Check tool timing".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let tool = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: "timed-tool".into(),
                    name: "shell.exec".into(),
                    input: json!({"command":"true"}),
                },
            )
            .await
            .unwrap()
            .value;
        let running = reader.tool(session, tool.id()).await.unwrap();
        assert!(running.created_at_ms > 0);
        assert_eq!(running.finished_at_ms, None);
        let running_entry = reader.entry(session, running.entry_id).await.unwrap();
        let live = project_kernel_entry(reader, session, &running_entry)
            .await
            .unwrap();
        assert_eq!(live.started_at_ms, running.created_at_ms);
        assert_eq!(live.finished_at_ms, None);
        assert_eq!(live.updated_at_ms, running.created_at_ms);
        let lifecycle = ToolCallContent::try_from(&live.content).unwrap().lifecycle;
        assert_eq!(lifecycle.start_ms, running.created_at_ms);
        assert_eq!(lifecycle.end_ms, None);

        // A real SQLite completion records a measurable interval, with no
        // fabricated result timestamps or production database mutation.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tool.complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({}),
            },
        )
        .await
        .unwrap();
        let completed = reader.tool(session, tool.id()).await.unwrap();
        let end_ms = completed.finished_at_ms.unwrap();
        assert!(end_ms > completed.created_at_ms);
        let entry = reader.entry(session, completed.entry_id).await.unwrap();
        assert_eq!(entry.execution_phase, ExecutionPhase::Running);
        let projected = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(projected.started_at_ms, completed.created_at_ms);
        assert_eq!(projected.finished_at_ms, Some(end_ms));
        assert_eq!(projected.updated_at_ms, end_ms);
        assert_eq!(projected.created_at_ms, entry.created_at_ms);
        assert!(projected.revision > live.revision);
        for sections in [
            vec![],
            vec![ToolDetailSection::Input],
            vec![ToolDetailSection::Output],
            vec![ToolDetailSection::Metadata],
            vec![ToolDetailSection::Presentation],
        ] {
            let content = agena_api::live::project_tool_call_content(&projected.content, &sections);
            assert_eq!(content["lifecycle"]["start_ms"], completed.created_at_ms);
            assert_eq!(content["lifecycle"]["end_ms"], end_ms);
        }

        let broken = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: "timed-projection-error".into(),
                    name: "shell.exec".into(),
                    input: json!({}),
                },
            )
            .await
            .unwrap()
            .value;
        broken
            .complete(
                RequestId::new(),
                ToolResult {
                    phase: ToolPhase::Succeeded,
                    value: json!({"raw_output":17}),
                },
            )
            .await
            .unwrap();
        let broken_stored = reader.tool(session, broken.id()).await.unwrap();
        let broken_entry = reader.entry(session, broken_stored.entry_id).await.unwrap();
        let broken_part = project_kernel_entry(reader, session, &broken_entry)
            .await
            .unwrap();
        assert_eq!(broken_part.kind, "error");
        assert_eq!(broken_part.started_at_ms, broken_stored.created_at_ms);
        assert_eq!(broken_part.finished_at_ms, broken_stored.finished_at_ms);
        assert_eq!(
            broken_part.updated_at_ms,
            broken_stored.finished_at_ms.unwrap()
        );

        round.finish(RequestId::new(), None, true).await.unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
        let history = reader.history_window(session, None, &[], 64).await.unwrap();
        let history_entry = history
            .entries
            .iter()
            .find(|entry| entry.id == completed.entry_id)
            .unwrap();
        let historical = project_kernel_entry(reader, session, history_entry)
            .await
            .unwrap();
        assert_eq!(historical.started_at_ms, completed.created_at_ms);
        assert_eq!(historical.finished_at_ms, Some(end_ms));
        assert_eq!(historical.updated_at_ms, end_ms);
        assert!(historical.revision > projected.revision);
        let child = runtime
            .ports
            .sessions
            .fork(RequestId::new(), session, broken_stored.entry_id)
            .await
            .unwrap()
            .value
            .id;
        let inherited_entry = reader.entry(child, completed.entry_id).await.unwrap();
        let inherited = project_kernel_entry(reader, child, &inherited_entry)
            .await
            .unwrap();
        assert_eq!(inherited.started_at_ms, historical.started_at_ms);
        assert_eq!(inherited.finished_at_ms, historical.finished_at_ms);
        assert_eq!(inherited.origin_session_id, session.get());
        assert!(reader.tool(foreign, tool.id()).await.is_err());
        assert!(
            project_kernel_entry(reader, foreign, history_entry)
                .await
                .is_err()
        );

        // Current views carry the stored creation time; decoding never invents
        // an epoch timestamp for a record from another persistence contract.
        let mut current = serde_json::to_value(&*completed).unwrap();
        let decoded: agena_storage::kernel::ToolView =
            serde_json::from_value(current.clone()).unwrap();
        assert_eq!(decoded.created_at_ms, completed.created_at_ms);
        assert_eq!(decoded.finished_at_ms, completed.finished_at_ms);
        current.as_object_mut().unwrap().remove("created_at_ms");
        assert!(serde_json::from_value::<agena_storage::kernel::ToolView>(current).is_err());
        let rounds = reader.rounds(session, None, 64).await.unwrap();
        let mut current = serde_json::to_value(&rounds[0]).unwrap();
        let decoded: agena_storage::kernel::ProviderRoundView =
            serde_json::from_value(current.clone()).unwrap();
        assert_eq!(decoded, rounds[0]);
        current.as_object_mut().unwrap().remove("created_at_ms");
        assert!(
            serde_json::from_value::<agena_storage::kernel::ProviderRoundView>(current).is_err()
        );
    }

    #[tokio::test]
    async fn tool_input_projection_preserves_commands_across_live_completion_and_history_reads() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/tool-input-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Run a command".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let input = json!({
            "command": "printf '%s\\n' '\"quoted\"'\nprintf '%s' '你好'",
            "workdir": "/tmp/a b",
        });
        for (encoding, wire_input) in [input.clone(), json!(input.to_string())]
            .into_iter()
            .enumerate()
        {
            for with_invocation in [false, true] {
                let arguments = json!({"tool":"shell.exec", "input":wire_input});
                let draft = round
                    .begin_tool_draft(
                        RequestId::new(),
                        format!("command-{encoding}-{with_invocation}"),
                        "tools_call".into(),
                    )
                    .await
                    .unwrap()
                    .value;
                let pending = reader.tool(session, draft.id()).await.unwrap();
                assert_eq!(pending.phase, ToolPhase::Preparing);
                drop(pending);
                let tool = draft
                    .finalize(RequestId::new(), arguments.clone())
                    .await
                    .unwrap()
                    .value;
                let log = tool.begin_log(RequestId::new()).await.unwrap().value;
                let live = read_tool_part(reader, session, &tool, &arguments).await;
                let content = assert_input_projection(&live, &arguments, &input, "running");
                assert_eq!(content.resources[0].resource_id, log.id());
                let rendered_input = StructuredObject::try_from(content.input).unwrap();
                assert_eq!(
                    rendered_input.get("command").unwrap().as_text(),
                    input["command"].as_str()
                );

                let mut result = json!({"raw_output":{"payload":{"exit_code":0}}});
                if with_invocation {
                    // Successful tool serializers can retain an explicit null.
                    // It must project like an omitted failure, also from history.
                    result["failure"] = Value::Null;
                    result["invocation"] = serde_json::to_value(agena_domain::ToolInvocation::new(
                        "shell.exec".to_owned(),
                        StructuredObject::try_from(input.clone()).unwrap(),
                    ))
                    .unwrap();
                }
                tool.complete(
                    RequestId::new(),
                    ToolResult {
                        phase: ToolPhase::Succeeded,
                        value: result,
                    },
                )
                .await
                .unwrap();
                let completed = read_tool_part(reader, session, &tool, &arguments).await;
                let content = assert_input_projection(&completed, &arguments, &input, "completed");
                assert!(content.error.is_none());
                assert_eq!(content.resources[0].resource_id, log.id());

                // Reconstruct from the durable history query. Calls rejected
                // before execution can have no executable invocation object.
                let history = reader.history_window(session, None, &[], 64).await.unwrap();
                let entry = history.entries.iter().find(|entry| {
                    matches!(&entry.payload, EntryPayload::Tool { tool_id } if *tool_id == tool.id())
                }).unwrap();
                let rehydrated = project_kernel_entry(reader, session, entry).await.unwrap();
                assert_input_projection(&rehydrated, &arguments, &input, "completed");
            }
        }

        // Rejected calls must keep their actual input and failure details. A
        // malformed string, non-object JSON or missing input is never {}.
        for (index, raw_input) in [
            Some(json!("{")),
            Some(json!("[]")),
            Some(json!(r#""{}""#)),
            Some(Value::Null),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let mut arguments = json!({"tool":"shell.exec"});
            if let Some(input) = &raw_input {
                arguments["input"] = input.clone();
            }
            let call = ToolApiCall {
                function: ToolApiFunction::Call,
                arguments: StructuredObject::try_from(arguments.clone()).unwrap(),
            };
            let failure = agena_tool_api::ToolApiCatalog::default()
                .dispatch(&call)
                .unwrap_err()
                .failure();
            let tool = round
                .begin_tool(
                    RequestId::new(),
                    ToolStart {
                        call_id: format!("invalid-{index}"),
                        name: "tools_call".into(),
                        input: arguments.clone(),
                    },
                )
                .await
                .unwrap()
                .value;
            tool.complete(
                RequestId::new(),
                ToolResult {
                    phase: ToolPhase::Failed,
                    value: json!({"failure":failure}),
                },
            )
            .await
            .unwrap();
            let failed = read_tool_part(reader, session, &tool, &arguments).await;
            let content = assert_input_projection(
                &failed,
                &arguments,
                &raw_input.unwrap_or(Value::Null),
                "failed",
            );
            let document =
                crate::application_tools::tool_document_with_failure(&content, None).unwrap();
            assert_eq!(
                document.blocks[0].text_value(),
                Some(failure.user.fallback.as_str())
            );
            for section in [
                ToolDetailSection::Presentation,
                ToolDetailSection::Input,
                ToolDetailSection::Output,
                ToolDetailSection::Metadata,
            ] {
                let projected =
                    agena_api::live::project_tool_call_content(&failed.content, &[section]);
                let error: agena_domain::OperationError =
                    serde_json::from_value(projected["error"].clone()).unwrap();
                assert_eq!(
                    agena_failure::UserProblem::from(error.failure),
                    agena_failure::UserProblem::from(&failure),
                    "loading {section:?} must retain the failure even without output",
                );
            }
            assert_eq!(
                agena_failure::UserProblem::from(content.error.unwrap().failure),
                agena_failure::UserProblem::from(failure),
            );
        }

        // A malformed result is visibly isolated at its original entry. The
        // original facts remain available for repair; neighboring history must
        // not disappear because one optional field has the wrong shape.
        let invalid_fields = [
            ("result", json!([])),
            ("failure", json!("private-invalid-value")),
            ("failure", json!({})),
            ("failure", json!({"id":null})),
            ("raw_output", json!(17)),
            ("raw_output", json!({"attachments":[null]})),
            ("tool_api_response", json!(17)),
            ("tool_api_response.output_text", json!(17)),
            ("invocation", json!([])),
            (
                "invocation",
                json!({
                    "name":"shell.exec", "input":{},
                    "tool_api_call":{"function":"call", "arguments":{"private":"private-invalid-value"}},
                }),
            ),
            ("tool_api_call", json!(false)),
            ("metadata", json!([])),
        ];
        for (index, (field, value)) in invalid_fields.iter().enumerate() {
            let tool = round
                .begin_tool(
                    RequestId::new(),
                    ToolStart {
                        call_id: format!("invalid-projection-{index}"),
                        name: "shell.exec".into(),
                        input: input.clone(),
                    },
                )
                .await
                .unwrap()
                .value;
            let result = match *field {
                "result" => value.clone(),
                "tool_api_response.output_text" => json!({
                    "raw_output":null,
                    "tool_api_response":{"output_text":value},
                }),
                _ => {
                    let mut result = json!({});
                    result[*field] = value.clone();
                    result
                }
            };
            tool.complete(
                RequestId::new(),
                ToolResult {
                    phase: ToolPhase::Succeeded,
                    value: result.clone(),
                },
            )
            .await
            .unwrap();
            let stored = reader.tool(session, tool.id()).await.unwrap();
            let entry = reader.entry(session, stored.entry_id).await.unwrap();
            let projected = project_kernel_entry(reader, session, &entry).await.unwrap();
            assert_eq!(projected.part_id, entry.id.get());
            assert_eq!(projected.kind, "error");
            assert_eq!(projected.state, "failed");
            assert_eq!(projected.content["projection_error"], true);
            assert_eq!(projected.content["invalid_field"], *field);
            assert_eq!(projected.content["tool_call_id"], tool.id().get());
            let problem: agena_failure::UserProblem =
                serde_json::from_value(projected.content["problem"].clone()).unwrap();
            assert_eq!(
                problem.code.as_str(),
                "runtime.tool_result_projection_failed"
            );
            assert_eq!(projected.content["message"], problem.user.fallback);
            assert!(
                problem
                    .user
                    .fallback
                    .contains(&format!("{field} field is invalid"))
            );
            assert!(
                problem
                    .user
                    .fallback
                    .contains("original record has been preserved")
            );
            assert!(projected.content["problem"].get("model").is_none());
            assert!(projected.content["problem"].get("diagnostic").is_none());
            assert!(
                !projected
                    .content
                    .to_string()
                    .contains("private-invalid-value")
            );
            assert_eq!(stored.phase, ToolPhase::Succeeded);
            assert_eq!(stored.result.as_ref(), Some(&result));
        }

        let history = reader.history_window(session, None, &[], 64).await.unwrap();
        let mut projected = Vec::new();
        for entry in &history.entries {
            projected.push(project_kernel_entry(reader, session, entry).await.unwrap());
        }
        assert_eq!(
            projected.iter().filter(|part| part.kind == "error").count(),
            invalid_fields.len(),
        );
        assert!(
            projected
                .iter()
                .any(|part| { part.kind == "tool_call" && part.state == "completed" })
        );
        assert!(
            projected
                .iter()
                .any(|part| { part.kind == "tool_call" && part.state == "failed" })
        );
    }

    #[tokio::test]
    async fn tool_result_projection_preserves_media_nulls_and_real_failures() {
        use agena_storage::kernel::ExecutionPhase;

        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/tool-result-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let foreign = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "B".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Create an image".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let input = json!({"prompt":"An image"});
        let attachment = json!({
            "kind":"image", "mime":"image/png",
            "source":{"source":"local_path", "path":"/managed/session/image.png"},
            "filename":"image.png", "size_bytes":1024, "sha256":"abc123",
        });
        for explicit_nulls in [false, true] {
            for with_attachment in [false, true] {
                let tool = round
                    .begin_tool(
                        RequestId::new(),
                        ToolStart {
                            call_id: format!("media-{explicit_nulls}-{with_attachment}"),
                            name: "image_generation".into(),
                            input: input.clone(),
                        },
                    )
                    .await
                    .unwrap()
                    .value;
                let mut result = json!({
                    "tool_api_response":{"output_text":"Catalog output preview"},
                });
                if explicit_nulls {
                    for field in [
                        "raw_output",
                        "invocation",
                        "tool_api_call",
                        "failure",
                        "metadata",
                    ] {
                        result[field] = Value::Null;
                    }
                }
                if with_attachment {
                    result["raw_output"] = json!({
                        "payload":{"text":"Generated image"},
                        "attachments":[attachment.clone()],
                        "truncated":false,
                    });
                    // An unrelated malformed catalog response must not
                    // override or invalidate an executed tool's RawOutput.
                    result["tool_api_response"] = if explicit_nulls {
                        json!(17)
                    } else {
                        json!({"output_text":17})
                    };
                }
                tool.complete(
                    RequestId::new(),
                    ToolResult {
                        phase: ToolPhase::Succeeded,
                        value: result.clone(),
                    },
                )
                .await
                .unwrap();
                let stored = reader.tool(session, tool.id()).await.unwrap();
                assert_eq!(stored.result.as_ref(), Some(&result));
                let entry = reader.entry(session, stored.entry_id).await.unwrap();
                let projected = project_kernel_entry(reader, session, &entry).await.unwrap();
                let content = ToolCallContent::try_from(&projected.content).unwrap();
                assert_eq!(content.name, "image_generation");
                assert_eq!(content.input, input);
                assert!(content.error.is_none());
                assert!(content.metadata.is_empty());
                let output = content.output.unwrap();
                if with_attachment {
                    assert_eq!(output.attachments.len(), 1);
                    assert_eq!(
                        serde_json::to_value(&output.attachments[0]).unwrap(),
                        attachment
                    );
                    assert_eq!(output.text_content(), "Generated image");
                } else {
                    assert!(output.attachments.is_empty());
                    assert_eq!(output.text_content(), "Catalog output preview");
                }
            }
        }

        for (index, response) in [Value::Null, json!({"output_text":null}), json!({})]
            .into_iter()
            .enumerate()
        {
            let tool = round
                .begin_tool(
                    RequestId::new(),
                    ToolStart {
                        call_id: format!("empty-legacy-output-{index}"),
                        name: "image_generation".into(),
                        input: input.clone(),
                    },
                )
                .await
                .unwrap()
                .value;
            let result = json!({"raw_output":null,"tool_api_response":response});
            tool.complete(
                RequestId::new(),
                ToolResult {
                    phase: ToolPhase::Succeeded,
                    value: result.clone(),
                },
            )
            .await
            .unwrap();
            let stored = reader.tool(session, tool.id()).await.unwrap();
            let entry = reader.entry(session, stored.entry_id).await.unwrap();
            let projected = project_kernel_entry(reader, session, &entry).await.unwrap();
            let content = ToolCallContent::try_from(&projected.content).unwrap();
            assert!(content.output.is_none());
            assert!(content.error.is_none());
            assert_eq!(stored.result.as_ref(), Some(&result));
        }

        let failure = agena_tool_api::ToolApiCatalog::default()
            .dispatch(&ToolApiCall {
                function: ToolApiFunction::Call,
                arguments: StructuredObject::try_from(json!({
                    "tool":"shell.exec", "input":null,
                }))
                .unwrap(),
            })
            .unwrap_err()
            .failure();
        let problem = serde_json::to_value(agena_failure::UserProblem::from(&failure)).unwrap();
        let broken = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: "bad-output-with-real-failure".into(),
                    name: "shell.exec".into(),
                    input: json!({}),
                },
            )
            .await
            .unwrap()
            .value;
        let broken_result = json!({
            "raw_output":"private-corrupt-output",
            "failure":failure,
        });
        broken
            .complete(
                RequestId::new(),
                ToolResult {
                    phase: ToolPhase::Failed,
                    value: broken_result.clone(),
                },
            )
            .await
            .unwrap();
        let stored = reader.tool(session, broken.id()).await.unwrap();
        let entry = reader.entry(session, stored.entry_id).await.unwrap();
        assert!(project_kernel_entry(reader, foreign, &entry).await.is_err());
        let projected = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(projected.part_id, entry.id.get());
        assert_eq!(projected.kind, "error");
        let public: agena_api::part::ErrorPartResource =
            serde_json::from_value(projected.content.clone()).unwrap();
        let mut expected_problem = agena_failure::UserProblem::from(&failure);
        let message = &public.problem.user.fallback;
        assert!(message.starts_with(&format!("{}\n\n", expected_problem.user.fallback)));
        assert!(message.contains("raw_output field is invalid"));
        assert!(message.contains("original record has been preserved"));
        assert_eq!(projected.content["message"], message.as_str());
        // Only public prose gains context; identity, classification, retry,
        // recovery, impact, localization key and detail key remain unchanged.
        expected_problem.user.fallback.clone_from(message);
        assert_eq!(public.problem, expected_problem);
        assert!(projected.content["problem"].get("model").is_none());
        assert!(projected.content["problem"].get("diagnostic").is_none());
        assert_eq!(projected.content["invalid_field"], "raw_output");
        assert!(
            !projected
                .content
                .to_string()
                .contains("private-corrupt-output")
        );
        assert_eq!(stored.result.as_ref(), Some(&broken_result));

        round
            .finish(RequestId::new(), Some(json!({"failure":failure})), false)
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Failed)
            .await
            .unwrap();
        let history = reader.history_window(session, None, &[], 64).await.unwrap();
        let mut parts = Vec::new();
        for entry in &history.entries {
            parts.push(project_kernel_entry(reader, session, entry).await.unwrap());
        }
        append_execution_failures(reader, session, &history.entries, &mut parts)
            .await
            .unwrap();
        let errors = parts
            .iter()
            .filter(|part| part.kind == "error")
            .collect::<Vec<_>>();
        assert_eq!(
            errors.len(),
            2,
            "projection errors must not suppress the real round failure"
        );
        assert!(
            errors
                .iter()
                .any(|part| part.content["projection_error"] == true)
        );
        assert!(errors.iter().any(|part| {
            part.content.get("projection_error").is_none() && part.content["problem"] == problem
        }));
        assert_eq!(
            parts.iter().filter(|part| part.kind == "tool_call").count(),
            7
        );
    }

    #[tokio::test]
    async fn failed_run_without_a_reply_anchor_projects_a_standalone_error_part() {
        use agena_failure::{
            Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
            RecoveryDirective, RetryDirective, UserPresentation,
        };
        use agena_storage::kernel::ExecutionPhase;

        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/failed-run-without-reply-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Summarize the attached notes".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        // The provider rejects the very first request, so this run commits no
        // assistant entry at all: the user input keeps no reply anchor.
        let failure = Failure::new(
            FailureCode::new("provider.request_failed"),
            FailureCategory::DependencyUnavailable,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::ChooseAlternative,
            FailureImpact::RequestRejected,
            UserPresentation::new(
                "provider.request_failed",
                "The provider rejected the request.",
            ),
        );
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        round
            .finish(
                RequestId::new(),
                Some(json!({ "failure": failure.clone() })),
                false,
            )
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Failed)
            .await
            .unwrap();

        let reader = &runtime.ports.reader;
        let history = reader.history_window(session, None, &[], 64).await.unwrap();
        let mut parts = Vec::new();
        for entry in &history.entries {
            parts.push(project_kernel_entry(reader, session, entry).await.unwrap());
        }
        append_execution_failures(reader, session, &history.entries, &mut parts)
            .await
            .unwrap();

        let errors = parts
            .iter()
            .filter(|part| part.kind == "error")
            .collect::<Vec<_>>();
        assert_eq!(
            errors.len(),
            1,
            "a failed run that produced no reply must still explain itself"
        );
        let error = errors[0];
        let expected = serde_json::to_value(agena_failure::UserProblem::from(&failure)).unwrap();
        assert_eq!(error.content["problem"], expected);
        // Clients attach content to a run by `run_id == marker.part_id`. With
        // no durable reply entry the synthetic error is its own boundary, or
        // the transcript shows a failed session with nothing in it.
        assert!(error.message_boundary);
        assert_eq!(error.run_id, Some(error.part_id));
        assert_eq!(error.state, "failed");
        assert_eq!(error.run_state.as_deref(), Some("failed"));
        assert!(
            parts
                .iter()
                .any(|part| part.message_boundary && part.run_state.as_deref() == Some("failed")),
            "the failure marker must reach the message list"
        );
    }

    #[tokio::test]
    async fn failed_run_with_committed_content_keeps_one_error_in_its_fork() {
        use agena_failure::{
            Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
            RecoveryDirective, RetryDirective, UserPresentation,
        };
        use agena_storage::kernel::ExecutionPhase;

        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/failed-run-with-content-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Explain the failure".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let reply = round
            .begin_text(RequestId::new(), false)
            .await
            .unwrap()
            .value;
        reply.append("Partial answer").await.unwrap();
        reply.finish(RequestId::new()).await.unwrap();
        let reply = reply.entry_id();
        let failure = Failure::new(
            FailureCode::new("provider.request_failed"),
            FailureCategory::DependencyUnavailable,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::ChooseAlternative,
            FailureImpact::RequestRejected,
            UserPresentation::new(
                "provider.request_failed",
                "The provider rejected the request.",
            ),
        );
        round
            .finish(RequestId::new(), Some(json!({ "failure": failure })), false)
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Failed)
            .await
            .unwrap();

        let fork = runtime
            .ports
            .sessions
            .fork(RequestId::new(), session, reply)
            .await
            .unwrap()
            .value
            .id;
        runtime
            .ports
            .sessions
            .delete(RequestId::new(), session)
            .await
            .unwrap();
        let reader = &runtime.ports.reader;
        let history = reader.history_window(fork, None, &[], 64).await.unwrap();
        let mut parts = Vec::new();
        for entry in &history.entries {
            parts.push(project_kernel_entry(reader, fork, entry).await.unwrap());
        }
        append_execution_failures(reader, fork, &history.entries, &mut parts)
            .await
            .unwrap();
        let errors = parts
            .iter()
            .filter(|part| part.kind == "error")
            .collect::<Vec<_>>();
        assert_eq!(
            errors.len(),
            1,
            "a run that committed a reply must not gain a second, duplicate error"
        );
        // The committed reply keeps its own boundary; the error joins it.
        assert!(!errors[0].message_boundary);
        assert_eq!(errors[0].run_id, Some(reply.get()));
        assert_eq!(
            errors[0].content["problem"]["code"],
            "provider.request_failed"
        );
        assert_eq!(errors[0].origin_session_id, session.get());
        assert!(
            parts
                .iter()
                .any(|part| part.message_boundary && part.run_state.as_deref() == Some("failed"))
        );
    }

    #[tokio::test]
    async fn failed_resume_projects_only_its_durable_failure_even_across_pages() {
        use agena_failure::{
            Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
            RecoveryDirective, RetryDirective, UserPresentation, notice::failure_notice_text,
        };
        use agena_storage::kernel::ExecutionPhase;

        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let ports = &runtime.ports;
        let workspace = runtime
            .workspaces
            .ensure_id("/failed-resume-tests")
            .await
            .unwrap();
        let session = ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Run the tests".into(),
                }]),
            )
            .await
            .unwrap()
            .value;
        let attempt = ports
            .executor
            .claim_next(RequestId::new(), session, execution.id)
            .await
            .unwrap()
            .value;
        let failure = |code: &'static str, message| {
            Failure::new(
                FailureCode::new(code),
                FailureCategory::DependencyUnavailable,
                FailureResponsibility::System,
                RetryDirective::Backoff,
                RecoveryDirective::Retry,
                FailureImpact::RequestRejected,
                UserPresentation::new(code, message),
            )
        };
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let reply = round
            .begin_text(RequestId::new(), false)
            .await
            .unwrap()
            .value;
        reply.append("Checking the tests").await.unwrap();
        reply.finish(RequestId::new()).await.unwrap();
        round
            .finish(
                RequestId::new(),
                Some(
                    json!({"failure": failure("provider.request_failed", "Provider unavailable.")}),
                ),
                false,
            )
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Failed)
            .await
            .unwrap();

        let delivery = ports
            .executor
            .deliver(
                RequestId::new(),
                session,
                "process:completion".into(),
                json!({"wake": true}),
            )
            .await
            .unwrap()
            .value;
        let resumed = ports
            .executor
            .resume_delivery(
                RequestId::new(),
                session,
                delivery.id,
                execution.message_id,
                "Command completed".into(),
            )
            .await
            .unwrap()
            .value;
        assert_eq!(resumed.id, execution.id);
        let attempt = ports
            .executor
            .claim_next(RequestId::new(), session, execution.id)
            .await
            .unwrap()
            .value;
        let notice = attempt
            .notice(RequestId::new(), "A second delivery arrived".into())
            .await
            .unwrap()
            .value;
        let actual_failure = failure("database.busy", "Database busy. Try again shortly.");
        let failure_entry = attempt
            .notice(
                RequestId::new(),
                failure_notice_text(&actual_failure).unwrap(),
            )
            .await
            .unwrap()
            .value;
        attempt
            .finish(RequestId::new(), ExecutionPhase::Failed)
            .await
            .unwrap();

        let reader = &ports.reader;
        let page = reader.message_history(session, None, 8, 16).await.unwrap();
        let mut parts = Vec::new();
        for entry in &page.entries {
            parts.push(project_kernel_entry(reader, session, entry).await.unwrap());
        }
        append_execution_failures(reader, session, &page.entries, &mut parts)
            .await
            .unwrap();
        let errors: Vec<_> = parts.iter().filter(|part| part.kind == "error").collect();
        assert_eq!(errors.len(), 2);
        assert!(
            errors
                .iter()
                .any(|part| part.content["problem"]["code"] == "provider.request_failed")
        );
        let stored = errors
            .iter()
            .find(|part| part.part_id == failure_entry.get())
            .unwrap();
        assert_eq!(stored.content["problem"]["id"], json!(actual_failure.id));

        let page = reader
            .history_window(session, None, &[notice.get()], 16)
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        let mut parts = vec![
            project_kernel_entry(reader, session, &page.entries[0])
                .await
                .unwrap(),
        ];
        append_execution_failures(reader, session, &page.entries, &mut parts)
            .await
            .unwrap();
        assert_eq!(parts.len(), 1);
        assert_ne!(parts[0].kind, "error");
    }

    #[tokio::test]
    async fn hook_notice_projects_as_a_structured_hook_part() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/hook-notice-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Run the plan".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let hook = HookContent {
            hook: "agent.stop".into(),
            plugin_id: Some("agena.plan".into()),
            summary: "agent.stop hook blocked stop".into(),
            detail: Some("workflow plan autorun".into()),
            message: Some("Continue the active approved plan.".into()),
            ..Default::default()
        };
        let entry_id = attempt
            .notice(RequestId::new(), hook_notice_text(&hook).unwrap())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let entry = reader.entry(session, entry_id).await.unwrap();
        let part = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(part.kind, "hook");
        assert_eq!(part.summary.as_deref(), Some(hook.summary.as_str()));
        let mut expected = hook.clone();
        expected
            .extra
            .insert("execution_id".into(), json!(entry.execution_id));
        expected
            .extra
            .insert("execution_phase".into(), json!(entry.execution_phase));
        expected
            .extra
            .insert("generation".into(), json!(entry.generation));
        assert_eq!(HookContent::try_from(&part.content).unwrap(), expected);
    }

    #[tokio::test]
    async fn standalone_acp_compaction_and_notice_entries_become_run_boundaries() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/acp-standalone-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "ACP".into(),
                Default::default(),
            )
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "/agent:compact".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let compaction = agena_runtime_contracts::part_content::CompactionContent {
            summary: Some("Compacted summary.".into()),
            outcome: Some("compacted".into()),
            checkpoint: Some(json!({
                "before_tokens": 24000,
                "after_tokens": 5200,
            })),
            ..Default::default()
        };
        let compaction_entry_id = attempt
            .notice(
                RequestId::new(),
                agena_runtime_contracts::part_content::compaction_notice_text(&compaction).unwrap(),
            )
            .await
            .unwrap()
            .value;
        let error_notice_id = attempt
            .notice(
                RequestId::new(),
                serde_json::to_string(&agena_runtime_contracts::NoticePart {
                    kind: "external_agent_error".into(),
                    summary: "Antigravity command failed".into(),
                    detail: Some("Detailed diagnostics".into()),
                    title: Some("Antigravity".into()),
                })
                .unwrap(),
            )
            .await
            .unwrap()
            .value;
        attempt
            .finish(
                RequestId::new(),
                agena_domain::session_kernel::ExecutionPhase::Succeeded,
            )
            .await
            .unwrap();

        let reader = &runtime.ports.reader;
        let compaction_entry = reader.entry(session, compaction_entry_id).await.unwrap();
        let compaction_part = project_kernel_entry(reader, session, &compaction_entry)
            .await
            .unwrap();
        assert_eq!(compaction_part.kind, "compaction");
        assert_eq!(compaction_part.visibility, "user");
        assert_eq!(compaction_part.state, "completed");
        assert!(compaction_part.message_boundary);
        assert_eq!(compaction_part.run_id, Some(compaction_entry_id.get()));
        assert_eq!(compaction_part.run_state.as_deref(), Some("completed"));
        assert_eq!(
            compaction_part.summary.as_deref(),
            Some("Compacted summary.")
        );
        assert_eq!(compaction_part.content["outcome"], json!("compacted"));
        assert_eq!(compaction_part.content["run_kind"], json!("compaction"));
        assert_eq!(
            compaction_part.content["checkpoint"]["before_tokens"],
            json!(24000)
        );
        assert_eq!(
            compaction_part.content["checkpoint"]["after_tokens"],
            json!(5200)
        );

        let error_entry = reader.entry(session, error_notice_id).await.unwrap();
        let error_part = project_kernel_entry(reader, session, &error_entry)
            .await
            .unwrap();
        assert_eq!(error_part.kind, "notice");
        assert_eq!(error_part.state, "failed");
        assert!(error_part.message_boundary);
        assert_eq!(error_part.run_id, Some(error_notice_id.get()));
        assert_eq!(error_part.run_state.as_deref(), Some("failed"));
        assert_eq!(error_part.content["kind"], json!("external_agent_error"));
    }

    #[tokio::test]
    async fn system_notification_projects_as_a_structured_part() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/system-notification-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Run a command".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let notification = SystemNotificationContent {
            operation_id: "proc_1".into(),
            operation_kind: "shell".into(),
            status: "completed".into(),
            summary: "Command finished".into(),
            body: "exit code 0".into(),
            event_seq: Some(3),
            ..Default::default()
        };
        let entry_id = attempt
            .notice(
                RequestId::new(),
                system_notification_notice_text(&notification).unwrap(),
            )
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let entry = reader.entry(session, entry_id).await.unwrap();
        let part = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(part.kind, "system_notification");
        assert_eq!(part.summary.as_deref(), Some("Command finished"));
        let mut expected = notification.clone();
        expected
            .extra
            .insert("execution_id".into(), json!(entry.execution_id));
        expected
            .extra
            .insert("execution_phase".into(), json!(entry.execution_phase));
        expected
            .extra
            .insert("generation".into(), json!(entry.generation));
        assert_eq!(
            SystemNotificationContent::try_from(&part.content).unwrap(),
            expected
        );

        let body = "Message from worker (91):\nFound the files.\nFull details.";
        let agent_message = SystemNotificationContent::agent_message("91".into(), "worker", body);
        for text in [
            system_notification_notice_text(&agent_message).unwrap(),
            body.into(),
        ] {
            let entry_id = attempt.notice(RequestId::new(), text).await.unwrap().value;
            let entry = reader.entry(session, entry_id).await.unwrap();
            let part = project_kernel_entry(reader, session, &entry).await.unwrap();
            assert_eq!(part.kind, "system_notification");
            assert_eq!(part.summary.as_deref(), Some("Found the files."));
            assert_eq!(part.content["operation_kind"], "agent_message");
            assert_eq!(part.content["operation_id"], "91");
            assert_eq!(part.content["sender_name"], "worker");
            assert_eq!(part.content["body"], body);
            assert_eq!(part.content["detail"], "Found the files.\nFull details.");
        }
    }

    #[tokio::test]
    async fn serialized_notice_part_projects_as_notice_instead_of_text() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/notice-part-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Reach the turn limit".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let notice = agena_runtime_contracts::NoticePart {
            kind: "max_turns_exhausted".into(),
            summary: "Turn limit reached".into(),
            detail: Some("Send another message to continue.".into()),
            title: Some("Turn limit".into()),
        };
        let entry_id = attempt
            .notice(RequestId::new(), serde_json::to_string(&notice).unwrap())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let entry = reader.entry(session, entry_id).await.unwrap();
        let part = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(part.kind, "notice");
        assert_eq!(part.summary.as_deref(), Some("Turn limit reached"));
        let content = NoticeContent::try_from(&part.content).unwrap();
        assert_eq!(content.kind, notice.kind);
        assert_eq!(content.detail, notice.detail);
        assert_eq!(content.title, notice.title);
    }

    #[tokio::test]
    async fn malformed_structured_notice_never_exposes_its_marker() {
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/malformed-notice-projection-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(RequestId::new(), workspace, "A".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = runtime
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Malformed notice".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = runtime
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let marker = format!(
            "{}{{",
            agena_runtime_contracts::part_content::SYSTEM_NOTIFICATION_NOTICE_PREFIX
        );
        let entry_id = attempt
            .notice(RequestId::new(), marker.clone())
            .await
            .unwrap()
            .value;
        let reader = &runtime.ports.reader;
        let entry = reader.entry(session, entry_id).await.unwrap();
        let part = project_kernel_entry(reader, session, &entry).await.unwrap();
        assert_eq!(part.kind, "text");
        assert_eq!(
            part.content["text"],
            "Background notification could not be decoded."
        );
        assert!(!part.content.to_string().contains(&marker));
    }

    #[tokio::test]
    async fn user_identity_survives_storage_and_public_transcript_projection() {
        use agena_domain::{ChannelRole, ConversationKind, MessageAuthor, MessageOrigin, Platform};
        let runtime = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let workspace = runtime
            .workspaces
            .ensure_id("/message-identity-tests")
            .await
            .unwrap();
        let session = runtime
            .ports
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "Identity".into(),
                Default::default(),
            )
            .await
            .unwrap()
            .value
            .id;
        let author =
            MessageAuthor::channel_member("77", ChannelRole::Member, Some("Ann Lee".into()));
        let origin = MessageOrigin {
            platform: Platform::chat("telegram", "agena_bot"),
            conversation: "-100".into(),
            kind: ConversationKind::Group,
            thread: Some("42".into()),
        };
        for named in [true, false] {
            let execution = runtime
                .ports
                .sessions
                .send_with_blobs_as(
                    RequestId::new(),
                    session,
                    ComposerDocument(vec![ComposerNode::Text {
                        text: "hello".into(),
                    }]),
                    &[],
                    named.then(|| author.clone()),
                    named.then(|| origin.clone()),
                )
                .await
                .unwrap()
                .value;
            let entry = runtime
                .ports
                .reader
                .entry(session, execution.message_id)
                .await
                .unwrap();
            let part = project_kernel_entry(&runtime.ports.reader, session, &entry)
                .await
                .unwrap();
            assert_eq!(part.author.as_deref(), named.then_some(&author));
            assert_eq!(part.origin.as_deref(), named.then_some(&origin));
            assert_eq!(part.content["text"], "hello");
            assert_eq!(part.role, "user");
            let json = serde_json::to_value(&part).unwrap();
            if named {
                assert_eq!(json["author"]["display_name"], "Ann Lee");
                assert_eq!(json["author"]["id"], "77");
            } else {
                assert!(json.get("author").is_none());
                assert!(json.get("origin").is_none());
            }
        }
    }
}
