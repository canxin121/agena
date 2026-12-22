//! Read-only usage and performance reader for Antigravity CLI's local SQLite
//! conversation store (`~/.gemini/antigravity-cli/conversations/<native_id>.db`).
//!
//! ACP `usage_update` notifications only expose coarse `{ used, size }` window
//! counters. Antigravity persists per-generation token breakdowns (uncached
//! input, cache read/write, reasoning vs. visible output, retries), exact TTFT
//! and generation durations, and canonical model identifiers in `gen_metadata`
//! and `steps` protobuf blobs. Reading that store in read-only mode gives Agena
//! the same rich context/cost/performance telemetry as native model providers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use agena_domain::{RequestPerformance, ResolvedExternalAgent};
use agena_provider::CompletionUsage;
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

use super::policy::antigravity_app_data_dir;

/// One deduplicated LLM generation record decoded from Antigravity's local DB.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AntigravityGenerationUsage {
    pub model_id: String,
    pub display_name: Option<String>,
    pub usage: CompletionUsage,
    pub performance: Option<RequestPerformance>,
}

/// Snapshot of all deduplicated LLM generations recorded for one Antigravity session,
/// plus the active model's context window and auto-compaction policy decoded from
/// `gen_metadata` / `executor_metadata`.
#[derive(Debug, Clone, Default)]
pub(crate) struct AntigravitySessionUsageSnapshot {
    pub entries: Vec<AntigravityGenerationUsage>,
    pub context_window_tokens: Option<u32>,
    pub reserved_tokens: Option<u32>,
    pub auto_compaction_threshold_percent: Option<u8>,
}

impl AntigravitySessionUsageSnapshot {
    /// Latest generation's usage (used for live cache hit & context fallback).
    pub(crate) fn latest(&self) -> Option<&AntigravityGenerationUsage> {
        self.entries.last()
    }

    /// Second-to-last generation's usage (used to detect prompt cache drops).
    pub(crate) fn previous(&self) -> Option<&AntigravityGenerationUsage> {
        self.entries
            .len()
            .checked_sub(2)
            .and_then(|idx| self.entries.get(idx))
    }

    /// Latest generation's performance measurement, scanning backwards in case
    /// a trailing retry entry lacked timing durations.
    pub(crate) fn latest_performance(&self) -> Option<RequestPerformance> {
        self.entries
            .iter()
            .rev()
            .find_map(|entry| entry.performance)
    }
}

/// Resolve the local Antigravity conversation SQLite file for `native_id`.
pub(crate) fn antigravity_conversation_db_path(
    spec: &ResolvedExternalAgent,
    native_id: &str,
) -> Option<PathBuf> {
    let id = native_id.trim();
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id == "."
        || id == ".."
        || id.contains("..")
    {
        return None;
    }
    let app_data_dir = antigravity_app_data_dir(spec)?;
    Some(app_data_dir.join("conversations").join(format!("{id}.db")))
}

/// Read Antigravity's per-generation usage & timing records for `native_id` in
/// strict read-only mode. Returns `None` if the database does not exist, is
/// unreadable, or contains no usage records.
pub(crate) async fn read_session_usage(
    spec: &ResolvedExternalAgent,
    native_id: &str,
) -> Option<AntigravitySessionUsageSnapshot> {
    let db_path = antigravity_conversation_db_path(spec, native_id)?;
    read_session_usage_from_path(&db_path).await
}

