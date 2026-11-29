use sea_orm::sqlx::{self, Row, SqliteConnection, SqlitePool, sqlite::SqliteRow};

use super::*;

// Covering metadata index avoids reading cold JSON overflow pages merely to
// select a bounded byte window. body_bytes is a generated, stored derivative.
pub(super) const HISTORY_PREFLIGHT_SQL: &str = "SELECT m.entry_id,m.ordinal,e.body_bytes FROM agena_segment_entries m JOIN agena_entries e INDEXED BY idx_agena_entry_preflight ON e.id=m.entry_id WHERE m.segment_id=? AND m.ordinal>=? AND m.ordinal<? ORDER BY m.ordinal DESC LIMIT ?";
pub(super) const PENDING_INTERACTIONS_PREFLIGHT_SQL: &str = "SELECT id,request_bytes FROM agena_interactions INDEXED BY idx_agena_interaction_pending_session WHERE session_id=? AND decision_json IS NULL AND id>? ORDER BY id LIMIT ?";
pub(super) const ENTRY_COLUMNS: &str = "e.*,
    EXISTS(SELECT 1 FROM agena_attempts a WHERE a.execution_id=e.execution_id AND a.started_at_ms IS NOT NULL) AS execution_started,
    CASE WHEN e.kind='user' THEN (SELECT current_generation FROM agena_executions WHERE id=e.execution_id)
         ELSE e.generation END AS execution_generation,
    (SELECT a.response_entry_id FROM agena_attempts a WHERE a.execution_id=e.execution_id AND a.generation=e.generation) AS response_entry_id,
    (SELECT a.phase FROM agena_attempts a WHERE a.execution_id=e.execution_id AND a.generation=
        CASE WHEN e.kind='user' THEN (SELECT current_generation FROM agena_executions WHERE id=e.execution_id)
             ELSE e.generation END) AS execution_phase,
    (SELECT c.capture_state FROM agena_content_streams c WHERE c.id=e.content_id) AS content_state,
    CASE WHEN e.kind='text' THEN (SELECT c.id FROM agena_content_streams c WHERE c.entry_id=e.id AND c.ordinal=1 AND c.kind='text' AND c.id!=e.content_id LIMIT 1) END AS display_id,
    (SELECT c.kind FROM agena_content_streams c WHERE c.id=e.content_id) AS content_kind,
    (SELECT r.phase FROM agena_rounds r JOIN agena_compaction_rounds cr ON cr.round_id=r.id WHERE r.id=e.round_id) AS compaction_phase,
    EXISTS(SELECT 1 FROM agena_entries checkpoint WHERE checkpoint.round_id=e.round_id AND checkpoint.kind='compaction') AS compaction_committed";
static HISTORY_ENTRY_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT {ENTRY_COLUMNS} FROM agena_entries e WHERE e.id IN (SELECT value FROM json_each(?))"
    )
});
static ENTRY_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT {ENTRY_COLUMNS} FROM agena_entries e WHERE e.id=? AND EXISTS(
            SELECT 1 FROM agena_segment_entries m JOIN agena_session_segments s ON s.segment_id=m.segment_id
            JOIN agena_sessions owner ON owner.id=s.session_id
            WHERE m.entry_id=e.id AND s.session_id=? AND owner.deleted_at_ms IS NULL
              AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
        )"
    )
});

pub(super) const SUMMARY_FIELDS: &str = "s.id,s.workspace_id,s.title,s.favorite,s.pinned,
    s.metadata_version,s.membership_generation,s.created_at_ms,s.updated_at_ms,s.parent_session_id,
    COALESCE(s.root_session_id,s.id) AS root_session_id,s.depth,s.relation_kind,s.agent_name,
    s.agent_status,s.owner_bot_id,s.owner_surface,t.child_session_count,t.processing_state,
    json_extract(s.configuration_json,'$.external_agent') AS external_agent,
    t.entry_count,t.user_message_count,t.queued_executions,t.running_executions,t.last_message_at_ms";
static SUMMARY_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT {SUMMARY_FIELDS} FROM agena_sessions s
             JOIN agena_session_statistics t ON t.session_id=s.id
             WHERE s.id=? AND s.deleted_at_ms IS NULL"
    )
});

pub(super) fn summaries_sql(before: bool) -> String {
    // CROSS JOIN fixes the indexed workspace window as the driving table.
    // Each statistics lookup is a single row; LIMIT never follows a scan of
    // every session's entries/attempts or a full-workspace sort.
    let boundary = if before {
        " AND (s.updated_at_ms,s.id)<(?,?)"
    } else {
        ""
    };
    format!(
        "SELECT {SUMMARY_FIELDS} FROM agena_sessions s INDEXED BY idx_agena_sessions_workspace
         CROSS JOIN agena_session_statistics t ON t.session_id=s.id
         WHERE s.workspace_id=? AND s.deleted_at_ms IS NULL{boundary}
         ORDER BY s.updated_at_ms DESC,s.id DESC LIMIT ?"
    )
}

