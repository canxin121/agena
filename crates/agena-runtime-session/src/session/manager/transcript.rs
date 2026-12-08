use super::discovery_cursor::{continuation, resume};
use super::*;
use agena_domain::{ContentField, ContentId, ContentKind};
use agena_plugin_host::sdk::host_api::{
    HostSessionReadDirection, HostSessionReadRequest, HostSessionSearchRequest,
};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SEARCH_SCAN_BYTES: usize = 512 * 1024;
const SEARCH_CHUNK_BYTES: usize = 32 * 1024;
const SEARCH_MAX_SESSIONS: usize = 8;
pub(super) const READ_ENTRY_BYTES: usize = 2048;
const MAX_QUERY_BYTES: usize = 256;

#[derive(Clone, Copy, Serialize, Deserialize)]
enum SearchPosition {
    Sessions(Option<SessionSummaryCursor>),
    Entries {
        session: SessionId,
        summary: Option<SessionSummaryCursor>,
        entry: Option<EntryId>,
        text: Option<TextCursor>,
    },
}

enum Match {
    Hit {
        snippet: String,
        start: u64,
        offset: u64,
    },
    Continue(TextCursor),
    Miss,
}

fn project_for_history(ancestry: &[ManagementAncestor]) -> Option<i64> {
    let project = ancestry.first()?.workspace_id?;
    ancestry
        .iter()
        .all(|row| row.workspace_id == Some(project) && row.owner.is_none() && !row.excluded_scope)
        .then_some(project)
}

fn unavailable_target() -> AppError {
    AppError::Config("session is not available in this transcript scope".into())
}

fn transcript_error(error: KernelError) -> KernelError {
    match error {
        KernelError::Ownership | KernelError::NotFound(_) => KernelError::Conflict(
            "session or entry is no longer retained in this transcript".into(),
        ),
        KernelError::ContentReset => KernelError::Conflict(
            "byte offset exceeds the retained text or its cursor has changed".into(),
        ),
        other => other,
    }
}

fn floor_boundary(text: &str, position: usize) -> usize {
    agena_domain::text::truncate_utf8_prefix(text, position).retained_bytes
}

fn utf8_prefix(bytes: &[u8]) -> Result<&str, AppError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|error| AppError::Internal(error.to_string()))
        }
        Err(_) => Err(AppError::Config(
            "byte_offset must be on a UTF-8 character boundary".into(),
        )),
    }
}

fn match_snippet(pattern: &Regex, text: &str, base: u64) -> Option<Match> {
    let found = pattern.find(text)?;
    let start = floor_boundary(text, found.start().saturating_sub(120));
    let end = floor_boundary(text, (found.end() + 160).min(text.len()));
    Some(Match::Hit {
        snippet: text[start..end].to_owned(),
        start: base + start as u64,
        offset: base + found.start() as u64,
    })
}

fn identify(entry: &EntryView) -> Value {
    let user = matches!(entry.payload, EntryPayload::User { .. });
    json!({
        "entry_id": entry.id.get(),
        "message_id": entry.message_id.get(),
        "run_id": if user { entry.id } else { entry.response_entry_id.unwrap_or(entry.id) }.get(),
        "role": if user { "user" } else { "assistant" },
        "created_at_ms": entry.created_at_ms,
    })
}

impl SessionManager {
    async fn transcript_project(&self, session: SessionId) -> Result<Option<i64>, AppError> {
        let reader = &self.kernel().reader;
        let ancestors = read_with_busy_retry(session, "transcript scope", || async {
            reader
                .management_ancestry(session)
                .await
                .map_err(transcript_error)
        })
        .await?;
        Ok(project_for_history(&ancestors))
    }

