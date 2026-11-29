//! Versioned transcript archives. Reads of the instance end before sink I/O.
//! Membership is pinned; other facts explicitly use per-record observations.
//! Content block bytes are streamed without decoding even a large PTY frame.

use std::sync::LazyLock;

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::*;

const PIECE_BYTES: usize = content::BLOCK_PIECE_BYTES;
const MAX_FACT_BYTES: i64 = 4 * 1024 * 1024;
// A captured input manifest admits up to 8 MiB, including metadata. Raw JSON
// strings can double when escaped inside an archive line; leave room for the
// provider state/record envelope without rejecting a valid captured metadata.
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
static BRANCH_SOURCES_SQL: LazyLock<String> = LazyLock::new(|| {
    let head_json = &*content::heads::WIRE_JSON;
    format!(
        "SELECT c.id AS content_id,c.entry_id,{head_json} AS head_json
         FROM agena_content_streams c
         CROSS JOIN agena_branch_source_heads h ON h.session_id=? AND h.source_key=c.source_key
         WHERE c.entry_id=? ORDER BY c.id LIMIT 129"
    )
});

#[derive(Default)]
pub(super) struct Exports(std::sync::Mutex<std::collections::HashMap<SessionId, usize>>);
struct Export<'a> {
    owner: &'a Exports,
    session: SessionId,
}
impl Exports {
    fn acquire(&self, session: SessionId) -> Result<Export<'_>> {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if active.values().sum::<usize>() >= 8 || active.get(&session).copied().unwrap_or(0) >= 2 {
            return Err(KernelError::Busy);
        }
        *active.entry(session).or_default() += 1;
        Ok(Export {
            owner: self,
            session,
        })
    }
}
impl Drop for Export<'_> {
    fn drop(&mut self) {
        let mut active = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = active.get_mut(&self.session).expect("active export");
        *count -= 1;
        if *count == 0 {
            active.remove(&self.session);
        }
    }
}

type Sink<'a> = dyn AsyncWrite + Unpin + Send + 'a;

/// Private capabilities are created only by fixed membership or a dependency
/// read from an already authorized record. Public callers cannot mint support.
#[derive(Clone, Copy)]
enum ExportPosition {
    Member(SnapshotCursor),
    Support(i64),
}
async fn authorized(
    connection: &mut SqliteConnection,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
) -> Result<i64> {
    match position {
        ExportPosition::Member(cursor) => snapshots::member(connection, lease, cursor).await,
        ExportPosition::Support(id) => {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_entries WHERE id=?)")
                    .bind(id)
                    .fetch_one(connection)
                    .await
                    .map_err(sql_error)?;
            if !exists {
                return Err(storage("archive dependency disappeared"));
            }
            Ok(id)
        }
    }
}
async fn enqueue(graph: &mut SqliteConnection, mut entries: Vec<i64>) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    entries.sort_unstable();
    entries.dedup();
    if entries[0] <= 0 {
        return Err(storage("archive dependency identity is invalid"));
    }
    let query = if let [id] = entries.as_slice() {
        sqlx::query("INSERT INTO entries(id,member) VALUES(?,0) ON CONFLICT(id) DO NOTHING")
            .bind(*id)
    } else {
        sqlx::query(
            "INSERT INTO entries(id,member)
             SELECT value,0 FROM json_each(?) WHERE 1 ON CONFLICT(id) DO NOTHING",
        )
        .bind(encode(&entries)?)
    };
    query.execute(graph).await.map_err(storage)?;
    Ok(())
}
fn content_references(value: &Value, ids: &mut Vec<String>) -> Result<()> {
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                if matches!(key.as_str(), "resource_id" | "content_id") {
                    if let Some(id) = value.as_str() {
                        if ids.len() >= 4096 {
                            return Err(storage("archive reference budget exceeded"));
                        }
                        ids.push(id.to_owned());
                    }
                } else {
                    content_references(value, ids)?;
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                content_references(value, ids)?;
            }
        }
        _ => {}
    }
    Ok(())
}
async fn discover_entry(
    backend: &Backend,
    graph: &mut SqliteConnection,
    facts: &Bundle,
) -> Result<()> {
    let mut entries = vec![facts.entry.message_id.get()];
    entries.extend(facts.entry.response_entry_id.map(EntryId::get));
    entries.extend(facts.execution["message_id"].as_i64());
    entries.extend(facts.attempt["response_entry_id"].as_i64());
    if let Some(frozen) = &facts.branch_facts {
        entries.extend(frozen["response_entry_id"].as_i64());
        if let Some(interactions) = frozen["interactions"].as_array()
            && !interactions.is_empty()
        {
            let linked: Vec<i64> = sqlx::query_scalar(
                "SELECT id FROM agena_entries WHERE interaction_id IN (SELECT value FROM json_each(?))",
            )
            .bind(encode(interactions)?)
            .fetch_all(backend.reader.get_sqlite_connection_pool())
            .await
            .map_err(sql_error)?;
            entries.extend(linked);
        }
    }
    if let EntryPayload::Compaction { summary, through } = &facts.entry.payload {
        entries.push(through.get());
        let owner: i64 =
            sqlx::query_scalar("SELECT entry_id FROM agena_content_streams WHERE id=?")
                .bind(summary.to_string())
                .fetch_one(backend.reader.get_sqlite_connection_pool())
                .await
                .map_err(sql_error)?;
        entries.push(owner);
    }
    let mut source_ids = Vec::new();
    if let Some(tool) = &facts.tool {
        for key in ["input_json", "result_json"] {
            if let Some(raw) = tool[key].as_str() {
                let value: Value = decode(raw)?;
                content_references(&value, &mut source_ids)?;
            }
        }
    }
    enqueue(graph, entries).await?;
    // Embedded tool references may follow an existing membership/dependency,
    // or a source explicitly authorized by an exported frozen round manifest.
    if source_ids.is_empty() {
        return Ok(());
    }
    source_ids.sort_unstable();
    source_ids.dedup();
    let mut owners: Vec<i64> = sqlx::query_scalar(
        "SELECT s.entry_id FROM json_each(?) ref
         CROSS JOIN agena_content_streams s ON s.id=ref.value",
    )
    .bind(encode(&source_ids)?)
    .fetch_all(backend.reader.get_sqlite_connection_pool())
    .await
    .map_err(sql_error)?;
    if owners.len() != source_ids.len() {
        return Err(storage("archive tool source reference is missing"));
    }
    owners.sort_unstable();
    owners.dedup();
    let unknown: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM json_each(?) ref LEFT JOIN entries e ON e.id=ref.value
         WHERE e.id IS NULL)",
    )
    .bind(encode(&owners)?)
    .fetch_one(graph)
    .await
    .map_err(storage)?;
    if unknown {
        return Err(KernelError::Ownership);
    }
    Ok(())
}