pub(crate) async fn read_session_usage_from_path(
    db_path: &Path,
) -> Option<AntigravitySessionUsageSnapshot> {
    if !tokio::fs::try_exists(db_path).await.ok()? {
        return None;
    }
    let uri = sqlite_readonly_uri(db_path);
    let conn = Database::connect(&uri).await.ok()?;
    let _ = conn
        .execute_unprepared("PRAGMA busy_timeout = 100; PRAGMA query_only = ON;")
        .await;

    let mut entries = Vec::new();
    let mut seen_response_ids = HashSet::new();
    let mut context_window_tokens: Option<u32> = None;
    let mut reserved_tokens: Option<u32> = None;
    let mut auto_compaction_threshold_percent: Option<u8> = None;

    if let Ok(rows) = conn
        .query_all(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT data FROM gen_metadata ORDER BY rowid ASC",
        ))
        .await
    {
        for row in rows {
            let Ok(blob) = row.try_get_by_index::<Vec<u8>>(0) else {
                continue;
            };
            if let Some(window) =
                decode_gen_metadata_blob(&blob, &mut entries, &mut seen_response_ids)
            {
                context_window_tokens = Some(window);
            }
        }
    }

    // Retry usages can also appear on `steps.metadata` (field 28). Include any
    // response IDs not already counted from `gen_metadata`.
    if let Ok(rows) = conn
        .query_all(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT metadata FROM steps ORDER BY rowid ASC",
        ))
        .await
    {
        for row in rows {
            let Ok(blob) = row.try_get_by_index::<Vec<u8>>(0) else {
                continue;
            };
            decode_step_retry_usages(&blob, &mut entries, &mut seen_response_ids);
        }
    }

    // Latest executor_metadata carries model context window (10.1.6) plus
    // compaction/budget settings (10.2.11 reserved tokens, 10.2.16 trigger %).
    if let Ok(Some(row)) = conn
        .query_one(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT data FROM executor_metadata ORDER BY rowid DESC LIMIT 1",
        ))
        .await
        && let Ok(blob) = row.try_get_by_index::<Vec<u8>>(0)
    {
        let exec = decode_executor_metadata_blob(&blob);
        if context_window_tokens.is_none() {
            context_window_tokens = exec.context_window_tokens;
        }
        reserved_tokens = exec.reserved_tokens;
        auto_compaction_threshold_percent = exec.auto_compaction_threshold_percent;
    }

    let _ = conn.close().await;

    (!entries.is_empty() || context_window_tokens.is_some()).then_some(
        AntigravitySessionUsageSnapshot {
            entries,
            context_window_tokens,
            reserved_tokens,
            auto_compaction_threshold_percent,
        },
    )
}

fn sqlite_readonly_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 24);
    encoded.push_str("sqlite://");
    for ch in raw.chars() {
        match ch {
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            '%' => encoded.push_str("%25"),
            _ => encoded.push(ch),
        }
    }
    encoded.push_str("?mode=ro");
    encoded
}

// ---------------------------------------------------------------------------
// Minimal wire-level protobuf decoder (no external proto schema required)
// ---------------------------------------------------------------------------

enum WireValue<'a> {
    Varint(u64),
    Fixed64,
    Bytes(&'a [u8]),
    Fixed32,
}

struct ProtoCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtoCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() {
            let byte = self.buf[self.pos];
            self.pos += 1;
            value |= u64::from(byte & 0x7f).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        None
    }

    fn next_field(&mut self) -> Option<(u32, WireValue<'a>)> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let tag = self.read_varint()?;
        let field_number = u32::try_from(tag >> 3).ok()?;
        let wire_type = (tag & 0x07) as u8;
        let value = match wire_type {
            0 => WireValue::Varint(self.read_varint()?),
            1 => {
                let end = self.pos.checked_add(8)?;
                if end > self.buf.len() {
                    return None;
                }
                self.pos = end;
                WireValue::Fixed64
            }
            2 => {
                let len = usize::try_from(self.read_varint()?).ok()?;
                let end = self.pos.checked_add(len)?;
                let slice = self.buf.get(self.pos..end)?;
                self.pos = end;
                WireValue::Bytes(slice)
            }
            5 => {
                let end = self.pos.checked_add(4)?;
                if end > self.buf.len() {
                    return None;
                }
                self.pos = end;
                WireValue::Fixed32
            }
            _ => return None,
        };
        Some((field_number, value))
    }
}

#[derive(Default)]
struct DecodedUsageProto {
    model_enum: Option<u64>,
    uncached_input: u64,
    raw_output: u64,
    cache_creation: u64,
    cache_read: u64,
    reasoning: u64,
    visible_output: Option<u64>,
    response_id: Option<String>,
}

impl DecodedUsageProto {
    fn has_tokens(&self) -> bool {
        self.uncached_input > 0
            || self.raw_output > 0
            || self.cache_creation > 0
            || self.cache_read > 0
            || self.reasoning > 0
    }