    async fn transcript_visible(
        &self,
        source: SessionId,
        project: Option<i64>,
        target: SessionId,
    ) -> Result<bool, AppError> {
        if source == target {
            return Ok(true);
        }
        let Some(project) = project else {
            return Ok(false);
        };
        match self.transcript_project(target).await {
            Ok(target_project) => Ok(target_project == Some(project)),
            Err(AppError::Config(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn transcript_page(
        &self,
        session: SessionId,
        position: TranscriptPosition,
        limit: usize,
    ) -> Result<ReadView<TranscriptPage>, AppError> {
        let reader = &self.kernel().reader;
        read_with_busy_retry(session, "plain-text transcript", || async {
            reader
                .transcript_page(session, position, limit)
                .await
                .map_err(transcript_error)
        })
        .await
    }

    async fn transcript_range(
        &self,
        session: SessionId,
        content: ContentId,
        cursor: Option<TextCursor>,
        limit: usize,
    ) -> Result<ReadView<TextRange>, AppError> {
        let reader = &self.kernel().reader;
        read_with_busy_retry(session, "transcript text", || async {
            match reader.text_range(session, content, cursor, limit).await {
                Err(KernelError::ContentGap { retained_start, .. }) => {
                    let epoch = match cursor {
                        Some(cursor) => cursor.epoch,
                        None => reader.watch_content(session, content).await?.head()?.epoch,
                    };
                    let retained = TextCursor {
                        content,
                        epoch,
                        offset: retained_start,
                    };
                    reader
                        .text_range(session, content, Some(retained), limit)
                        .await
                        .map_err(transcript_error)
                }
                result => result.map_err(transcript_error),
            }
        })
        .await
    }

    async fn search_transcript_entry(
        &self,
        session: SessionId,
        entry: &EntryView,
        pattern: &Regex,
        mut cursor: Option<TextCursor>,
        remaining: &mut usize,
    ) -> Result<Match, AppError> {
        match &entry.payload {
            EntryPayload::User { document, .. } => {
                let text = document.text();
                *remaining = remaining.saturating_sub(text.len().max(4096));
                Ok(match_snippet(pattern, &text, 0).unwrap_or(Match::Miss))
            }
            EntryPayload::Text { content_id } => {
                let mut buffer = String::new();
                loop {
                    let range = self
                        .transcript_range(session, *content_id, cursor, SEARCH_CHUNK_BYTES)
                        .await?;
                    if cursor.is_some_and(|cursor| cursor.offset != range.start) {
                        buffer.clear();
                    }
                    let start = range.start - buffer.len() as u64;
                    let text = utf8_prefix(&range.bytes)?;
                    *remaining = remaining.saturating_sub(text.len().max(4096));
                    buffer.push_str(text);
                    if let Some(found) = match_snippet(pattern, &buffer, start) {
                        return Ok(found);
                    }
                    if !range.has_more {
                        return Ok(Match::Miss);
                    }
                    if text.is_empty() {
                        return Err(AppError::Internal(
                            "transcript text cursor cannot advance".into(),
                        ));
                    }
                    // A folded Unicode scalar may use up to four bytes. Keep
                    // enough context for matches spanning any chunk boundary.
                    let keep = MAX_QUERY_BYTES * 4;
                    let tail = floor_boundary(&buffer, buffer.len().saturating_sub(keep));
                    if *remaining == 0 {
                        return Ok(Match::Continue(TextCursor {
                            offset: start + tail as u64,
                            ..range.next
                        }));
                    }
                    buffer.drain(..tail);
                    cursor = Some(TextCursor {
                        offset: range.start + text.len() as u64,
                        ..range.next
                    });
                }
            }
            _ => Err(AppError::Internal(
                "unexpected entry in the plain-text transcript".into(),
            )),
        }
    }

    /// Searches persisted transcript messages and tool outputs across a session.
    pub fn search_session_transcript(
        &self,
        source: i64,
        request: HostSessionSearchRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, AppError>> {
        Box::pin(self.search_session_transcript_boxed(source, request))
    }

    async fn search_session_transcript_boxed(
        &self,
        source: i64,
        request: HostSessionSearchRequest,
    ) -> Result<Value, AppError> {
        let source = session_id(source)?;
        let query = request.query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(AppError::Config(
                "query must contain 1–256 UTF-8 bytes".into(),
            ));
        }
        let limit = request.limit.unwrap_or(10).clamp(1, 20);
        let pattern = RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .build()
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let project = self.transcript_project(source).await?;
        let explicit = request.session_id.map(session_id).transpose()?;
        if let Some(target) = explicit
            && !self.transcript_visible(source, project, target).await?
        {
            return Err(unavailable_target());
        }
        let target = explicit.or(project.is_none().then_some(source));
        let reader = &self.kernel().reader;
        let scope = json!({
            "operation": "session.search", "kernel": reader.epoch(), "source": source,
            "project": project, "target": target, "query": query,
        });
        let initial = match target {
            Some(session) => SearchPosition::Entries {
                session,
                summary: None,
                entry: None,
                text: None,
            },
            None => SearchPosition::Sessions(None),
        };
        let mut position = Some(resume(&request.cursor, &scope)?.unwrap_or(initial));
        let mut remaining = SEARCH_SCAN_BYTES;
        let mut sessions = 0;
        let mut checked_target = explicit;
        let mut hits = Vec::new();
        while let Some(current) = position {
            if remaining == 0 || hits.len() == limit {
                break;
            }
            match current {
                SearchPosition::Sessions(before) => {
                    if sessions == SEARCH_MAX_SESSIONS {
                        break;
                    }
                    let page = read_with_busy_retry(source, "transcript sessions", || {
                        reader.query_summaries(SummaryQuery {
                            workspace_id: project,
                            exclude_bot_owned: true,
                            exclude_subagents: true,
                            before,
                            limit: 1,
                            ..Default::default()
                        })
                    })
                    .await?;
                    let Some(next) = page.sessions.first() else {
                        position = None;
                        break;
                    };
                    sessions += 1;
                    position = if self.transcript_visible(source, project, next.id).await? {
                        checked_target = Some(next.id);
                        Some(SearchPosition::Entries {
                            session: next.id,
                            summary: page.next,
                            entry: None,
                            text: None,
                        })
                    } else {
                        page.next.map(|next| SearchPosition::Sessions(Some(next)))
                    };
                }
                SearchPosition::Entries {
                    session,
                    summary,
                    entry,
                    text,
                } => {
                    if checked_target != Some(session) {
                        if !self.transcript_visible(source, project, session).await? {
                            return Err(unavailable_target());
                        }
                        checked_target = Some(session);
                    }
                    let window = match (entry, text) {
                        (Some(entry), Some(_)) => TranscriptPosition::AtOrBefore(entry),
                        (Some(entry), None) => TranscriptPosition::Before(entry),
                        (None, _) => TranscriptPosition::Latest,
                    };
                    let page = self.transcript_page(session, window, 12).await?;
                    let mut entries = page.entries.iter().rev().peekable();
                    position = summary.map(|next| SearchPosition::Sessions(Some(next)));
                    if text.is_some() && entries.peek().map(|row| row.id) != entry {
                        return Err(AppError::Config(
                            "search cursor's text entry is no longer available".into(),
                        ));
                    }
                    while let Some(row) = entries.next() {
                        let cursor = if Some(row.id) == entry { text } else { None };
                        match self
                            .search_transcript_entry(session, row, &pattern, cursor, &mut remaining)
                            .await?
                        {
                            Match::Hit {
                                snippet,
                                start,
                                offset,
                            } => {
                                let mut hit = identify(row);
                                hit["session_id"] = json!(session.get());
                                hit["snippet"] = json!(snippet);
                                hit["snippet_byte_offset"] = json!(start);
                                hit["match_byte_offset"] = json!(offset);
                                hits.push(hit);
                            }
                            Match::Continue(cursor) => {
                                position = Some(SearchPosition::Entries {
                                    session,
                                    summary,
                                    entry: Some(row.id),
                                    text: Some(cursor),
                                });
                                break;
                            }
                            Match::Miss => {}
                        }
                        let more = entries.peek().is_some() || page.has_more;
                        if more {
                            position = Some(SearchPosition::Entries {
                                session,
                                summary,
                                entry: Some(row.id),
                                text: None,
                            });
                        } else {
                            position = summary.map(|next| SearchPosition::Sessions(Some(next)));
                        }
                        if remaining == 0 || hits.len() == limit {
                            break;
                        }
                    }
                }
            }
        }
        Ok(json!({
            "hits": hits,
            "search_scope": if target.is_some() { "session" } else { "project" },
            "session_id": target.map(SessionId::get),
            "has_more": position.is_some(),
            "next_cursor": position.map(|p| continuation(&scope, &p)).transpose()?,
            "untrusted_data": true,
        }))
    }

    async fn read_transcript_entry(
        &self,
        session: SessionId,
        entry: &EntryView,
        offset: Option<u64>,
    ) -> Result<Value, AppError> {
        let mut output = identify(entry);
        let (text, start, has_more) = match &entry.payload {
            EntryPayload::User { document, .. } => {
                text_page(&document.text(), offset.unwrap_or_default())?
            }
            EntryPayload::Text { content_id } => {
                self.read_transcript_content(session, *content_id, offset)
                    .await?
            }
            _ => {
                return Err(AppError::Internal(
                    "unexpected entry in the plain-text transcript".into(),
                ));
            }
        };
        output["byte_offset"] = json!(start);
        output["next_byte_offset"] = json!(has_more.then_some(start + text.len() as u64));
        output["text"] = json!(text);
        Ok(output)
    }

    async fn read_transcript_content(
        &self,
        session: SessionId,
        content: ContentId,
        offset: Option<u64>,
    ) -> Result<(String, u64, bool), AppError> {
        let cursor = if let Some(offset) = offset.filter(|offset| *offset > 0) {
            let reader = &self.kernel().reader;
            let head = read_with_busy_retry(session, "transcript content head", || async {
                reader.watch_content(session, content).await?.head()
            })
            .await?;
            Some(TextCursor {
                content,
                epoch: head.epoch,
                offset,
            })
        } else {
            None
        };
        let range = self
            .transcript_range(session, content, cursor, READ_ENTRY_BYTES)
            .await?;
        if offset.is_some_and(|offset| range.start != offset) {
            return Err(AppError::Config(format!(
                "text is retained from byte offset {}",
                range.start
            )));
        }
        let text = utf8_prefix(&range.bytes)?;
        Ok((
            text.to_owned(),
            range.start,
            range.has_more || text.len() < range.bytes.len(),
        ))
    }

    async fn read_transcript_tool_result(
        &self,
        session: SessionId,
        entry: &EntryView,
        tool_id: ToolId,
        offset: u64,
    ) -> Result<Value, AppError> {
        use crate::session::kernel::input::tool_result::{
            model_invocation, model_raw_output, root_json_field, shell_result,
        };

        let reader = &self.kernel().reader;
        let tool = read_with_busy_retry(session, "transcript tool result", || async {
            reader
                .tool(session, tool_id)
                .await
                .map_err(transcript_error)
        })
        .await?;
        let result = tool.result.as_ref().ok_or_else(unreadable_result)?;
        if result.get("capture_error").is_some() {
            return Err(unreadable_result());
        }
        let raw = result.get("raw_output");
        let root = raw
            .and_then(|raw| raw.get("fields"))
            .map(Vec::<ContentField>::deserialize)
            .transpose()?
            .unwrap_or_default()
            .into_iter()
            .find(root_json_field);
        let protocol = result.get("tool_api_response");
        let text = protocol
            .and_then(|response| response.get("output_text"))
            .and_then(Value::as_str)
            .or_else(|| result.get("output_text").and_then(Value::as_str));
        let source = if let Some(root) = &root {
            Some(root.resource.resource_id)
        } else if protocol.is_some() && text.is_none_or(str::is_empty) {
            result
                .get("tool_api_content")
                .map(ContentId::deserialize)
                .transpose()?
                .or_else(|| sole_tool_text(&tool))
        } else if raw.is_none()
            && protocol.is_none()
            && text.is_none()
            && !shell_result(result, &tool.call)
        {
            sole_tool_text(&tool)
        } else {
            None
        };
        // Check both the explicit tool reference and session history
        // membership. Raw shell Log captures are never eligible here.
        if let Some(content) = source
            && !tool.outputs.iter().any(|output| {
                output.id == content && output.entry == entry.id && output.kind == ContentKind::Text
            })
        {
            return Err(unreadable_result());
        }
        let mut projection = None;
        if let Some(raw) = raw
            && let Some(invocation) = model_invocation(result, &tool.call).map_err(kernel_error)?
        {
            let state = self.state_for_session(session).await?;
            let context = self.execution_context_with_state(session, &state).await?;
            let executor = state.executor.for_session_context_async(&context).await;
            if executor.has_registered_tool(&invocation) {
                let head = if let Some(root) = &root {
                    let content = root.resource.resource_id;
                    Some(
                        read_with_busy_retry(session, "tool result head", || async {
                            reader.watch_content(session, content).await?.head()
                        })
                        .await?,
                    )
                } else {
                    None
                };
                let (mut raw, _) = model_raw_output(
                    reader,
                    session,
                    raw,
                    head.as_deref(),
                    shell_result(result, &tool.call),
                )
                .await
                .map_err(kernel_error)?;
                raw.attachments.clear();
                projection = executor
                    .render_plugin_tool_result(&invocation, &raw)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "tool result projection is unavailable");
                        unreadable_result()
                    })?
                    .and_then(|rendered| rendered.model);
            }
        }
        let (text, start, has_more, format) = if let Some(text) = &projection {
            let (text, start, more) = text_page(text, offset)?;
            (text, start, more, "plain")
        } else if let Some(content) = source {
            let (text, start, more) = self
                .read_transcript_content(session, content, Some(offset))
                .await?;
            (
                text,
                start,
                more,
                if root.is_some() { "json" } else { "plain" },
            )
        } else if let Some(payload) = raw.and_then(|raw| raw.get("payload")) {
            let (text, start, more) = text_page(&serde_json::to_string(payload)?, offset)?;
            (text, start, more, "json")
        } else if let Some(text) = text.filter(|text| !text.is_empty()) {
            let (text, start, more) = text_page(text, offset)?;
            (text, start, more, "plain")
        } else if raw.is_none()
            && protocol.is_none()
            && tool.execution_kind == ToolExecutionKind::Runtime
            && tool.phase == ToolPhase::Succeeded
        {
            let (text, start, more) = text_page(&serde_json::to_string(result)?, offset)?;
            (text, start, more, "json")
        } else {
            return Err(unreadable_result());
        };
        let mut page = identify(entry);
        page["content_id"] = json!(source.filter(|_| projection.is_none()));
        page["format"] = json!(format);
        page["byte_offset"] = json!(start);
        page["has_more"] = json!(has_more);
        page["next_byte_offset"] = json!(has_more.then_some(start + text.len() as u64));
        page["text"] = json!(text);
        Ok(page)
    }

    /// Reads a paginated slice of persisted transcript entries for a session.
    pub fn read_session_transcript(
        &self,
        source: i64,
        request: HostSessionReadRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, AppError>> {
        Box::pin(self.read_session_transcript_boxed(source, request))
    }

    async fn read_session_transcript_boxed(
        &self,
        source: i64,
        request: HostSessionReadRequest,
    ) -> Result<Value, AppError> {
        use HostSessionReadDirection::{After, Around, Before};

        let source = session_id(source)?;
        let session = request
            .session_id
            .map(session_id)
            .transpose()?
            .unwrap_or(source);
        if source != session {
            let project = self.transcript_project(source).await?;
            if !self.transcript_visible(source, project, session).await? {
                return Err(unavailable_target());
            }
        }
        let entry = request.entry_id.map(entry_id).transpose()?;
        let limit = request.limit.unwrap_or(7).clamp(1, 12);
        let mut entries = Vec::new();
        let mut before = None;
        let mut after = None;
        if let Some(offset) = request.byte_offset {
            let anchor = entry
                .filter(|_| request.direction == Around)
                .ok_or_else(|| {
                    AppError::Config("byte_offset requires entry_id and direction around".into())
                })?;
            let window = self
                .transcript_page(session, TranscriptPosition::AtOrBefore(anchor), 1)
                .await?;
            let page = if let Some(row) = window.entries.first().filter(|row| row.id == anchor) {
                self.read_transcript_entry(session, row, Some(offset))
                    .await?
            } else {
                if source != session {
                    return Err(unreadable_result());
                }
                let row = read_with_busy_retry(session, "transcript tool entry", || async {
                    self.kernel()
                        .reader
                        .entry(session, anchor)
                        .await
                        .map_err(transcript_error)
                })
                .await?;
                if row.origin_session_id != source {
                    return Err(unreadable_result());
                }
                let EntryPayload::Tool { tool_id } = row.payload else {
                    return Err(unreadable_result());
                };
                self.read_transcript_tool_result(session, &row, tool_id, offset)
                    .await?
            };
            entries.push(page);
        } else {
            let (position, count) = match (request.direction, entry) {
                (Around, None) => (TranscriptPosition::Latest, limit),
                (Around, Some(anchor)) => (TranscriptPosition::AtOrBefore(anchor), limit / 2 + 1),
                (Before, Some(anchor)) => (TranscriptPosition::Before(anchor), limit),
                (After, Some(anchor)) => (TranscriptPosition::After(anchor), limit),
                _ => {
                    return Err(AppError::Config(
                        "direction before or after requires entry_id".into(),
                    ));
                }
            };
            let page = self.transcript_page(session, position, count).await?;
            if page.has_more {
                if request.direction == After {
                    after = page.entries.last().map(|row| row.id);
                } else {
                    before = page.entries.first().map(|row| row.id);
                }
            }
            for row in &page.entries {
                entries.push(self.read_transcript_entry(session, row, None).await?);
            }
            if let Some(anchor) = entry.filter(|_| request.direction == Around) {
                let count = limit - entries.len();
                let newer = self
                    .transcript_page(session, TranscriptPosition::After(anchor), count.max(1))
                    .await?;
                if count == 0 && !newer.entries.is_empty() {
                    after = Some(anchor);
                } else if newer.has_more {
                    after = newer.entries.last().map(|row| row.id);
                }
                for row in newer.entries.iter().take(count) {
                    entries.push(self.read_transcript_entry(session, row, None).await?);
                }
            }
        }
        Ok(json!({
            "session_id": session.get(),
            "anchor_entry_id": entry.map(EntryId::get),
            "entries": entries,
            "before_entry_id": before.map(EntryId::get),
            "after_entry_id": after.map(EntryId::get),
            "untrusted_data": true,
        }))
    }
}

fn text_page(text: &str, offset: u64) -> Result<(String, u64, bool), AppError> {
    let start = usize::try_from(offset)
        .ok()
        .filter(|offset| text.is_char_boundary(*offset))
        .ok_or_else(|| {
            AppError::Config("byte_offset must be a UTF-8 boundary within the text".into())
        })?;
    let end = floor_boundary(text, start.saturating_add(READ_ENTRY_BYTES));
    Ok((text[start..end].to_owned(), offset, end < text.len()))
}

fn unreadable_result() -> AppError {
    AppError::Config("entry has no readable transcript text".into())
}

fn sole_tool_text(tool: &ToolView) -> Option<ContentId> {
    let mut outputs = tool
        .outputs
        .iter()
        .filter(|output| output.kind == ContentKind::Text);
    let first = outputs.next()?;
    outputs.next().is_none().then_some(first.id)
}