struct Writer<'a, 'sink> {
    backend: &'a Backend,
    session: SessionId,
    target: &'a mut Sink<'sink>,
    graph: &'a mut SqliteConnection,
    hash: Sha256,
    records: u64,
    bytes: u64,
}

#[derive(Serialize)]
struct Record<'a, T: ?Sized> {
    kind: &'static str,
    data: &'a T,
}

struct Count(usize);
impl std::io::Write for Count {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_LINE_BYTES.saturating_sub(self.0) {
            return Err(std::io::Error::other("archive record exceeds byte limit"));
        }
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Writer<'_, '_> {
    async fn line<T: Serialize + ?Sized>(
        &mut self,
        kind: &'static str,
        data: &T,
        hashed: bool,
    ) -> Result<()> {
        let record = Record { kind, data };
        let mut count = Count(0);
        serde_json::to_writer(&mut count, &record).map_err(storage)?;
        let length = count.0 + 1;
        // Reserve the exact encoded buffer before allocating it. The source
        // ReadView retains its separate lease until this write completes.
        let _encoded = self.backend.views.reserve_view(self.session, length)?;
        let mut bytes = Vec::with_capacity(length);
        serde_json::to_writer(&mut bytes, &record).map_err(storage)?;
        bytes.push(b'\n');
        self.target.write_all(&bytes).await.map_err(storage)?;
        if hashed {
            self.hash.update(&bytes);
            self.records += 1;
            self.bytes += bytes.len() as u64;
        }
        Ok(())
    }
}

fn admission(backend: &Backend) -> Result<OwnedSemaphorePermit> {
    backend.cache.ensure_open()?;
    backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)
}

/// Raw JSON columns remain strings: unknown provider fields and their stored
/// representation survive without a decode/re-encode projection.
fn raw(row: &SqliteRow, texts: &[&str], integers: &[&str]) -> Result<Value> {
    let mut value = serde_json::Map::new();
    for column in texts {
        value.insert(
            (*column).into(),
            row.try_get::<Option<String>, _>(*column)
                .map_err(storage)?
                .into(),
        );
    }
    for column in integers {
        value.insert(
            (*column).into(),
            row.try_get::<Option<i64>, _>(*column)
                .map_err(storage)?
                .into(),
        );
    }
    Ok(Value::Object(value))
}

#[derive(Serialize)]
struct Bundle {
    entry: EntryView,
    created_at_ms: i64,
    round_id: Option<i64>,
    execution: Value,
    execution_purpose: Option<ControlExecutionPurpose>,
    branch_facts: Option<Value>,
    branch_sources: Vec<Value>,
    branch_round: Option<Value>,
    branch_activities: Vec<Value>,
    attempt: Value,
    tool: Option<Value>,
    activities: Vec<Value>,
    interaction: Option<Value>,
    sources: Vec<ContentId>,
    blobs: Vec<BlobDescriptor>,
    round_upper: i64,
}