    fn to_completion_usage(&self, performance: Option<RequestPerformance>) -> CompletionUsage {
        let reasoning_tokens = self.reasoning.min(self.raw_output.max(self.reasoning));
        let output_tokens = if let Some(visible) = self.visible_output {
            visible
        } else {
            self.raw_output.saturating_sub(reasoning_tokens)
        };
        CompletionUsage {
            input_tokens: self.uncached_input,
            output_tokens,
            reasoning_tokens,
            cache_write_tokens: self.cache_creation,
            cache_read_tokens: self.cache_read,
            requests: 1,
            request_performance: performance,
            ..Default::default()
        }
    }

    fn generated_tokens(&self) -> u64 {
        let visible = self
            .visible_output
            .unwrap_or_else(|| self.raw_output.saturating_sub(self.reasoning));
        visible.saturating_add(self.reasoning)
    }
}

fn decode_usage_proto(bytes: &[u8]) -> DecodedUsageProto {
    let mut cursor = ProtoCursor::new(bytes);
    let mut out = DecodedUsageProto::default();
    while let Some((field, value)) = cursor.next_field() {
        match (field, value) {
            (1, WireValue::Varint(v)) => out.model_enum = Some(v),
            (2, WireValue::Varint(v)) => out.uncached_input = v,
            (3, WireValue::Varint(v)) => out.raw_output = v,
            (4, WireValue::Varint(v)) => out.cache_creation = v,
            (5, WireValue::Varint(v)) => out.cache_read = v,
            (9, WireValue::Varint(v)) => out.reasoning = v,
            (10, WireValue::Varint(v)) => out.visible_output = Some(v),
            (7 | 11 | 12, WireValue::Bytes(raw)) if out.response_id.is_none() => {
                if let Ok(text) = std::str::from_utf8(raw) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        out.response_id = Some(trimmed.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Decodes a `google.protobuf.Duration` (`{ 1: seconds, 2: nanos }`) into milliseconds.
fn decode_duration_ms(bytes: &[u8]) -> Option<u64> {
    let mut cursor = ProtoCursor::new(bytes);
    let mut seconds: i64 = 0;
    let mut nanos: i64 = 0;
    let mut saw_any = false;
    while let Some((field, value)) = cursor.next_field() {
        match (field, value) {
            (1, WireValue::Varint(v)) => {
                seconds = v as i64;
                saw_any = true;
            }
            (2, WireValue::Varint(v)) => {
                nanos = v as i64;
                saw_any = true;
            }
            _ => {}
        }
    }
    if !saw_any || seconds < 0 || nanos < 0 {
        return None;
    }
    let ms = seconds.checked_mul(1_000)?.checked_add(nanos / 1_000_000)?;
    u64::try_from(ms).ok()
}

fn build_performance(
    ttft_ms: Option<u64>,
    generation_ms: Option<u64>,
    generated_tokens: u64,
) -> Option<RequestPerformance> {
    let duration_ms = match (ttft_ms, generation_ms) {
        (Some(ttft), Some(gen_ms)) => ttft.saturating_add(gen_ms),
        (Some(ttft), None) => ttft,
        (None, Some(gen_ms)) => gen_ms,
        (None, None) => return None,
    };
    if duration_ms == 0 {
        return None;
    }
    Some(RequestPerformance {
        duration_ms,
        ttft_ms,
        generation_ms: generation_ms.filter(|ms| *ms > 0),
        generated_tokens: (generated_tokens > 0).then_some(generated_tokens),
    })
}

#[derive(Default)]
struct DecodedExecutorMetadata {
    context_window_tokens: Option<u32>,
    reserved_tokens: Option<u32>,
    auto_compaction_threshold_percent: Option<u8>,
}

/// Decodes the model context window (field 6) from Antigravity's model config
/// protobuf message (`gen_metadata` field 3 or `executor_metadata` field 10.1).
fn decode_model_config_context_window(bytes: &[u8]) -> Option<u32> {
    let mut cursor = ProtoCursor::new(bytes);
    while let Some((field, value)) = cursor.next_field() {
        if field == 6
            && let WireValue::Varint(v) = value
            && v > 0
            && let Ok(tokens) = u32::try_from(v)
        {
            return Some(tokens);
        }
    }
    None
}

/// Decodes context window and compaction/budget settings from `executor_metadata`:
/// - field `10` -> field `1` -> field `6`: context window tokens (e.g. `262144`)
/// - field `10` -> field `2` -> field `11`: reserved headroom tokens (e.g. `32768`)
/// - field `10` -> field `2` -> field `16`: auto-compaction trigger percent (e.g. `80`)
fn decode_executor_metadata_blob(bytes: &[u8]) -> DecodedExecutorMetadata {
    let mut out = DecodedExecutorMetadata::default();
    let mut cursor = ProtoCursor::new(bytes);
    while let Some((field, value)) = cursor.next_field() {
        if field != 10 {
            continue;
        }
        let WireValue::Bytes(config_raw) = value else {
            continue;
        };
        let mut cfg_cursor = ProtoCursor::new(config_raw);
        while let Some((cfg_field, cfg_val)) = cfg_cursor.next_field() {
            match (cfg_field, cfg_val) {
                (1, WireValue::Bytes(model_raw)) => {
                    if let Some(window) = decode_model_config_context_window(model_raw) {
                        out.context_window_tokens = Some(window);
                    }
                }
                (2, WireValue::Bytes(budget_raw)) => {
                    let mut budget_cursor = ProtoCursor::new(budget_raw);
                    while let Some((bf, bv)) = budget_cursor.next_field() {
                        match (bf, bv) {
                            (11, WireValue::Varint(v)) if v > 0 => {
                                out.reserved_tokens = u32::try_from(v).ok();
                            }
                            (16, WireValue::Varint(v)) if (1..=100).contains(&v) => {
                                out.auto_compaction_threshold_percent = Some(v as u8);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn decode_gen_metadata_blob(
    bytes: &[u8],
    entries: &mut Vec<AntigravityGenerationUsage>,
    seen_response_ids: &mut HashSet<String>,
) -> Option<u32> {
    let mut cursor = ProtoCursor::new(bytes);
    let mut primary_usage: Option<DecodedUsageProto> = None;
    let mut retry_usages: Vec<DecodedUsageProto> = Vec::new();
    let mut ttft_ms: Option<u64> = None;
    let mut generation_ms: Option<u64> = None;
    let mut model_id: Option<String> = None;
    let mut display_name: Option<String> = None;
    let mut context_window_tokens: Option<u32> = None;

    while let Some((field, value)) = cursor.next_field() {
        match (field, value) {
            (3, WireValue::Bytes(raw)) => {
                if let Some(window) = decode_model_config_context_window(raw) {
                    context_window_tokens = Some(window);
                }
            }
            (4, WireValue::Bytes(raw)) => {
                primary_usage = Some(decode_usage_proto(raw));
            }
            (11, WireValue::Bytes(raw)) => {
                ttft_ms = decode_duration_ms(raw);
            }
            (12, WireValue::Bytes(raw)) => {
                generation_ms = decode_duration_ms(raw);
            }
            (17, WireValue::Bytes(raw)) => {
                retry_usages.push(decode_usage_proto(raw));
            }
            (19, WireValue::Bytes(raw)) => {
                if let Ok(text) = std::str::from_utf8(raw) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        model_id = Some(trimmed.to_owned());
                    }
                }
            }
            (21, WireValue::Bytes(raw)) => {
                if let Ok(text) = std::str::from_utf8(raw) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        display_name = Some(trimmed.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    let resolved_model = |usage: &DecodedUsageProto| -> String {
        model_id
            .clone()
            .or_else(|| display_name.clone())
            .or_else(|| usage.model_enum.map(|id| format!("antigravity-model-{id}")))
            .unwrap_or_else(|| "antigravity".to_owned())
    };

    for retry in retry_usages {
        if !retry.has_tokens() {
            continue;
        }
        if let Some(ref rid) = retry.response_id
            && !seen_response_ids.insert(rid.clone())
        {
            continue;
        }
        entries.push(AntigravityGenerationUsage {
            model_id: resolved_model(&retry),
            display_name: display_name.clone(),
            usage: retry.to_completion_usage(None),
            performance: None,
        });
    }

    if let Some(primary) = primary_usage
        && primary.has_tokens()
    {
        if let Some(ref rid) = primary.response_id
            && !seen_response_ids.insert(rid.clone())
        {
            return context_window_tokens;
        }
        let performance = build_performance(ttft_ms, generation_ms, primary.generated_tokens());
        entries.push(AntigravityGenerationUsage {
            model_id: resolved_model(&primary),
            display_name,
            usage: primary.to_completion_usage(performance),
            performance,
        });
    }

    context_window_tokens
}

fn decode_step_retry_usages(
    bytes: &[u8],
    entries: &mut Vec<AntigravityGenerationUsage>,
    seen_response_ids: &mut HashSet<String>,
) {
    let mut cursor = ProtoCursor::new(bytes);
    while let Some((field, value)) = cursor.next_field() {
        if field == 28
            && let WireValue::Bytes(raw) = value
        {
            let retry = decode_usage_proto(raw);
            if !retry.has_tokens() {
                continue;
            }
            if let Some(ref rid) = retry.response_id
                && !seen_response_ids.insert(rid.clone())
            {
                continue;
            }
            let model_id = retry
                .model_enum
                .map(|id| format!("antigravity-model-{id}"))
                .unwrap_or_else(|| "antigravity".to_owned());
            entries.push(AntigravityGenerationUsage {
                model_id,
                display_name: None,
                usage: retry.to_completion_usage(None),
                performance: None,
            });
        }
    }
}

/// Infer a provider ID for Agena's pricing table from an Antigravity model ID.
pub(crate) fn pricing_provider_for_model(model_id: &str) -> &'static str {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("claude")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
    {
        "anthropic"
    } else if lower.contains("gpt")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        "openai"
    } else if lower.contains("gemini") || lower.contains("neon") || lower.contains("carbon") {
        "google"
    } else {
        "antigravity"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    fn encode_varint_field(field: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint(u64::from(field) << 3, out);
        encode_varint(v, out);
    }

    fn encode_bytes_field(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
        encode_varint((u64::from(field) << 3) | 2, out);
        encode_varint(bytes.len() as u64, out);
        out.extend_from_slice(bytes);
    }

    fn encode_duration(secs: u64, nanos: u64) -> Vec<u8> {
        let mut buf = Vec::new();
        encode_varint_field(1, secs, &mut buf);
        encode_varint_field(2, nanos, &mut buf);
        buf
    }

    fn encode_usage(
        uncached_input: u64,
        raw_output: u64,
        cache_write: u64,
        cache_read: u64,
        reasoning: u64,
        visible_output: u64,
        response_id: &str,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        encode_varint_field(1, 1532, &mut buf);
        encode_varint_field(2, uncached_input, &mut buf);
        encode_varint_field(3, raw_output, &mut buf);
        encode_varint_field(4, cache_write, &mut buf);
        encode_varint_field(5, cache_read, &mut buf);
        encode_varint_field(9, reasoning, &mut buf);
        encode_varint_field(10, visible_output, &mut buf);
        encode_bytes_field(11, response_id.as_bytes(), &mut buf);
        buf
    }

    #[tokio::test]
    async fn reads_antigravity_sqlite_gen_metadata_and_deduplicates_retries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("conv-123.db");
        let create_uri = format!("sqlite://{}?mode=rwc", db_path.display());
        let conn = Database::connect(&create_uri).await.expect("connect");
        conn.execute_unprepared(
            "CREATE TABLE gen_metadata (data BLOB); CREATE TABLE steps (metadata BLOB);",
        )
        .await
        .expect("create tables");

        // Generation 1: primary usage + TTFT 4353ms + gen 40199ms + retry usage
        let mut gen1 = Vec::new();
        let primary1 = encode_usage(2973, 4791, 120, 79831, 2558, 2233, "resp-1");
        let retry1 = encode_usage(500, 100, 0, 1000, 20, 80, "resp-retry-1");
        encode_bytes_field(4, &primary1, &mut gen1);
        encode_bytes_field(11, &encode_duration(4, 353_000_000), &mut gen1);
        encode_bytes_field(12, &encode_duration(40, 199_000_000), &mut gen1);
        encode_bytes_field(17, &retry1, &mut gen1);
        encode_bytes_field(19, b"gemini-4-neon", &mut gen1);
        encode_bytes_field(21, b"Gemini Neon (High)", &mut gen1);

        // Step metadata containing duplicate of resp-retry-1 and one new retry resp-retry-2
        let mut step1 = Vec::new();
        let retry2 = encode_usage(300, 50, 0, 0, 10, 40, "resp-retry-2");
        encode_bytes_field(28, &retry1, &mut step1);
        encode_bytes_field(28, &retry2, &mut step1);

        conn.execute(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO gen_metadata (data) VALUES (?)",
            [gen1.into()],
        ))
        .await
        .expect("insert gen_metadata");
        conn.execute(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO steps (metadata) VALUES (?)",
            [step1.into()],
        ))
        .await
        .expect("insert steps");
        conn.close().await.expect("close");

        let snapshot = read_session_usage_from_path(&db_path)
            .await
            .expect("snapshot");
        // retry1 + primary1 + retry2 (duplicate retry1 skipped)
        assert_eq!(snapshot.entries.len(), 3);

        let primary = &snapshot.entries[1];
        assert_eq!(primary.model_id, "gemini-4-neon");
        assert_eq!(primary.display_name.as_deref(), Some("Gemini Neon (High)"));
        assert_eq!(primary.usage.input_tokens, 2973);
        assert_eq!(primary.usage.cache_read_tokens, 79831);
        assert_eq!(primary.usage.cache_write_tokens, 120);
        assert_eq!(primary.usage.output_tokens, 2233);
        assert_eq!(primary.usage.reasoning_tokens, 2558);

        let perf = snapshot.latest_performance().expect("performance");
        assert_eq!(perf.ttft_ms, Some(4353));
        assert_eq!(perf.generation_ms, Some(40199));
        assert_eq!(perf.duration_ms, 44552);
        assert_eq!(perf.generated_tokens, Some(4791));
        assert!(perf.tokens_per_second().unwrap() > 119.0);
    }

    #[test]
    fn rejects_path_traversal_in_native_session_id() {
        let spec = ResolvedExternalAgent {
            id: agena_domain::ExternalAgent::Antigravity,
            name: "Antigravity".into(),
            builtin: true,
            command: "agy".into(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            client_tools: false,
            writable_paths: Vec::new(),
        };
        assert!(antigravity_conversation_db_path(&spec, "../secret").is_none());
        assert!(antigravity_conversation_db_path(&spec, "a/b").is_none());
        assert!(antigravity_conversation_db_path(&spec, "").is_none());
    }

    #[tokio::test]
    async fn decodes_context_window_and_auto_compaction_from_executor_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("conv-ctx.db");
        let create_uri = format!("sqlite://{}?mode=rwc", db_path.display());
        let conn = Database::connect(&create_uri).await.expect("connect");
        conn.execute_unprepared(
            "CREATE TABLE gen_metadata (data BLOB); \
             CREATE TABLE steps (metadata BLOB); \
             CREATE TABLE executor_metadata (data BLOB);",
        )
        .await
        .expect("create tables");

        // executor_metadata: 10 -> { 1: { 6: 262144 }, 2: { 11: 32768, 16: 80 } }
        let mut model_cfg = Vec::new();
        encode_varint_field(6, 262_144, &mut model_cfg);
        let mut budget_cfg = Vec::new();
        encode_varint_field(11, 32_768, &mut budget_cfg);
        encode_varint_field(16, 80, &mut budget_cfg);
        let mut exec_inner = Vec::new();
        encode_bytes_field(1, &model_cfg, &mut exec_inner);
        encode_bytes_field(2, &budget_cfg, &mut exec_inner);
        let mut exec_blob = Vec::new();
        encode_bytes_field(10, &exec_inner, &mut exec_blob);

        conn.execute(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO executor_metadata (data) VALUES (?)",
            [exec_blob.into()],
        ))
        .await
        .expect("insert executor_metadata");
        conn.close().await.expect("close");

        let snapshot = read_session_usage_from_path(&db_path)
            .await
            .expect("snapshot");
        assert_eq!(snapshot.context_window_tokens, Some(262_144));
        assert_eq!(snapshot.reserved_tokens, Some(32_768));
        assert_eq!(snapshot.auto_compaction_threshold_percent, Some(80));
    }
}