pub(super) async fn latest_user_entry(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<Option<(i64, i64)>> {
    sqlx::query_as(
        "SELECT e.id,e.revision FROM agena_session_segments s
         CROSS JOIN agena_segment_entries m ON m.segment_id=s.segment_id
           AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
         CROSS JOIN agena_entries e ON e.id=m.entry_id
         WHERE s.session_id=? AND s.user_message_count>0 AND e.kind='user'
         ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1",
    )
    .bind(session.get())
    .fetch_optional(connection)
    .await
    .map_err(sql_error)
}

pub(super) async fn summaries(
    pool: &SqlitePool,
    workspace_id: i64,
    before: Option<SessionSummaryCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<SessionSummaryPage> {
    if workspace_id <= 0 {
        return Err(invalid("invalid workspace"));
    }
    if before.is_some_and(|cursor| cursor.workspace_id != Some(workspace_id)) {
        return Err(KernelError::Ownership);
    }
    let limit = limit.clamp(1, 200);
    let sql = summaries_sql(before.is_some());
    let mut query = sqlx::query(&sql).bind(workspace_id);
    if let Some(before) = before {
        query = query.bind(before.updated_at_ms).bind(before.id.get());
    }
    metrics::add(&diagnostics.0.summary_queries, 1);
    let mut rows = query
        .bind((limit + 1) as i64)
        .fetch_all(pool)
        .await
        .map_err(sql_error)?;
    metrics::add(&diagnostics.0.summary_rows, rows.len());
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let sessions = rows.iter().map(summary_row).collect::<Result<Vec<_>>>()?;
    let next = has_more
        .then(|| {
            sessions.last().map(|last| SessionSummaryCursor {
                workspace_id: Some(workspace_id),
                updated_at_ms: last.updated_at_ms,
                id: last.id,
            })
        })
        .flatten();
    Ok(SessionSummaryPage {
        total: None,
        workspace_id: Some(workspace_id),
        sessions,
        next,
        has_more,
    })
}

pub(super) async fn summary(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<SessionSummaryView> {
    let row = sqlx::query(&SUMMARY_SQL)
        .bind(session.get())
        .fetch_optional(connection)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| KernelError::NotFound("session".into()))?;
    summary_row(&row)
}

pub(super) fn summary_row(row: &SqliteRow) -> Result<SessionSummaryView> {
    let count = |name| -> Result<u64> {
        u64::try_from(row.try_get::<i64, _>(name).map_err(storage)?).map_err(storage)
    };
    Ok(SessionSummaryView {
        parent_session_id: row
            .try_get::<Option<i64>, _>("parent_session_id")
            .map_err(storage)?
            .map(SessionId::try_from)
            .transpose()
            .map_err(storage)?,
        root_session_id: SessionId::try_from(
            row.try_get::<i64, _>("root_session_id").map_err(storage)?,
        )
        .map_err(storage)?,
        depth: row.try_get::<i64, _>("depth").map_err(storage)? as u32,
        relation_kind: agena_domain::SessionRelationKind::parse(
            row.try_get("relation_kind").map_err(storage)?,
        )
        .ok_or_else(|| storage("invalid session relation"))?,
        agent_name: row.try_get("agent_name").map_err(storage)?,
        agent_status: row
            .try_get::<Option<&str>, _>("agent_status")
            .map_err(storage)?
            .map(|status| {
                agena_domain::AgentStatus::parse(status)
                    .ok_or_else(|| storage("invalid task status"))
            })
            .transpose()?,
        child_session_count: count("child_session_count")?,
        state: agena_domain::SessionStateKind::parse(
            row.try_get("processing_state").map_err(storage)?,
        )
        .ok_or_else(|| storage("invalid session state"))?,
        id: SessionId::try_from(row.try_get::<i64, _>("id").map_err(storage)?).map_err(storage)?,
        workspace_id: row.try_get("workspace_id").map_err(storage)?,
        title: row.try_get("title").map_err(storage)?,
        external_agent: row
            .try_get::<Option<&str>, _>("external_agent")
            .map_err(storage)?
            .map(str::parse)
            .transpose()
            .map_err(storage)?,
        owner_bot_id: row.try_get("owner_bot_id").map_err(storage)?,
        owner_surface: row.try_get("owner_surface").map_err(storage)?,
        favorite: row.try_get("favorite").map_err(storage)?,
        pinned: row.try_get("pinned").map_err(storage)?,
        metadata_version: MetadataVersion::try_from(
            row.try_get::<i64, _>("metadata_version").map_err(storage)?,
        )
        .map_err(storage)?,
        membership_generation: MembershipGeneration::try_from(
            row.try_get::<i64, _>("membership_generation")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        entry_count: count("entry_count")?,
        user_message_count: count("user_message_count")?,
        queued_executions: count("queued_executions")?,
        running_executions: count("running_executions")?,
        last_message_at_ms: row.try_get("last_message_at_ms").map_err(storage)?,
        created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
        updated_at_ms: row.try_get("updated_at_ms").map_err(storage)?,
    })
}

pub(super) async fn metadata(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<SessionMetadata> {
    let row = sqlx::query("SELECT id,workspace_id,title,favorite,pinned,selection_json,metadata_version,membership_generation FROM agena_sessions WHERE id=? AND deleted_at_ms IS NULL")
        .bind(session.get()).fetch_optional(connection).await.map_err(sql_error)?
        .ok_or_else(|| KernelError::NotFound("session".into()))?;
    Ok(SessionMetadata {
        id: session,
        workspace_id: row.try_get("workspace_id").map_err(storage)?,
        title: row.try_get("title").map_err(storage)?,
        favorite: row.try_get("favorite").map_err(storage)?,
        pinned: row.try_get("pinned").map_err(storage)?,
        selection: row
            .try_get::<Option<String>, _>("selection_json")
            .map_err(storage)?
            .as_deref()
            .map(decode)
            .transpose()?,
        metadata_version: MetadataVersion::try_from(
            row.try_get::<i64, _>("metadata_version").map_err(storage)?,
        )
        .map_err(storage)?,
        membership_generation: MembershipGeneration::try_from(
            row.try_get::<i64, _>("membership_generation")
                .map_err(storage)?,
        )
        .map_err(storage)?,
    })
}

pub(super) async fn execution_visible(
    connection: &mut SqliteConnection,
    session: SessionId,
    id: ExecutionId,
) -> Result<ExecutionView> {
    let origin:Option<i64>=sqlx::query_scalar("SELECT x.session_id FROM agena_executions x WHERE x.id=? AND EXISTS(SELECT 1 FROM agena_segment_entries m JOIN agena_session_segments s ON s.segment_id=m.segment_id JOIN agena_sessions owner ON owner.id=s.session_id WHERE m.entry_id=x.message_id AND s.session_id=? AND owner.deleted_at_ms IS NULL AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal)").bind(id.to_string()).bind(session.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?;
    let origin = SessionId::try_from(origin.ok_or(KernelError::Ownership)?).map_err(storage)?;
    // A tombstoned origin remains readable through a surviving branch.
    let row = sqlx::query(
        "SELECT x.message_id,x.current_generation,a.phase,
           CASE WHEN e.kind='notice' AND json_extract(e.body_json,'$.kind')='plugin_command'
                THEN 'plugin_command' ELSE COALESCE(p.purpose,'message') END AS purpose
         FROM agena_executions x JOIN agena_attempts a ON a.execution_id=x.id AND a.generation=x.current_generation
         JOIN agena_entries e ON e.id=x.message_id
         LEFT JOIN agena_execution_purposes p ON p.execution_id=x.id WHERE x.id=?",
    ).bind(id.to_string()).fetch_one(&mut *connection).await.map_err(sql_error)?;
    let mut view = ExecutionView {
        id,
        session_id: origin,
        message_id: EntryId::try_from(row.try_get::<i64, _>("message_id").map_err(storage)?)
            .map_err(storage)?,
        generation: AttemptGeneration::try_from(
            row.try_get::<i64, _>("current_generation")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        phase: decode(&encode(row.try_get::<&str, _>("phase").map_err(storage)?)?)?,
        purpose: decode(&encode(
            row.try_get::<&str, _>("purpose").map_err(storage)?,
        )?)?,
    };
    if let Some(facts) = branches::entry_facts(connection, session, view.message_id).await? {
        facts.apply_execution(&mut view);
    }
    Ok(view)
}

pub(super) async fn execution_attempt(
    connection: &mut SqliteConnection,
    session: SessionId,
    execution: ExecutionId,
    generation: AttemptGeneration,
) -> Result<ExecutionAttemptView> {
    // One indexed read binds historical phase/ownership to the current
    // generation. Branch transcript visibility is not execution ownership.
    let row = sqlx::query(
        "SELECT e.message_id,e.current_generation,a.phase,a.owner_epoch FROM agena_executions e JOIN agena_attempts a ON a.execution_id=e.id JOIN agena_sessions s ON s.id=e.session_id WHERE e.id=? AND e.session_id=? AND a.generation=? AND s.deleted_at_ms IS NULL",
    )
    .bind(execution.to_string())
    .bind(session.get())
    .bind(generation.get())
    .fetch_optional(connection)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| KernelError::NotFound("execution attempt".into()))?;
    let phase: String = row.try_get("phase").map_err(storage)?;
    Ok(ExecutionAttemptView {
        session_id: session,
        execution_id: execution,
        message_id: EntryId::try_from(row.try_get::<i64, _>("message_id").map_err(storage)?)
            .map_err(storage)?,
        generation,
        current_generation: AttemptGeneration::try_from(
            row.try_get::<i64, _>("current_generation")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        phase: decode(&serde_json::to_string(&phase).map_err(storage)?)?,
        owner_epoch: row
            .try_get::<Option<String>, _>("owner_epoch")
            .map_err(storage)?
            .map(|epoch| epoch.parse().map_err(storage))
            .transpose()?,
    })
}

pub(super) async fn execution(
    connection: &mut SqliteConnection,
    session: SessionId,
    execution: ExecutionId,
) -> Result<(ExecutionView, Option<KernelEpoch>)> {
    let row = sqlx::query(
        "SELECT x.message_id,x.current_generation,a.phase,a.owner_epoch,
           CASE WHEN e.kind='notice' AND json_extract(e.body_json,'$.kind')='plugin_command'
                THEN 'plugin_command' ELSE COALESCE(p.purpose,'message') END AS purpose
         FROM agena_executions x JOIN agena_attempts a ON a.execution_id=x.id AND a.generation=x.current_generation
         JOIN agena_sessions s ON s.id=x.session_id JOIN agena_entries e ON e.id=x.message_id
         LEFT JOIN agena_execution_purposes p ON p.execution_id=x.id
         WHERE x.id=? AND x.session_id=? AND s.deleted_at_ms IS NULL",
    )
        .bind(execution.to_string()).bind(session.get()).fetch_optional(connection).await.map_err(sql_error)?
        .ok_or(KernelError::Ownership)?;
    let phase: String = row.try_get("phase").map_err(storage)?;
    let phase: ExecutionPhase = decode(&serde_json::to_string(&phase).map_err(storage)?)?;
    let epoch = row
        .try_get::<Option<String>, _>("owner_epoch")
        .map_err(storage)?
        .map(|epoch| epoch.parse().map_err(storage))
        .transpose()?;
    Ok((
        ExecutionView {
            id: execution,
            session_id: session,
            message_id: EntryId::try_from(row.try_get::<i64, _>("message_id").map_err(storage)?)
                .map_err(storage)?,
            generation: AttemptGeneration::try_from(
                row.try_get::<i64, _>("current_generation")
                    .map_err(storage)?,
            )
            .map_err(storage)?,
            phase,
            purpose: decode(&encode(
                row.try_get::<&str, _>("purpose").map_err(storage)?,
            )?)?,
        },
        epoch,
    ))
}

pub(super) fn entry_row(row: &SqliteRow) -> Result<EntryView> {
    let id = EntryId::try_from(row.try_get::<i64, _>("id").map_err(storage)?).map_err(storage)?;
    let body: Option<&str> = row.try_get("body_json").map_err(storage)?;
    let kind: String = row.try_get("kind").map_err(storage)?;
    let payload = match kind.as_str() {
        "user" => {
            let body =
                decode_user_body(body.ok_or_else(|| storage("user entry has no document"))?)?;
            EntryPayload::User {
                document: body.document,
                author: body.author,
                origin: body.origin,
                model_context: body.model_context,
            }
        }
        "text" | "reasoning" => {
            let content_id: agena_domain::ContentId = row
                .try_get::<String, _>("content_id")
                .map_err(storage)?
                .parse()
                .map_err(storage)?;
            if kind == "text" {
                EntryPayload::Text {
                    content_id,
                    display_id: row
                        .try_get::<Option<&str>, _>("display_id")
                        .unwrap_or(None)
                        .map(str::parse)
                        .transpose()
                        .map_err(storage)?,
                }
            } else {
                EntryPayload::Reasoning { content_id }
            }
        }
        "tool" => EntryPayload::Tool {
            tool_id: ToolId::try_from(row.try_get::<i64, _>("tool_id").map_err(storage)?)
                .map_err(storage)?,
        },
        "interaction" => EntryPayload::Interaction {
            interaction_id: InteractionId::try_from(
                row.try_get::<i64, _>("interaction_id").map_err(storage)?,
            )
            .map_err(storage)?,
        },
        "notice" => {
            let body = body.ok_or_else(|| storage("notice entry has no body"))?;
            if body.trim_start().starts_with('"') {
                EntryPayload::Notice {
                    text: decode(body)?,
                }
            } else {
                match decode(body)? {
                    entry @ (EntryPayload::PluginPrompt(_) | EntryPayload::PluginCommand { .. }) => entry,
                    _ => return Err(storage("unknown structured notice entry")),
                }
            }
        }
        "compaction" => decode(body.ok_or_else(|| storage("compaction entry has no body"))?)?,
        _ => return Err(storage("unknown entry kind")),
    };
    Ok(EntryView {
        id,
        origin_session_id: SessionId::try_from(
            row.try_get::<i64, _>("origin_session_id")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        message_id: row
            .try_get::<Option<i64>, _>("message_id")
            .map_err(storage)?
            .map(EntryId::try_from)
            .transpose()
            .map_err(storage)?
            .unwrap_or(id),
        execution_id: row
            .try_get::<String, _>("execution_id")
            .map_err(storage)?
            .parse()
            .map_err(storage)?,
        generation: AttemptGeneration::try_from(
            row.try_get::<i64, _>("generation").map_err(storage)?,
        )
        .map_err(storage)?,
        revision: EntryRevision::try_from(row.try_get::<i64, _>("revision").map_err(storage)?)
            .map_err(storage)?,
        created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
        execution_phase: decode(&encode(
            row.try_get::<&str, _>("execution_phase").map_err(storage)?,
        )?)?,
        execution_started: row.try_get("execution_started").map_err(storage)?,
        execution_generation: AttemptGeneration::try_from(
            row.try_get::<i64, _>("execution_generation")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        response_entry_id: row
            .try_get::<Option<i64>, _>("response_entry_id")
            .unwrap_or(None)
            .map(EntryId::try_from)
            .transpose()
            .map_err(storage)?,
        content_state: row
            .try_get::<Option<&str>, _>("content_state")
            .ok()
            .flatten()
            .map(|state| decode(&encode(state)?))
            .transpose()?,
        content_kind: row
            .try_get::<Option<&str>, _>("content_kind")
            .ok()
            .flatten()
            .map(|kind| decode(&encode(kind)?))
            .transpose()?,
        compaction_phase: row
            .try_get::<Option<&str>, _>("compaction_phase")
            .ok()
            .flatten()
            .map(|phase| decode(&encode(phase)?))
            .transpose()?,
        compaction_committed: row.try_get("compaction_committed").unwrap_or(false),
        payload,
    })
}

pub(super) async fn history(
    pool: &SqlitePool,
    session: SessionId,
    before: Option<HistoryCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<HistoryPage> {
    let limit = limit.clamp(1, 200);
    let mut transaction = pool.begin().await.map_err(storage)?;
    metrics::add(&diagnostics.0.history_queries, 1);
    let metadata = metadata(&mut transaction, session).await?;
    history_views::validate(&mut transaction, session, &metadata, before).await?;
    let boundary = before
        .as_ref()
        .map_or(i64::MAX, |cursor| cursor.segment_sequence);
    // Select a bounded list of segment references first. This avoids sorting
    // or joining the complete transcript before applying a LIMIT.
    metrics::add(&diagnostics.0.history_queries, 1);
    let segments = sqlx::query("SELECT sequence,segment_id,first_ordinal,end_ordinal FROM agena_session_segments WHERE session_id=? AND sequence<=? ORDER BY sequence DESC LIMIT ?")
        .bind(session.get()).bind(boundary).bind((limit+2) as i64)
        .fetch_all(&mut *transaction).await.map_err(sql_error)?;
    let mut selected = Vec::with_capacity(limit);
    let mut next = None;
    let mut has_more = false;
    let mut bytes = 0usize;
    'segments: for segment in segments {
        let sequence: i64 = segment.try_get("sequence").map_err(storage)?;
        let mut end: i64 = segment.try_get("end_ordinal").map_err(storage)?;
        if let Some(cursor) = &before
            && cursor.segment_sequence == sequence
        {
            end = end.min(i64::from(cursor.ordinal));
        }
        // Preflight identities and lengths, not bodies. Fetching 200 large user
        // documents and enforcing the byte budget afterward materializes up to
        // 50 MiB for a nominal 1 MiB page.
        metrics::add(&diagnostics.0.history_queries, 1);
        let rows = sqlx::query(HISTORY_PREFLIGHT_SQL)
            .bind(segment.try_get::<i64, _>("segment_id").map_err(storage)?)
            .bind(
                segment
                    .try_get::<i64, _>("first_ordinal")
                    .map_err(storage)?,
            )
            .bind(end)
            .bind((limit + 1 - selected.len()) as i64)
            .fetch_all(&mut *transaction)
            .await
            .map_err(sql_error)?;
        metrics::add(&diagnostics.0.history_candidate_rows, rows.len());
        for row in rows {
            let charge = row.try_get::<i64, _>("body_bytes").map_err(storage)? as usize + 512;
            if selected.len() == limit || bytes + charge > 1024 * 1024 {
                if selected.is_empty() {
                    return Err(storage("entry exceeds the ordinary history read budget"));
                }
                has_more = true;
                break 'segments;
            }
            bytes += charge;
            next = Some(HistoryCursor {
                session,
                membership: metadata.membership_generation,
                segment_sequence: sequence,
                ordinal: row.try_get::<i64, _>("ordinal").map_err(storage)? as u32,
                anchor: Some(
                    EntryId::try_from(row.try_get::<i64, _>("entry_id").map_err(storage)?)
                        .map_err(storage)?,
                ),
            });
            selected.push(row.try_get::<i64, _>("entry_id").map_err(storage)?);
        }
    }
    let mut entries = Vec::with_capacity(selected.len());
    if !selected.is_empty() {
        metrics::add(&diagnostics.0.history_queries, 1);
        let rows = sqlx::query(&HISTORY_ENTRY_SQL)
            .bind(encode(&selected)?)
            .fetch_all(&mut *transaction)
            .await
            .map_err(sql_error)?;
        metrics::add(&diagnostics.0.history_entry_rows, rows.len());
        let mut by_id = std::collections::HashMap::with_capacity(rows.len());
        for row in rows {
            metrics::add(
                &diagnostics.0.history_entry_body_bytes,
                row.try_get::<Option<&str>, _>("body_json")
                    .map_err(storage)?
                    .map_or(0, str::len),
            );
            by_id.insert(row.try_get::<i64, _>("id").map_err(storage)?, row);
        }
        for id in selected {
            let row = by_id
                .remove(&id)
                .ok_or_else(|| storage("selected history entry disappeared inside its snapshot"))?;
            entries.push(entry_row(&row)?);
        }
    }
    branches::apply_entries(&mut transaction, session, &mut entries).await?;
    entries.reverse();
    Ok(HistoryPage {
        metadata,
        entries,
        next: if has_more { next } else { None },
        has_more,
    })
}

pub(super) async fn entry(
    pool: &SqlitePool,
    session: SessionId,
    id: EntryId,
    diagnostics: &KernelDiagnostics,
) -> Result<EntryView> {
    metrics::add(&diagnostics.0.detail_queries, 1);
    let row = sqlx::query(&ENTRY_SQL)
        .bind(id.get())
        .bind(session.get())
        .fetch_optional(pool)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| KernelError::NotFound("entry".into()))?;
    let mut entry = entry_row(&row)?;
    let mut connection = pool.acquire().await.map_err(storage)?;
    branches::apply_entries(&mut connection, session, std::slice::from_mut(&mut entry)).await?;
    Ok(entry)
}

pub(super) const ACTIVE_EXECUTIONS_SQL: &str = "SELECT e.id,e.message_id,e.current_generation,a.phase,COALESCE((SELECT p.purpose FROM agena_execution_purposes p WHERE p.execution_id=e.id),'message') AS purpose FROM agena_attempts a INDEXED BY idx_agena_attempt_active JOIN agena_executions e ON e.id=a.execution_id AND e.current_generation=a.generation WHERE a.session_id=? AND a.phase IN ('queued','running') AND a.execution_id>? ORDER BY a.execution_id LIMIT ?";

pub(super) async fn active_executions(
    pool: &SqlitePool,
    session: SessionId,
    after: Option<ActiveExecutionCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<ActiveExecutionPage> {
    if after.is_some_and(|cursor| cursor.session != session) {
        return Err(KernelError::Ownership);
    }
    let mut tx = pool.begin().await.map_err(storage)?;
    metrics::add(&diagnostics.0.activity_queries, 1);
    metadata(&mut tx, session).await?;
    active_executions_on(&mut tx, session, after, limit, diagnostics).await
}

pub(super) async fn active_executions_on(
    connection: &mut SqliteConnection,
    session: SessionId,
    after: Option<ActiveExecutionCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<ActiveExecutionPage> {
    if after.is_some_and(|cursor| cursor.session != session) {
        return Err(KernelError::Ownership);
    }
    let limit = limit.clamp(1, 200);
    metrics::add(&diagnostics.0.activity_queries, 1);
    let rows = sqlx::query(ACTIVE_EXECUTIONS_SQL)
        .bind(session.get())
        .bind(after.map_or_else(String::new, |cursor| cursor.after.to_string()))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *connection)
        .await
        .map_err(sql_error)?;
    metrics::add(&diagnostics.0.activity_rows, rows.len());
    let has_more = rows.len() > limit;
    let executions = rows
        .into_iter()
        .take(limit)
        .map(|row| {
            Ok(ExecutionView {
                id: row
                    .try_get::<String, _>("id")
                    .map_err(storage)?
                    .parse()
                    .map_err(storage)?,
                session_id: session,
                message_id: EntryId::try_from(
                    row.try_get::<i64, _>("message_id").map_err(storage)?,
                )
                .map_err(storage)?,
                generation: AttemptGeneration::try_from(
                    row.try_get::<i64, _>("current_generation")
                        .map_err(storage)?,
                )
                .map_err(storage)?,
                phase: decode(&encode(
                    &row.try_get::<String, _>("phase").map_err(storage)?,
                )?)?,
                purpose: decode(&encode(
                    row.try_get::<&str, _>("purpose").map_err(storage)?,
                )?)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let next = has_more.then(|| ActiveExecutionCursor {
        session,
        after: executions.last().expect("nonempty active page").id,
    });
    Ok(ActiveExecutionPage {
        executions,
        next,
        has_more,
    })
}

pub(super) async fn pending_interactions(
    pool: &SqlitePool,
    session: SessionId,
    after: Option<PendingInteractionCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<PendingInteractionPage> {
    if after.is_some_and(|cursor| cursor.session != session) {
        return Err(KernelError::Ownership);
    }
    let mut tx = pool.begin().await.map_err(storage)?;
    metrics::add(&diagnostics.0.activity_queries, 1);
    metadata(&mut tx, session).await?;
    pending_interactions_on(&mut tx, session, after, limit, diagnostics).await
}

pub(super) async fn pending_interactions_on(
    connection: &mut SqliteConnection,
    session: SessionId,
    after: Option<PendingInteractionCursor>,
    limit: usize,
    diagnostics: &KernelDiagnostics,
) -> Result<PendingInteractionPage> {
    if after.is_some_and(|cursor| cursor.session != session) {
        return Err(KernelError::Ownership);
    }
    let limit = limit.clamp(1, 200);
    metrics::add(&diagnostics.0.activity_queries, 1);
    let candidates = sqlx::query(PENDING_INTERACTIONS_PREFLIGHT_SQL)
        .bind(session.get())
        .bind(after.map_or(0, |cursor| cursor.after.get()))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *connection)
        .await
        .map_err(sql_error)?;
    metrics::add(&diagnostics.0.interaction_candidate_rows, candidates.len());
    let mut ids = Vec::new();
    let mut bytes = 0;
    let mut has_more = false;
    for row in candidates {
        let charge = row.try_get::<i64, _>("request_bytes").map_err(storage)? as usize + 512;
        if ids.len() == limit || bytes + charge > 1024 * 1024 {
            if ids.is_empty() {
                return Err(storage(
                    "interaction exceeds the ordinary activity read budget",
                ));
            }
            has_more = true;
            break;
        }
        bytes += charge;
        ids.push(row.try_get::<i64, _>("id").map_err(storage)?);
    }
    let mut interactions = Vec::with_capacity(ids.len());
    if !ids.is_empty() {
        metrics::add(&diagnostics.0.activity_queries, 1);
        let rows=sqlx::query("SELECT i.id,i.tool_id,i.request_json,i.decision_json,i.remember_json,i.created_at_ms AS interaction_created_at_ms,i.decided_at_ms AS interaction_decided_at_ms,e.revision FROM agena_interactions i JOIN agena_entries e ON e.interaction_id=i.id WHERE i.session_id=? AND i.decision_json IS NULL AND i.id IN (SELECT value FROM json_each(?)) ORDER BY i.id")
            .bind(session.get()).bind(encode(&ids)?).fetch_all(&mut *connection).await.map_err(sql_error)?;
        if rows.len() != ids.len() {
            return Err(storage("pending interaction identity/entry mismatch"));
        }
        metrics::add(&diagnostics.0.activity_rows, rows.len());
        for row in rows {
            metrics::add(
                &diagnostics.0.interaction_body_bytes,
                row.try_get::<&str, _>("request_json")
                    .map_err(storage)?
                    .len(),
            );
            let id = InteractionId::try_from(row.try_get::<i64, _>("id").map_err(storage)?)
                .map_err(storage)?;
            interactions.push(interaction_row(id, &row)?);
        }
    }
    let next = if has_more {
        Some(PendingInteractionCursor {
            session,
            after: interactions.last().expect("nonempty pending page").id,
        })
    } else {
        None
    };
    Ok(PendingInteractionPage {
        interactions,
        next,
        has_more,
    })
}

/// Detail queries authorize through membership, so a future inherited entry
/// can be read by a branch without becoming executable work in that branch.
pub(super) async fn tool(
    pool: &SqlitePool,
    session: SessionId,
    tool: ToolId,
    diagnostics: &KernelDiagnostics,
) -> Result<ToolView> {
    let mut transaction = pool.begin().await.map_err(storage)?;
    metrics::add(&diagnostics.0.detail_queries, 1);
    let row=sqlx::query("SELECT t.round_id,t.execution_kind,t.phase,t.call_id,t.name,t.input_json,t.result_json,t.created_at_ms,t.finished_at_ms,e.id AS entry_id,e.revision FROM agena_tool_calls t JOIN agena_entries e ON e.tool_id=t.id AND (e.kind='tool' OR (e.kind='notice' AND json_extract(e.body_json,'$.kind')='plugin_command')) WHERE t.id=? AND EXISTS(SELECT 1 FROM agena_segment_entries m JOIN agena_session_segments s ON s.segment_id=m.segment_id JOIN agena_sessions owner ON owner.id=s.session_id WHERE s.session_id=? AND owner.deleted_at_ms IS NULL AND m.entry_id=e.id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal)")
        .bind(tool.get()).bind(session.get()).fetch_optional(&mut *transaction).await.map_err(sql_error)?.ok_or_else(||KernelError::NotFound("tool".into()))?;
    let entry =
        EntryId::try_from(row.try_get::<i64, _>("entry_id").map_err(storage)?).map_err(storage)?;
    let facts = branches::entry_facts(&mut transaction, session, entry).await?;
    metrics::add(&diagnostics.0.detail_queries, 1);
    let sources = if facts.is_some() {
        sqlx::query(
            "SELECT c.id,h.head_epoch AS epoch,c.kind,c.activity_id,c.ordinal
             FROM agena_content_streams c
             CROSS JOIN agena_branch_source_heads h ON h.session_id=? AND h.source_key=c.source_key
             WHERE c.entry_id=? ORDER BY c.ordinal,c.id LIMIT 129",
        )
        .bind(session.get())
        .bind(entry.get())
    } else {
        sqlx::query(
            "SELECT id,epoch,kind,activity_id,ordinal FROM agena_content_streams
             WHERE entry_id=? ORDER BY ordinal,id LIMIT 129",
        )
        .bind(entry.get())
    }
    .fetch_all(&mut *transaction)
    .await
    .map_err(sql_error)?;
    if sources.len() > 128 {
        return Err(storage("tool source identity budget is corrupt"));
    }
    let outputs = sources
        .into_iter()
        .map(|source| {
            Ok(ContentDescriptor {
                id: source
                    .try_get::<String, _>("id")
                    .map_err(storage)?
                    .parse()
                    .map_err(storage)?,
                entry,
                epoch: source
                    .try_get::<String, _>("epoch")
                    .map_err(storage)?
                    .parse()
                    .map_err(storage)?,
                kind: decode(&encode(
                    &source.try_get::<String, _>("kind").map_err(storage)?,
                )?)?,
                ordinal: source.try_get::<i64, _>("ordinal").map_err(storage)? as u32,
                activity_id: source
                    .try_get::<Option<String>, _>("activity_id")
                    .map_err(storage)?
                    .map(|id| id.parse().map_err(storage))
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    metrics::add(&diagnostics.0.detail_queries, 1);
    let blobs = super::blobs::descriptors(&mut transaction, entry.get()).await?;
    let activities: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM agena_background_activities WHERE tool_id=? ORDER BY id LIMIT 17",
    )
    .bind(tool.get())
    .fetch_all(&mut *transaction)
    .await
    .map_err(sql_error)?;
    if activities.len() > super::activity::MAX_ACTIVITIES_PER_TOOL as usize {
        return Err(storage("tool activity identity budget is corrupt"));
    }
    let interactions: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM agena_interactions WHERE tool_id=? ORDER BY id LIMIT 129",
    )
    .bind(tool.get())
    .fetch_all(&mut *transaction)
    .await
    .map_err(sql_error)?;
    if interactions.len() > 128 {
        return Err(storage("tool interaction identity budget is corrupt"));
    }
    let mut view = ToolView {
        created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
        finished_at_ms: row.try_get("finished_at_ms").map_err(storage)?,
        entry_id: entry,
        execution_kind: decode(&encode(
            &row.try_get::<&str, _>("execution_kind").map_err(storage)?,
        )?)?,
        id: tool,
        round_id: RoundId::try_from(row.try_get::<i64, _>("round_id").map_err(storage)?)
            .map_err(storage)?,
        phase: decode(&encode(
            &row.try_get::<String, _>("phase").map_err(storage)?,
        )?)?,
        call: ToolStart {
            call_id: row.try_get("call_id").map_err(storage)?,
            name: row.try_get("name").map_err(storage)?,
            input: decode(&row.try_get::<String, _>("input_json").map_err(storage)?)?,
        },
        result: row
            .try_get::<Option<String>, _>("result_json")
            .map_err(storage)?
            .as_deref()
            .map(decode)
            .transpose()?,
        revision: EntryRevision::try_from(row.try_get::<i64, _>("revision").map_err(storage)?)
            .map_err(storage)?,
        outputs,
        interactions: interactions
            .into_iter()
            .map(InteractionId::try_from)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage)?,
        activities: activities
            .into_iter()
            .map(|id| id.parse().map_err(storage))
            .collect::<Result<_>>()?,
        blobs,
    };
    if let Some(facts) = facts {
        facts.apply_tool(&mut view);
    }
    Ok(view)
}

pub(super) async fn interaction(
    pool: &SqlitePool,
    session: SessionId,
    interaction: InteractionId,
    diagnostics: &KernelDiagnostics,
) -> Result<InteractionView> {
    metrics::add(&diagnostics.0.detail_queries, 1);
    let row=sqlx::query("SELECT e.id AS entry_id,i.tool_id,i.request_json,i.decision_json,i.remember_json,i.created_at_ms AS interaction_created_at_ms,i.decided_at_ms AS interaction_decided_at_ms,e.revision FROM agena_interactions i JOIN agena_entries e ON e.interaction_id=i.id WHERE i.id=? AND EXISTS(SELECT 1 FROM agena_segment_entries m JOIN agena_session_segments s ON s.segment_id=m.segment_id JOIN agena_sessions owner ON owner.id=s.session_id WHERE s.session_id=? AND owner.deleted_at_ms IS NULL AND m.entry_id=e.id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal)")
        .bind(interaction.get()).bind(session.get()).fetch_optional(pool).await.map_err(sql_error)?.ok_or_else(||KernelError::NotFound("interaction".into()))?;
    let mut view = interaction_row(interaction, &row)?;
    let mut connection = pool.acquire().await.map_err(storage)?;
    let entry =
        EntryId::try_from(row.try_get::<i64, _>("entry_id").map_err(storage)?).map_err(storage)?;
    if let Some(facts) = branches::entry_facts(&mut connection, session, entry).await? {
        facts.apply_interaction(&mut view);
    }
    Ok(view)
}

pub(super) fn interaction_row(
    interaction: InteractionId,
    row: &SqliteRow,
) -> Result<InteractionView> {
    Ok(InteractionView {
        created_at_ms: row.try_get("interaction_created_at_ms").map_err(storage)?,
        decided_at_ms: row.try_get("interaction_decided_at_ms").map_err(storage)?,
        id: interaction,
        tool_id: ToolId::try_from(row.try_get::<i64, _>("tool_id").map_err(storage)?)
            .map_err(storage)?,
        request: decode(row.try_get::<&str, _>("request_json").map_err(storage)?)?,
        decision: row
            .try_get::<Option<&str>, _>("decision_json")
            .map_err(storage)?
            .map(decode)
            .transpose()?,
        remembered: row
            .try_get::<Option<&str>, _>("remember_json")
            .map_err(storage)?
            .map(decode)
            .transpose()?,
        revision: EntryRevision::try_from(row.try_get::<i64, _>("revision").map_err(storage)?)
            .map_err(storage)?,
    })
}

pub(super) async fn has_failure_notice(
    pool: &SqlitePool,
    session: SessionId,
    execution: ExecutionId,
    generation: AttemptGeneration,
    diagnostics: &KernelDiagnostics,
) -> Result<bool> {
    use agena_failure::notice::{FAILURE_NOTICE_PREFIX, decode_failure_notice};
    use futures_util::TryStreamExt;

    metrics::add(&diagnostics.0.detail_queries, 1);
    let mut notices = sqlx::query_scalar::<_, String>(
        "SELECT e.body_json FROM agena_entries e
         WHERE e.execution_id=?1 AND e.generation=?2 AND e.kind='notice'
           AND substr(CASE WHEN json_valid(e.body_json) THEN json_extract(e.body_json,'$') END,1,length(?3))=?3
           AND EXISTS(
               SELECT 1 FROM agena_segment_entries m
               JOIN agena_session_segments s ON s.segment_id=m.segment_id
               JOIN agena_sessions owner ON owner.id=s.session_id
               WHERE m.entry_id=e.id AND s.session_id=?4 AND owner.deleted_at_ms IS NULL
                 AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
           )",
    )
    .bind(execution.to_string())
    .bind(generation.get())
    .bind(FAILURE_NOTICE_PREFIX)
    .bind(session.get())
    .fetch(pool);
    while let Some(body) = notices.try_next().await.map_err(sql_error)? {
        if let Ok(text) = decode::<String>(&body)
            && let Some(Ok(_)) = decode_failure_notice(&text)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn failed_round(
    pool: &SqlitePool,
    session: SessionId,
    execution: ExecutionId,
    generation: AttemptGeneration,
    diagnostics: &KernelDiagnostics,
) -> Result<Option<ProviderRoundView>> {
    let mut transaction = pool.begin().await.map_err(storage)?;
    metrics::add(&diagnostics.0.detail_queries, 1);
    let round_id: Option<i64> = sqlx::query_scalar(
        "SELECT r.id FROM agena_rounds r
         CROSS JOIN agena_executions x ON x.id=r.execution_id
         CROSS JOIN agena_sessions s ON s.id=?3 AND s.deleted_at_ms IS NULL
         LEFT JOIN agena_branch_rounds f ON f.session_id=s.id AND f.round_id=r.id
         WHERE r.execution_id=?1 AND r.generation=?2 AND r.provider_state_json IS NOT NULL
           AND ((x.session_id=s.id AND r.phase='failed')
                OR (x.session_id!=s.id AND f.phase='failed' AND f.has_provider_state=1))
           AND EXISTS(
               SELECT 1 FROM agena_segment_entries m
               CROSS JOIN agena_session_segments p ON p.segment_id=m.segment_id AND p.session_id=s.id
               WHERE m.entry_id=x.message_id AND m.ordinal>=p.first_ordinal AND m.ordinal<p.end_ordinal
           )
         ORDER BY r.id DESC LIMIT 1",
    )
    .bind(execution.to_string())
    .bind(generation.get())
    .bind(session.get())
    .fetch_optional(&mut *transaction)
    .await
    .map_err(sql_error)?;
    let Some(round_id) = round_id else {
        return Ok(None);
    };
    let round = RoundId::try_from(round_id).map_err(storage)?;
    read_round(&mut transaction, session, round, diagnostics)
        .await
        .map(Some)
}

pub(super) async fn round(
    pool: &SqlitePool,
    session: SessionId,
    round: RoundId,
    diagnostics: &KernelDiagnostics,
) -> Result<ProviderRoundView> {
    let mut transaction = pool.begin().await.map_err(storage)?;
    read_round(&mut transaction, session, round, diagnostics).await
}

async fn read_round(
    connection: &mut SqliteConnection,
    session: SessionId,
    round: RoundId,
    diagnostics: &KernelDiagnostics,
) -> Result<ProviderRoundView> {
    metrics::add(&diagnostics.0.detail_queries, 1);
    let row=sqlx::query("SELECT e.session_id AS owner_session_id,r.execution_id,r.phase,r.provider_state_json,r.created_at_ms,r.finished_at_ms FROM agena_rounds r JOIN agena_executions e ON e.id=r.execution_id WHERE r.id=? AND EXISTS(SELECT 1 FROM agena_segment_entries m JOIN agena_session_segments s ON s.segment_id=m.segment_id JOIN agena_sessions owner ON owner.id=s.session_id WHERE s.session_id=? AND owner.deleted_at_ms IS NULL AND m.entry_id=e.message_id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal)")
        .bind(round.get()).bind(session.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?.ok_or_else(||KernelError::NotFound("provider round".into()))?;
    metrics::add(&diagnostics.0.detail_queries, 1);
    let inputs: Vec<i64> = sqlx::query_scalar(
        "SELECT entry_id FROM agena_round_inputs WHERE round_id=? ORDER BY start_ordinal,block_ordinal LIMIT 10001",
    )
    .bind(round.get())
    .fetch_all(&mut *connection)
    .await
    .map_err(sql_error)?;
    if inputs.len() > 10000 {
        return Err(storage("provider round input identity budget is corrupt"));
    }
    let frozen = if row.try_get::<i64, _>("owner_session_id").map_err(storage)? != session.get() {
        Some(sqlx::query("SELECT phase,has_provider_state,finished_at_ms FROM agena_branch_rounds WHERE session_id=? AND round_id=?")
            .bind(session.get()).bind(round.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?
            .ok_or_else(|| KernelError::NotFound("provider round at branch boundary".into()))?)
    } else {
        None
    };
    let mut view = ProviderRoundView {
        execution_id: row
            .try_get::<&str, _>("execution_id")
            .map_err(storage)?
            .parse()
            .map_err(storage)?,
        created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
        finished_at_ms: row.try_get("finished_at_ms").map_err(storage)?,
        id: round,
        phase: decode(&encode(
            &row.try_get::<String, _>("phase").map_err(storage)?,
        )?)?,
        inputs: inputs
            .into_iter()
            .map(EntryId::try_from)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage)?,
        provider_state: row
            .try_get::<Option<String>, _>("provider_state_json")
            .map_err(storage)?
            .as_deref()
            .map(decode)
            .transpose()?,
    };
    if let Some(frozen) = frozen {
        view.phase = decode(&encode(
            frozen.try_get::<&str, _>("phase").map_err(storage)?,
        )?)?;
        view.finished_at_ms = frozen.try_get("finished_at_ms").map_err(storage)?;
        if frozen
            .try_get::<i64, _>("has_provider_state")
            .map_err(storage)?
            == 0
        {
            view.provider_state = None;
        }
    }
    Ok(view)
}

#[cfg(test)]
mod user_body_tests {
    use super::*;
    use agena_domain::{ComposerNode, ConversationKind, LocalSurface};

    fn document(text: &str) -> agena_domain::ComposerDocument {
        agena_domain::ComposerDocument(vec![ComposerNode::Text { text: text.into() }])
    }

    #[test]
    fn envelope_round_trips_identity() {
        let document = document("hello");
        let author = agena_domain::MessageAuthor::instance_operator();
        let origin = agena_domain::MessageOrigin::local(LocalSurface::Tui, "session-1");
        let encoded = encode_user_body(&document, Some(&author), Some(&origin), &[]).unwrap();
        let decoded = decode_user_body(&encoded).unwrap();
        assert_eq!(decoded.document, document);
        assert_eq!(decoded.author, Some(author));
        assert_eq!(decoded.origin, Some(origin));
    }

    #[test]
    fn envelope_without_identity_still_round_trips() {
        let document = document("anonymous");
        let encoded = encode_user_body(&document, None, None, &[]).unwrap();
        let decoded = decode_user_body(&encoded).unwrap();
        assert_eq!(decoded.document, document);
        assert_eq!(decoded.author, None);
        assert_eq!(decoded.origin, None);
        assert!(decoded.model_context.is_empty());
        assert!(!encoded.contains("model_context"));
    }

    #[test]
    fn user_model_context_round_trips_with_a_separate_input_budget() {
        let document = document(&"x".repeat(250_000));
        let context = vec!["a".repeat(99_999), "b".repeat(100_000)];
        let encoded = encode_user_body(&document, None, None, &context).unwrap();
        let decoded = decode_user_body(&encoded).unwrap();
        assert_eq!(decoded.document, document);
        assert_eq!(decoded.model_context, context);
        assert!(encode_user_body(&document, None, None, &["a".repeat(100_001)]).is_err());
    }

    #[test]
    fn chat_origin_is_preserved() {
        let document = document("hi");
        let origin = agena_domain::MessageOrigin {
            platform: agena_domain::Platform::chat("telegram", "bot-1"),
            conversation: "-100".into(),
            kind: ConversationKind::Group,
            thread: Some("t-1".into()),
        };
        let author = agena_domain::MessageAuthor::channel_member(
            "u1",
            agena_domain::ChannelRole::Member,
            Some("Ann".into()),
        );
        let encoded = encode_user_body(&document, Some(&author), Some(&origin), &[]).unwrap();
        let decoded = decode_user_body(&encoded).unwrap();
        assert_eq!(decoded.author, Some(author));
        assert_eq!(decoded.origin, Some(origin));
    }
}