async fn bundle(
    backend: &Backend,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
) -> Result<ReadView<Bundle>> {
    let _read = admission(backend)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = backend.live.diagnostics().read_transaction();
    let id = authorized(&mut tx, lease, position).await?;
    let row = sqlx::query("SELECT e.*,EXISTS(SELECT 1 FROM agena_attempts started WHERE started.execution_id=e.execution_id AND started.started_at_ms IS NOT NULL) AS execution_started,a.generation AS execution_generation,a.phase AS execution_phase,a.response_entry_id FROM agena_entries e JOIN agena_attempts a ON a.execution_id=e.execution_id AND a.generation=e.generation WHERE e.id=?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
    let entry = reads::entry_row(&row)?;
    let execution = sqlx::query("SELECT *,(SELECT COALESCE(MAX(r.id),0) FROM agena_rounds r WHERE r.execution_id=agena_executions.id) AS round_upper FROM agena_executions WHERE id=?")
        .bind(entry.execution_id.to_string()).fetch_one(&mut *tx).await.map_err(sql_error)?;
    let attempt = sqlx::query("SELECT * FROM agena_attempts WHERE execution_id=? AND generation=?")
        .bind(entry.execution_id.to_string())
        .bind(entry.generation.get())
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
    let tool = if let EntryPayload::Tool { tool_id }
        | EntryPayload::PluginCommand { operation: tool_id, .. } = entry.payload
    {
        let bytes: i64 = sqlx::query_scalar("SELECT input_bytes+result_bytes FROM agena_tool_calls INDEXED BY idx_agena_tool_bytes WHERE id=?")
            .bind(tool_id.get()).fetch_one(&mut *tx).await.map_err(sql_error)?;
        if bytes > MAX_FACT_BYTES {
            return Err(storage("archive tool fact exceeds byte limit"));
        }
        let row = sqlx::query("SELECT * FROM agena_tool_calls WHERE id=?")
            .bind(tool_id.get())
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
        Some(raw(
            &row,
            &[
                "execution_id",
                "call_id",
                "name",
                "execution_kind",
                "input_json",
                "phase",
                "result_json",
            ],
            &[
                "id",
                "round_id",
                "generation",
                "created_at_ms",
                "finished_at_ms",
            ],
        )?)
    } else {
        None
    };
    let interaction = if let EntryPayload::Interaction { interaction_id } = entry.payload {
        let bytes: i64 = sqlx::query_scalar("SELECT request_bytes+decision_bytes+remember_bytes FROM agena_interactions INDEXED BY idx_agena_interaction_bytes WHERE id=?")
            .bind(interaction_id.get()).fetch_one(&mut *tx).await.map_err(sql_error)?;
        if bytes > MAX_FACT_BYTES {
            return Err(storage("archive interaction fact exceeds byte limit"));
        }
        let row = sqlx::query("SELECT *,? AS revision FROM agena_interactions WHERE id=?")
            .bind(entry.revision.get())
            .bind(interaction_id.get())
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
        Some(raw(
            &row,
            &[
                "execution_id",
                "request_kind",
                "request_json",
                "decision_json",
                "remember_json",
            ],
            &[
                "id",
                "tool_id",
                "session_id",
                "generation",
                "created_at_ms",
                "decided_at_ms",
                "revision",
            ],
        )?)
    } else {
        None
    };
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM agena_content_streams WHERE entry_id=? ORDER BY ordinal,id LIMIT 129",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(sql_error)?;
    if sources.len() > 128 {
        return Err(storage("archive source identity budget is corrupt"));
    }
    // The per-tool identity cap bounds this observation, including completed
    // activities. Keep raw outcome JSON for one-time conversion fidelity.
    let activity_rows = sqlx::query(
        "SELECT * FROM agena_background_activities WHERE entry_id=? ORDER BY id LIMIT 17",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(sql_error)?;
    if activity_rows.len() > super::activity::MAX_ACTIVITIES_PER_TOOL as usize {
        return Err(storage("archive activity identity budget is corrupt"));
    }
    let activities = activity_rows
        .iter()
        .map(|row| {
            raw(
                row,
                &[
                    "id",
                    "execution_id",
                    "owner_epoch",
                    "kind",
                    "label",
                    "phase",
                    "outcome_json",
                ],
                &[
                    "session_id",
                    "generation",
                    "round_id",
                    "tool_id",
                    "entry_id",
                    "created_at_ms",
                    "finished_at_ms",
                ],
            )
        })
        .collect::<Result<_>>()?;
    let execution_purpose = sqlx::query_scalar::<_, String>(
        "SELECT purpose FROM agena_execution_purposes WHERE execution_id=?",
    )
    .bind(entry.execution_id.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(sql_error)?
    .map(|purpose| decode(&encode(&purpose)?))
    .transpose()?;
    let round_id: Option<i64> = row.try_get("round_id").map_err(storage)?;
    let (branch_facts, branch_sources, branch_round, branch_activities) = if let Some(facts) =
        branches::encoded_entry_facts(&mut tx, lease.session, entry.id).await?
    {
        let sources = sqlx::query(&BRANCH_SOURCES_SQL)
            .bind(lease.session.get())
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(sql_error)?
            .iter()
            .map(|row| raw(row, &["content_id", "head_json"], &["entry_id"]))
            .collect::<Result<Vec<_>>>()?;
        if sources.len() > 128 {
            return Err(storage("archive frozen source identity budget is corrupt"));
        }
        let mut facts: Value = decode(&facts)?;
        facts["sources"] = Value::Array(
            sources
                .iter()
                .map(|source| source["content_id"].clone())
                .collect(),
        );
        let round = sqlx::query(
            "SELECT round_id,phase,has_provider_state,finished_at_ms
                 FROM agena_branch_rounds WHERE session_id=? AND round_id=?",
        )
        .bind(lease.session.get())
        .bind(round_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?
        .as_ref()
        .map(|row| {
            raw(
                row,
                &["phase"],
                &["round_id", "has_provider_state", "finished_at_ms"],
            )
        })
        .transpose()?;
        let activities = sqlx::query(
            "SELECT b.activity_id,b.has_outcome,b.finished_at_ms FROM agena_background_activities a
                 CROSS JOIN agena_branch_activities b ON b.session_id=? AND b.activity_id=a.id
                 WHERE a.entry_id=? ORDER BY a.id LIMIT 17",
        )
        .bind(lease.session.get())
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?
        .iter()
        .map(|row| raw(row, &["activity_id"], &["has_outcome", "finished_at_ms"]))
        .collect::<Result<Vec<_>>>()?;
        if activities.len() > super::activity::MAX_ACTIVITIES_PER_TOOL as usize {
            return Err(storage(
                "archive frozen activity identity budget is corrupt",
            ));
        }
        (Some(facts), sources, round, activities)
    } else {
        (None, Vec::new(), None, Vec::new())
    };
    let result = Bundle {
        entry,
        created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
        round_id,
        execution: raw(
            &execution,
            &["id"],
            &[
                "session_id",
                "message_id",
                "current_generation",
                "created_at_ms",
            ],
        )?,
        execution_purpose,
        branch_facts,
        branch_sources,
        branch_round,
        branch_activities,
        attempt: raw(
            &attempt,
            &["execution_id", "owner_epoch", "phase"],
            &[
                "generation",
                "session_id",
                "started_at_ms",
                "finished_at_ms",
                "response_entry_id",
            ],
        )?,
        tool,
        activities,
        interaction,
        sources: sources
            .into_iter()
            .map(|id| id.parse().map_err(storage))
            .collect::<Result<_>>()?,
        blobs: blobs::descriptors(&mut tx, id).await?,
        round_upper: execution.try_get("round_upper").map_err(storage)?,
    };
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    let bytes = modeled_read_bytes(&result)?;
    backend.wrap_read(lease.session, result, bytes)
}

async fn round_fact(
    backend: &Backend,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    after: i64,
    through: i64,
) -> Result<ReadView<Option<Value>>> {
    let _read = admission(backend)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = backend.live.diagnostics().read_transaction();
    let entry = authorized(&mut tx, lease, position).await?;
    let next = sqlx::query("SELECT id,provider_state_bytes,length(CAST(input_metadata_json AS BLOB)) AS metadata_bytes FROM agena_rounds INDEXED BY idx_agena_round_export WHERE execution_id=(SELECT execution_id FROM agena_entries WHERE id=?) AND id>? AND id<=? ORDER BY id LIMIT 1")
        .bind(entry).bind(after).bind(through).fetch_optional(&mut *tx).await.map_err(sql_error)?;
    let value = if let Some(next) = next {
        if next
            .try_get::<i64, _>("provider_state_bytes")
            .map_err(storage)?
            > MAX_FACT_BYTES
        {
            return Err(storage("archive provider state exceeds byte limit"));
        }
        if next.try_get::<i64, _>("metadata_bytes").map_err(storage)?
            > prompt::MAX_INPUT_BYTES as i64
        {
            return Err(storage("archive input metadata exceeds byte limit"));
        }
        let row = sqlx::query("SELECT r.*,CASE WHEN c.round_id IS NULL THEN 'provider' ELSE 'compaction' END AS purpose,c.base_checkpoint_entry_id,c.rewrite_epoch AS input_rewrite_epoch FROM agena_rounds r LEFT JOIN agena_compaction_rounds c ON c.round_id=r.id WHERE r.id=?")
            .bind(next.try_get::<i64, _>("id").map_err(storage)?)
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
        Some(raw(
            &row,
            &[
                "execution_id",
                "phase",
                "provider_state_json",
                "input_metadata_json",
                "purpose",
            ],
            &[
                "id",
                "generation",
                "session_id",
                "ordinal",
                "created_at_ms",
                "finished_at_ms",
                "base_checkpoint_entry_id",
                "input_rewrite_epoch",
            ],
        )?)
    } else {
        None
    };
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(lease.session, value, bytes)
}

#[derive(Clone, Copy)]
enum Collection {
    Inputs,
    Sources,
    Replays,
}
impl Collection {
    fn specification(
        self,
    ) -> (
        &'static str,
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        &'static str,
    ) {
        match self {
            Self::Inputs => (
                "round_input",
                "SELECT * FROM agena_round_inputs
                 WHERE round_id=?1 AND start_ordinal>=COALESCE((SELECT MAX(start_ordinal)
                       FROM agena_round_input_blocks WHERE round_id=?1 AND start_ordinal<=?2),0)
                   AND ordinal>?2 ORDER BY start_ordinal,block_ordinal LIMIT 200",
                &["tool_phase", "execution_phase"],
                &[
                    "round_id",
                    "ordinal",
                    "entry_id",
                    "entry_revision",
                    "response_entry_id",
                    "interaction_decided",
                ],
                "ordinal",
            ),
            Self::Sources => (
                "round_input_source",
                &prompt_sources::EXPORT_SQL,
                &["content_id", "head_json"],
                &["round_id", "entry_id"],
                "source_key",
            ),
            Self::Replays => (
                "round_input_replay",
                prompt_replays::EXPORT_SQL,
                &["phase"],
                &["round_id", "source_round_id", "has_provider_state"],
                "source_round_id",
            ),
        }
    }

    fn dependencies(self, row: &SqliteRow, entries: &mut Vec<i64>) -> Result<()> {
        match self {
            Self::Inputs => {
                entries.push(row.try_get("entry_id").map_err(storage)?);
                entries.extend(
                    row.try_get::<Option<i64>, _>("response_entry_id")
                        .map_err(storage)?,
                );
            }
            Self::Sources => {
                if !row
                    .try_get::<bool, _>("boundary_matches")
                    .map_err(storage)?
                {
                    return Err(KernelError::ContentReset);
                }
                entries.push(row.try_get("entry_id").map_err(storage)?);
                entries.push(row.try_get("source_entry_id").map_err(storage)?);
            }
            Self::Replays => {
                entries.push(
                    row.try_get::<Option<i64>, _>("replay_owner")
                        .map_err(storage)?
                        .ok_or_else(|| storage("archive replay owner is missing"))?,
                );
            }
        }
        Ok(())
    }
}

async fn collection(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    round: i64,
    kind: Collection,
    after: i64,
) -> Result<(ReadView<Vec<Value>>, i64)> {
    let backend = writer.backend;
    let read = admission(backend)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = backend.live.diagnostics().read_transaction();
    let entry = authorized(&mut tx, lease, position).await?;
    let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_rounds r JOIN agena_entries e ON e.execution_id=r.execution_id WHERE r.id=? AND e.id=?)")
        .bind(round).bind(entry).fetch_one(&mut *tx).await.map_err(sql_error)?;
    if !allowed {
        return Err(KernelError::Ownership);
    }
    let (_, sql, texts, integers, key) = kind.specification();
    let query = sqlx::query(sql).bind(round).bind(after);
    let query = if matches!(kind, Collection::Sources) {
        let end = prompt_sources::export_page_end(&mut tx, round, after).await?;
        (end != after).then(|| query.bind(end).bind(lease.session.get()))
    } else {
        Some(query)
    };
    let rows = match query {
        Some(query) => query.fetch_all(&mut *tx).await.map_err(sql_error)?,
        None => Vec::new(),
    };
    let next = rows
        .last()
        .map(|row| row.try_get::<i64, _>(key))
        .transpose()
        .map_err(storage)?
        .unwrap_or(after);
    let mut deps = Vec::with_capacity(rows.len());
    let values = rows
        .into_iter()
        .map(|row| {
            kind.dependencies(&row, &mut deps)?;
            let mut value = raw(&row, texts, integers)?;
            if matches!(kind, Collection::Inputs) {
                value["tool_phase"] = row
                    .try_get::<Option<String>, _>("tool_phase")
                    .map_err(storage)?
                    .into();
            }
            Ok(value)
        })
        .collect::<Result<Vec<_>>>()?;
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    let bytes = modeled_read_bytes(&values)?;
    let page = backend.wrap_read(lease.session, values, bytes)?;
    drop(read);
    enqueue(writer.graph, deps).await?;
    Ok((page, next))
}

async fn attempts(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    through: i64,
) -> Result<()> {
    let mut after = 0;
    loop {
        let values = {
            let read = admission(writer.backend)?;
            let mut tx = writer
                .backend
                .reader
                .get_sqlite_connection_pool()
                .begin()
                .await
                .map_err(storage)?;
            let read_transaction = writer.backend.live.diagnostics().read_transaction();
            let entry = authorized(&mut tx, lease, position).await?;
            let rows = sqlx::query("SELECT * FROM agena_attempts WHERE execution_id=(SELECT execution_id FROM agena_entries WHERE id=?) AND generation>? AND generation<=? ORDER BY generation LIMIT 200")
                .bind(entry).bind(after).bind(through).fetch_all(&mut *tx).await.map_err(sql_error)?;
            let mut deps = Vec::new();
            let values = rows
                .into_iter()
                .map(|row| {
                    deps.extend(
                        row.try_get::<Option<i64>, _>("response_entry_id")
                            .map_err(storage)?,
                    );
                    raw(
                        &row,
                        &["execution_id", "owner_epoch", "phase"],
                        &[
                            "generation",
                            "session_id",
                            "started_at_ms",
                            "finished_at_ms",
                            "response_entry_id",
                        ],
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            tx.rollback().await.map_err(storage)?;
            read_transaction.complete();
            let bytes = modeled_read_bytes(&values)?;
            let page = writer.backend.wrap_read(lease.session, values, bytes)?;
            drop(read);
            enqueue(writer.graph, deps).await?;
            page
        };
        if values.is_empty() {
            break;
        }
        for value in &*values {
            writer.line("attempt", value, true).await?;
            after = value["generation"]
                .as_i64()
                .ok_or_else(|| storage("invalid archive generation"))?;
        }
    }
    Ok(())
}

async fn rounds(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    through: i64,
) -> Result<()> {
    let mut after = 0;
    loop {
        let round = round_fact(writer.backend, lease, position, after, through).await?;
        let Some(value) = &*round else {
            break;
        };
        after = value["id"]
            .as_i64()
            .ok_or_else(|| storage("invalid archive round"))?;
        if let Some(checkpoint) = value["base_checkpoint_entry_id"].as_i64() {
            enqueue(writer.graph, vec![checkpoint]).await?;
        }
        writer.line("round", value, true).await?;
        for kind in [Collection::Inputs, Collection::Sources, Collection::Replays] {
            let (tag, _, _, _, _) = kind.specification();
            let mut cursor = if matches!(kind, Collection::Inputs) {
                -1
            } else {
                0
            };
            loop {
                let (page, next) = collection(writer, lease, position, after, kind, cursor).await?;
                if page.is_empty() {
                    break;
                }
                for value in &*page {
                    writer.line(tag, value, true).await?;
                }
                cursor = next;
            }
        }
    }
    Ok(())
}

async fn check_source(
    connection: &mut SqliteConnection,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    head: &ContentStreamView,
) -> Result<i64> {
    let entry = authorized(connection, lease, position).await?;
    let row = sqlx::query("SELECT source_key,entry_id,epoch,kind,committed_head,retained_start,lost_bytes,lost_packets FROM agena_content_streams WHERE id=?")
        .bind(head.id.to_string()).fetch_one(connection).await.map_err(sql_error)?;
    if entry != head.entry.get() || row.try_get::<i64, _>("entry_id").map_err(storage)? != entry {
        return Err(KernelError::Ownership);
    }
    if row.try_get::<String, _>("epoch").map_err(storage)? != head.epoch.to_string()
        || row.try_get::<String, _>("kind").map_err(storage)? != commands::enum_text(&head.kind)?
        || row.try_get::<i64, _>("committed_head").map_err(storage)? < head.committed as i64
    {
        return Err(KernelError::ContentReset);
    }
    if row.try_get::<i64, _>("lost_bytes").map_err(storage)?
        < head.capture_loss.committed_bytes as i64
        || row.try_get::<i64, _>("lost_packets").map_err(storage)?
            < head.capture_loss.committed_packets as i64
    {
        return Err(storage("archive capture loss summary regressed"));
    }
    let floor = row.try_get::<i64, _>("retained_start").map_err(storage)? as u64;
    if floor > head.retained_start {
        return Err(KernelError::ContentGap {
            content: head.id,
            requested: head.retained_start,
            retained_start: floor,
        });
    }
    row.try_get("source_key").map_err(storage)
}

#[derive(Serialize)]
struct Block {
    content_id: ContentId,
    logical_start: i64,
    logical_end: i64,
    codec: String,
    sha256: Vec<u8>,
    byte_len: i64,
}

async fn block(
    backend: &Backend,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    head: &ContentStreamView,
    start: i64,
) -> Result<ReadView<Option<Block>>> {
    let _read = admission(backend)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = backend.live.diagnostics().read_transaction();
    let source_key = check_source(&mut tx, lease, position, head).await?;
    let row = sqlx::query("SELECT logical_start,logical_end,codec,digest,body_bytes FROM agena_content_blocks WHERE source_key=? AND logical_start>=? AND logical_start<? ORDER BY logical_start LIMIT 1")
        .bind(source_key).bind(start).bind(head.committed as i64).fetch_optional(&mut *tx).await.map_err(sql_error)?;
    let value = row
        .map(|row| -> Result<Block> {
            Ok(Block {
                content_id: head.id,
                logical_start: row.try_get("logical_start").map_err(storage)?,
                logical_end: row.try_get("logical_end").map_err(storage)?,
                codec: row.try_get("codec").map_err(storage)?,
                sha256: row.try_get("digest").map_err(storage)?,
                byte_len: row.try_get("body_bytes").map_err(storage)?,
            })
        })
        .transpose()?;
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(lease.session, value, bytes)
}

async fn piece(
    backend: &Backend,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    head: &ContentStreamView,
    block: &Block,
    offset: i64,
) -> Result<ReadView<Vec<u8>>> {
    let _read = admission(backend)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = backend.live.diagnostics().read_transaction();
    let source_key = check_source(&mut tx, lease, position, head).await?;
    // Both representations read at most one piece. A new snapshot can seek
    // directly to the offset even if an earlier sink write suspended export.
    let bytes: Vec<u8> = sqlx::query_scalar::<_, Option<Vec<u8>>>(
        "SELECT COALESCE(b.body,p.body) FROM agena_content_blocks b
         LEFT JOIN agena_content_block_pieces p
            ON p.source_key=b.source_key AND p.block_start=b.logical_start AND p.byte_offset=?
         WHERE b.source_key=? AND b.logical_start=? AND b.logical_end=? AND b.digest=? AND b.body_bytes=?",
    )
    .bind(offset)
    .bind(source_key)
    .bind(block.logical_start)
    .bind(block.logical_end)
    .bind(&block.sha256)
    .bind(block.byte_len)
    .fetch_optional(&mut *tx)
    .await
    .map_err(sql_error)?
    .flatten()
    .ok_or_else(|| storage("archive content block piece disappeared"))?;
    if bytes.len() as i64 != (block.byte_len - offset).min(PIECE_BYTES as i64) {
        return Err(storage("archive content block length mismatch"));
    }
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    let charge = bytes.capacity() + 256;
    backend.wrap_scoped(
        lease.session,
        Some(ReadSource::Content(head.id)),
        bytes,
        charge,
    )
}

struct Hex<'a>(&'a [u8]);
impl std::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}
impl Serialize for Hex<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Serialize)]
struct Piece<'a> {
    content_id: ContentId,
    block_start: i64,
    byte_offset: i64,
    bytes_hex: Hex<'a>,
}

async fn source_rows(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    head: &ContentStreamView,
    physical_start: i64,
    checkpoints: bool,
) -> Result<()> {
    let mut after = -1i64;
    loop {
        let values = {
            let _read = admission(writer.backend)?;
            let mut tx = writer
                .backend
                .reader
                .get_sqlite_connection_pool()
                .begin()
                .await
                .map_err(storage)?;
            let read_transaction = writer.backend.live.diagnostics().read_transaction();
            let source_key = check_source(&mut tx, lease, position, head).await?;
            let (sql, integers, texts): (&str, &[&str], &[&str]) = if checkpoints {
                (
                    "SELECT ? AS content_id,logical_sequence,block_start FROM agena_content_checkpoints WHERE source_key=? AND logical_sequence>? AND logical_sequence<=? AND block_start>=? ORDER BY logical_sequence LIMIT 200",
                    &["logical_sequence", "block_start"],
                    &["content_id"],
                )
            } else {
                (
                    "SELECT ? AS content_id,logical_start,logical_end,reason FROM agena_content_gaps WHERE source_key=? AND logical_start>? AND logical_start<? ORDER BY logical_start LIMIT 1",
                    &["logical_start", "logical_end"],
                    &["content_id", "reason"],
                )
            };
            let query = sqlx::query(sql)
                .bind(head.id.to_string())
                .bind(source_key)
                .bind(after)
                .bind(head.committed as i64);
            let rows = if checkpoints {
                query.bind(physical_start).fetch_all(&mut *tx).await
            } else {
                query.fetch_all(&mut *tx).await
            }
            .map_err(sql_error)?;
            let values = rows
                .iter()
                .map(|row| raw(row, texts, integers))
                .collect::<Result<Vec<_>>>()?;
            tx.rollback().await.map_err(storage)?;
            read_transaction.complete();
            let charge = modeled_read_bytes(&values)?;
            writer.backend.wrap_read(lease.session, values, charge)?
        };
        if values.is_empty() {
            break;
        }
        for value in &*values {
            writer
                .line(
                    if checkpoints {
                        "content_checkpoint"
                    } else {
                        "content_gap"
                    },
                    value,
                    true,
                )
                .await?;
            after = value[if checkpoints {
                "logical_sequence"
            } else {
                "logical_start"
            }]
            .as_i64()
            .ok_or_else(|| storage("invalid archive content index"))?;
        }
    }
    Ok(())
}

async fn source_export(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    source: ContentId,
) -> Result<()> {
    let (head, physical_start) = {
        let _read = admission(writer.backend)?;
        let mut tx = writer
            .backend
            .reader
            .get_sqlite_connection_pool()
            .begin()
            .await
            .map_err(storage)?;
        let read_transaction = writer.backend.live.diagnostics().read_transaction();
        let entry = authorized(&mut tx, lease, position).await?;
        let (source_key, head) = content::stored_head_with_key(&mut tx, source).await?;
        if head.entry.get() != entry {
            return Err(KernelError::Ownership);
        }
        // A logical retention floor can fall inside an immutable block. Keep
        // that boundary block intact (including its digest/codec); the logical
        // floor and gap remain authoritative when restoring or projecting it.
        let physical_start = if head.retained_start < head.committed {
            sqlx::query_scalar::<_,i64>("SELECT logical_start FROM agena_content_blocks WHERE source_key=? AND logical_start<=? AND logical_end>? ORDER BY logical_start DESC LIMIT 1")
                .bind(source_key).bind(head.retained_start as i64).bind(head.retained_start as i64)
                .fetch_optional(&mut *tx).await.map_err(sql_error)?.ok_or_else(|| storage("archive retained content has no boundary block"))?
        } else {
            head.committed as i64
        };
        tx.rollback().await.map_err(storage)?;
        read_transaction.complete();
        let bytes = modeled_read_bytes(&head)?;
        (
            writer.backend.wrap_read(lease.session, head, bytes)?,
            physical_start,
        )
    };
    writer
        .line(
            "content",
            &Source {
                stream: &head,
                physical_start,
            },
            true,
        )
        .await?;
    source_rows(writer, lease, position, &head, physical_start, false).await?;
    let mut start = physical_start;
    while start < head.committed as i64 {
        let view = block(writer.backend, lease, position, &head, start).await?;
        let block = view
            .as_ref()
            .ok_or_else(|| storage("archive committed content is missing a block"))?;
        if block.logical_start != start
            || block.logical_end > head.committed as i64
            || block.logical_end <= start
        {
            return Err(storage("archive content block range is not contiguous"));
        }
        writer.line("content_block", block, true).await?;
        let mut offset = 0i64;
        let mut hash = Sha256::new();
        while offset < block.byte_len {
            let bytes = piece(writer.backend, lease, position, &head, block, offset).await?;
            hash.update(&*bytes);
            writer
                .line(
                    "content_piece",
                    &Piece {
                        content_id: source,
                        block_start: start,
                        byte_offset: offset,
                        bytes_hex: Hex(&bytes),
                    },
                    true,
                )
                .await?;
            offset += bytes.len() as i64;
        }
        if hash.finalize().as_slice() != block.sha256 {
            return Err(storage("archive content block checksum mismatch"));
        }
        start = block.logical_end;
    }
    source_rows(writer, lease, position, &head, physical_start, true).await?;
    let mut packets = 0u64;
    let mut lost_bytes = 0u64;
    while packets < head.capture_loss.committed_packets {
        let losses = {
            let _read = admission(writer.backend)?;
            let mut tx = writer
                .backend
                .reader
                .get_sqlite_connection_pool()
                .begin()
                .await
                .map_err(storage)?;
            let read_transaction = writer.backend.live.diagnostics().read_transaction();
            let source_key = check_source(&mut tx, lease, position, &head).await?;
            let losses = content::loss::records(
                &mut tx,
                source_key,
                packets,
                head.capture_loss.committed_packets,
                128,
            )
            .await?;
            tx.rollback().await.map_err(storage)?;
            read_transaction.complete();
            let bytes = modeled_read_bytes(&losses)?;
            writer.backend.wrap_scoped(
                lease.session,
                Some(ReadSource::Content(head.id)),
                losses,
                bytes,
            )?
        };
        if losses.is_empty() {
            return Err(storage("archive capture loss window is missing"));
        }
        for loss in losses.iter() {
            if loss.first_packet != packets + 1
                || loss.last_packet < loss.first_packet
                || loss.after_position > head.committed
            {
                return Err(storage("archive capture loss window is not contiguous"));
            }
            lost_bytes = lost_bytes
                .checked_add(loss.bytes)
                .ok_or_else(|| storage("archive capture loss overflow"))?;
            packets = loss.last_packet;
            writer
                .line(
                    "capture_loss",
                    &json!({"content_id":head.id,"loss":loss}),
                    true,
                )
                .await?;
        }
    }
    if lost_bytes != head.capture_loss.committed_bytes {
        return Err(storage("archive capture loss byte summary mismatch"));
    }
    // Detect retention/epoch loss even after the last sink wait of this source.
    let _read = admission(writer.backend)?;
    let mut tx = writer
        .backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let read_transaction = writer.backend.live.diagnostics().read_transaction();
    check_source(&mut tx, lease, position, &head).await?;
    tx.rollback().await.map_err(storage)?;
    read_transaction.complete();
    Ok(())
}

#[derive(Serialize)]
struct Source<'a> {
    #[serde(flatten)]
    stream: &'a ContentStreamView,
    physical_start: i64,
}

struct BlobRead<'a> {
    backend: &'a Backend,
    pin: port::BlobPin,
}
impl Drop for BlobRead<'_> {
    fn drop(&mut self) {
        self.backend.release_blob(self.pin.lease);
    }
}

#[derive(Serialize)]
struct BlobPiece<'a> {
    blob_id: agena_domain::BlobId,
    byte_offset: u64,
    bytes_hex: Hex<'a>,
}

async fn blob_export(
    writer: &mut Writer<'_, '_>,
    snapshot: port::HistorySnapshotLease,
    position: ExportPosition,
    descriptor: &BlobDescriptor,
) -> Result<()> {
    let ExportPosition::Member(position) = position else {
        return support_blob_export(writer, snapshot, position, descriptor).await;
    };
    let receipt = writer
        .backend
        .commit(
            RequestId::new(),
            Command::PinSnapshotBlob {
                snapshot,
                position,
                blob: descriptor.id,
            },
        )
        .await?;
    let Mutation::BlobPin(pin) = receipt.value else {
        return Err(storage("incompatible archive blob pin"));
    };
    writer.backend.retain_blob(pin.lease)?;
    let reader = BlobRead {
        backend: writer.backend,
        pin: *pin,
    };
    if reader.pin.record.id != descriptor.id
        || reader.pin.record.byte_len != descriptor.byte_len
        || reader.pin.record.sha256 != Some(descriptor.sha256)
    {
        return Err(storage("archive blob reference changed"));
    }
    writer
        .line(
            "blob",
            &json!({"position":position,"descriptor":descriptor}),
            true,
        )
        .await?;
    let mut offset = 0u64;
    let mut hash = Sha256::new();
    loop {
        let page = writer
            .backend
            .blob_range(reader.pin.lease, offset, PIECE_BYTES)
            .await?;
        hash.update(&page.bytes);
        writer
            .line(
                "blob_piece",
                &BlobPiece {
                    blob_id: descriptor.id,
                    byte_offset: offset,
                    bytes_hex: Hex(&page.bytes),
                },
                true,
            )
            .await?;
        offset = page.next;
        if page.eof {
            break;
        }
    }
    if offset != descriptor.byte_len || <[u8; 32]>::from(hash.finalize()) != descriptor.sha256 {
        return Err(storage("archive blob checksum mismatch"));
    }
    Ok(())
}

#[derive(Serialize)]
struct EntryRecord<'a> {
    position: SnapshotCursor,
    facts: &'a Bundle,
}

#[derive(Serialize)]
struct Header<'a> {
    format: &'static str,
    version: u32,
    scope: &'static str,
    snapshot: &'a HistorySnapshotInfo,
    configuration: &'a SessionConfiguration,
    prompt_window: &'a Value,
}

pub(super) async fn export(
    backend: &Backend,
    lease: port::HistorySnapshotLease,
    info: &ReadView<HistorySnapshotInfo>,
    target: &mut Sink<'_>,
) -> Result<ExportReport> {
    backend.cache.ensure_open()?;
    let _export = backend.exports.acquire(lease.session)?;
    let root = tempfile::tempdir().map_err(storage)?;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(root.path().join("closure.sqlite"))
        .create_if_missing(true)
        .pragma("journal_mode", "DELETE")
        .pragma("cache_size", "-2048");
    let mut graph_connection = SqliteConnection::connect_with(&options)
        .await
        .map_err(storage)?;
    // The private graph is discarded after this export. Keep all graph writes
    // in one transaction so following dependencies makes no per-entry commits.
    let mut graph = graph_connection.begin().await.map_err(storage)?;
    sqlx::query("CREATE TABLE entries(id INTEGER PRIMARY KEY,member INTEGER NOT NULL,emitted INTEGER NOT NULL DEFAULT 0,segment_sequence INTEGER,ordinal INTEGER)").execute(&mut *graph).await.map_err(storage)?;
    sqlx::query(
        "CREATE INDEX pending_entries ON entries(member DESC,segment_sequence,ordinal,id) WHERE emitted=0",
    )
    .execute(&mut *graph)
    .await
    .map_err(storage)?;
    // Seed all fixed membership on disk before following support references.
    let mut after = None;
    loop {
        let (members, has_more) = {
            let _read = admission(backend)?;
            let mut tx = backend
                .reader
                .get_sqlite_connection_pool()
                .begin()
                .await
                .map_err(storage)?;
            let diagnostics = backend.live.diagnostics();
            let read_transaction = diagnostics.read_transaction();
            let result = snapshots::members(&mut tx, lease, after, 128, None, diagnostics).await?;
            tx.rollback().await.map_err(storage)?;
            read_transaction.complete();
            result
        };
        if members.is_empty() {
            break;
        }
        let mut insert =
            sqlx::QueryBuilder::new("INSERT INTO entries(id,member,segment_sequence,ordinal) ");
        insert.push_values(&members, |mut row, (id, position)| {
            row.push_bind(*id)
                .push("1")
                .push_bind(position.segment_sequence)
                .push_bind(i64::from(position.ordinal));
        });
        insert
            .build()
            .execute(&mut *graph)
            .await
            .map_err(sql_error)?;
        after = members.last().map(|(_, position)| *position);
        if !has_more {
            break;
        }
    }
    // An export owns its temporary views. Filling the public configuration
    // cache here would retain an unrelated charge after a failed/cancelled sink.
    let configuration = {
        let _read = admission(backend)?;
        let mut tx = backend
            .reader
            .get_sqlite_connection_pool()
            .begin()
            .await
            .map_err(storage)?;
        let read_transaction = backend.live.diagnostics().read_transaction();
        let mut value = lifecycle::configuration(&mut tx, lease.session).await?;
        value.external_agent_resume = None;
        value.external_agent_link = None;
        value.external_agent_pending_turn = None;
        value.external_agent_state = Default::default();
        value.external_agent_inputs = None;
        tx.rollback().await.map_err(storage)?;
        read_transaction.complete();
        let bytes = modeled_read_bytes(&value)?;
        backend.wrap_read(lease.session, value, bytes)?
    };
    let prompt_window = {
        let mut tx = backend
            .reader
            .get_sqlite_connection_pool()
            .begin()
            .await
            .map_err(storage)?;
        let read_transaction = backend.live.diagnostics().read_transaction();
        let row = sqlx::query("SELECT * FROM agena_prompt_windows WHERE session_id=?")
            .bind(lease.session.get())
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
        let value = raw(
            &row,
            &["policy_key"],
            &[
                "session_id",
                "rewrite_epoch",
                "checkpoint_entry_id",
                "through_entry_id",
                "through_sequence",
                "through_ordinal",
                "consecutive_compaction_failures",
                "auto_compaction_disabled",
                "native_compaction_unavailable",
                "last_before_tokens",
                "last_after_tokens",
            ],
        )?;
        tx.rollback().await.map_err(storage)?;
        read_transaction.complete();
        value
    };
    let window_entries = ["checkpoint_entry_id", "through_entry_id"]
        .into_iter()
        .filter_map(|key| prompt_window[key].as_i64())
        .collect();
    enqueue(&mut graph, window_entries).await?;
    let mut writer = Writer {
        backend,
        session: lease.session,
        target,
        graph: &mut graph,
        hash: Sha256::new(),
        records: 0,
        bytes: 0,
    };
    writer.line("header",&Header{format:"agena.session-kernel",version:1,scope:"fixed_membership_per_record_controls_committed_sources_with_dependency_closure",snapshot:info,configuration:&configuration,prompt_window:&prompt_window},true).await?;
    let mut entries = 0u64;
    // Member order is fixed by the persisted snapshot cursor. Support facts
    // are discovered from each exported record and never count as membership.
    loop {
        let row=sqlx::query("SELECT id,member,segment_sequence,ordinal FROM entries WHERE emitted=0 ORDER BY member DESC,segment_sequence,ordinal,id LIMIT 1").fetch_optional(&mut *writer.graph).await.map_err(storage)?;
        let Some(row) = row else { break };
        let id: i64 = row.try_get("id").map_err(storage)?;
        let member = row.try_get::<i64, _>("member").map_err(storage)? == 1;
        let position = if member {
            ExportPosition::Member(SnapshotCursor {
                token: lease.token,
                segment_sequence: row.try_get("segment_sequence").map_err(storage)?,
                ordinal: u32::try_from(row.try_get::<i64, _>("ordinal").map_err(storage)?)
                    .map_err(storage)?,
            })
        } else {
            ExportPosition::Support(id)
        };
        let fact = bundle(backend, lease, position).await?;
        sqlx::query("UPDATE entries SET emitted=1 WHERE id=?")
            .bind(id)
            .execute(&mut *writer.graph)
            .await
            .map_err(storage)?;
        discover_entry(backend, writer.graph, &fact).await?;
        if let ExportPosition::Member(cursor) = position {
            writer
                .line(
                    "entry",
                    &EntryRecord {
                        position: cursor,
                        facts: &fact,
                    },
                    true,
                )
                .await?;
            entries += 1;
        } else {
            writer
                .line("support_entry", &json!({"facts":&*fact}), true)
                .await?;
        }
        if matches!(
            fact.entry.payload,
            EntryPayload::User { .. } | EntryPayload::PluginCommand { .. }
        )
            || (fact.execution_purpose.is_some()
                && fact.entry.id == fact.entry.message_id
                && matches!(fact.entry.payload, EntryPayload::Notice { .. }))
        {
            let through = fact.execution["current_generation"]
                .as_i64()
                .ok_or_else(|| storage("invalid archive execution"))?;
            attempts(&mut writer, lease, position, through).await?;
            rounds(&mut writer, lease, position, fact.round_upper).await?;
        }
        for source in &fact.sources {
            source_export(&mut writer, lease, position, *source).await?;
        }
        for blob in &fact.blobs {
            blob_export(&mut writer, lease, position, blob).await?;
        }
    }
    if entries != info.entry_count {
        return Err(storage("archive membership count mismatch"));
    }
    backend.cache.ensure_open()?;
    let report = ExportReport {
        entries,
        records: writer.records,
        bytes: writer.bytes,
        sha256: writer.hash.clone().finalize().into(),
    };
    writer.line("footer", &report, false).await?;
    writer.target.flush().await.map_err(storage)?;
    Ok(report)
}

async fn support_blob_export(
    writer: &mut Writer<'_, '_>,
    lease: port::HistorySnapshotLease,
    position: ExportPosition,
    descriptor: &BlobDescriptor,
) -> Result<()> {
    // A support entry was reached through the verified dependency queue. Its
    // own immutable references authorize this private range reader, while a
    // missing chunk during concurrent GC aborts the archive without a footer.
    let mut offset = 0u64;
    let mut hash = Sha256::new();
    writer
        .line("blob", &json!({"descriptor":descriptor}), true)
        .await?;
    loop {
        let bytes = {
            let _read = admission(writer.backend)?;
            let mut tx = writer
                .backend
                .reader
                .get_sqlite_connection_pool()
                .begin()
                .await
                .map_err(storage)?;
            let read_transaction = writer.backend.live.diagnostics().read_transaction();
            let entry = authorized(&mut tx, lease, position).await?;
            let reference:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_blob_references r JOIN agena_blobs b ON b.id=r.blob_id WHERE r.entry_id=? AND r.blob_id=? AND b.state='ready' AND b.expected_bytes=? AND b.digest=?)").bind(entry).bind(descriptor.id.to_string()).bind(descriptor.byte_len as i64).bind(descriptor.sha256.to_vec()).fetch_one(&mut *tx).await.map_err(sql_error)?;
            if !reference {
                return Err(KernelError::Ownership);
            }
            let bytes = if offset == descriptor.byte_len {
                Vec::new()
            } else {
                let chunk_start = offset / 131072 * 131072;
                sqlx::query_scalar::<_,Vec<u8>>("SELECT substr(body,?,?) FROM agena_blob_chunks WHERE blob_id=? AND logical_start=?").bind((offset-chunk_start+1)as i64).bind(PIECE_BYTES as i64).bind(descriptor.id.to_string()).bind(chunk_start as i64).fetch_optional(&mut *tx).await.map_err(sql_error)?.ok_or_else(||storage("archive dependency blob chunk disappeared"))?
            };
            if offset < descriptor.byte_len
                && (bytes.is_empty() || offset + bytes.len() as u64 > descriptor.byte_len)
            {
                return Err(storage("archive dependency blob range is invalid"));
            }
            tx.rollback().await.map_err(storage)?;
            read_transaction.complete();
            writer
                .backend
                .wrap_read(lease.session, bytes, PIECE_BYTES + 256)?
        };
        hash.update(&*bytes);
        writer
            .line(
                "blob_piece",
                &BlobPiece {
                    blob_id: descriptor.id,
                    byte_offset: offset,
                    bytes_hex: Hex(&bytes),
                },
                true,
            )
            .await?;
        offset += bytes.len() as u64;
        if offset == descriptor.byte_len {
            break;
        }
    }
    if offset != descriptor.byte_len || <[u8; 32]>::from(hash.finalize()) != descriptor.sha256 {
        return Err(storage("archive dependency blob checksum mismatch"));
    }
    Ok(())
}
