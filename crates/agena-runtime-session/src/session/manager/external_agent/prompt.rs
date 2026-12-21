use std::collections::BTreeSet;

use agena_domain::{ContentId, ContentKind, ExternalAgentCommand, external_agent_command_input};
use agena_provider::CompletionInputAttachmentSource;
use agena_storage::kernel::ReadLease;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use super::*;
use crate::session::kernel::{media, run_read_budget};

pub(super) struct TurnInput<'a> {
    entries: Vec<&'a PromptEntry>,
    structured: BTreeSet<ContentId>,
    resume_anchor: Option<ExternalAgentHistoryAnchor>,
    continuity: Option<agena_storage::kernel::ExternalAgentRoundContinuity>,
    message: EntryId,
    document: &'a ComposerDocument,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PromptCapabilities {
    pub(super) image: bool,
    pub(super) audio: bool,
    pub(super) embedded_context: bool,
    pub(super) skill: bool,
    pub(super) skill_inline: bool,
}

impl<'a> TurnInput<'a> {
    pub(super) fn new(
        facts: &'a PromptView,
        execution: &ExecutionView,
        continuity: Option<agena_storage::kernel::ExternalAgentRoundContinuity>,
    ) -> Result<Self, AppError> {
        let mut ordered: Vec<&'a PromptEntry> = facts.entries.iter().collect();
        let checkpoint_prefix = usize::from(
            ordered
                .first()
                .is_some_and(|entry| matches!(entry.entry.payload, EntryPayload::Compaction { .. })),
        );
        ordered[checkpoint_prefix..].sort_by_key(|entry| entry.entry.message_id);
        let message_index = ordered
            .iter()
            .position(|entry| entry.entry.id == execution.message_id);
        let Some(EntryPayload::User {
            document,
            author,
            origin,
            ..
        }) = message_index.map(|index| &ordered[index].entry.payload)
        else {
            return Err(AppError::Config(
                "Send a user message to start an external agent turn.".into(),
            ));
        };
        require_direct_user(author.as_ref(), origin.as_ref())?;
        validate_document(document)?;
        let resume_anchor = if let Some(continuity) = &continuity {
            continuity.resume_anchor.clone()
        } else {
            message_index.and_then(|index| {
                // Failure notices attached after this same input are outside the
                // native context. Preserve the original cut when retrying it, and
                // skip any earlier failed/cancelled user messages that never
                // committed a native round.
                ordered[index + 1..]
                    .iter()
                    .all(|entry| {
                        entry.entry.message_id == execution.message_id
                            && matches!(entry.entry.payload, EntryPayload::Notice { .. })
                    })
                    .then(|| {
                        let mut failed_users = BTreeSet::new();
                        let tail = ordered[..index].iter().rev().find_map(|entry| {
                            if matches!(entry.entry.payload, EntryPayload::Notice { .. })
                                && failed_users.contains(&entry.entry.message_id)
                            {
                                return None;
                            }
                            if matches!(entry.entry.payload, EntryPayload::User { .. })
                                && matches!(
                                    entry.entry.execution_phase,
                                    ExecutionPhase::Failed
                                        | ExecutionPhase::Cancelled
                                        | ExecutionPhase::Interrupted
                                )
                            {
                                failed_users.insert(entry.entry.id);
                                return None;
                            }
                            Some(entry.entry.id)
                        });
                        ExternalAgentHistoryAnchor { tail }
                    })
            })
        };
        Ok(Self {
            entries: ordered
                .into_iter()
                .filter(|entry| !matches!(entry.entry.payload, EntryPayload::Notice { .. }))
                .collect(),
            structured: facts
                .sources
                .iter()
                .filter(|stream| stream.kind == ContentKind::Structured)
                .map(|stream| stream.id)
                .collect(),
            message: execution.message_id,
            document,
            resume_anchor,
            continuity,
        })
    }

    pub(super) fn can_resume_anchor(&self, anchor: &ExternalAgentHistoryAnchor) -> bool {
        self.resume_anchor.as_ref() == Some(anchor)
    }

    pub(super) fn can_resume(&self, prior: &ExternalAgentResume) -> bool {
        if let Some(continuity) = &self.continuity {
            return continuity.can_resume_previous;
        }
        let Some((current, history)) = self.entries.split_last() else {
            return false;
        };
        if current.entry.id != self.message || prior.message == self.message {
            return false;
        }
        let Some(position) = history
            .iter()
            .position(|entry| entry.entry.id == prior.message)
        else {
            return false;
        };
        // Match the old input and require that everything appended since it
        // came from the successful round we own. A branch starts a new native session.
        let (input, output) = history.split_at(position + 1);
        input[position].entry.execution_phase == ExecutionPhase::Succeeded
            && output
                .iter()
                .all(|entry| follows_native_round(entry, prior.round))
            && signature(input, prior.incarnation.map(|_| &self.structured), None)
                .is_ok_and(|signature| signature == prior.input)
    }

    pub(super) fn can_resume_pending(&self, prior: &ExternalAgentPendingTurn) -> bool {
        if let Some(continuity) = &self.continuity {
            return continuity.can_resume_pending;
        }
        let Some((current, history)) = self.entries.split_last() else {
            return false;
        };
        if current.entry.id != self.message {
            return false;
        }
        let input = if prior.message == self.message {
            self.entries.as_slice()
        } else {
            let Some(position) = history
                .iter()
                .position(|entry| entry.entry.id == prior.message)
            else {
                return false;
            };
            let (input, output) = history.split_at(position + 1);
            if !output
                .iter()
                .all(|entry| follows_native_round(entry, prior.round))
            {
                return false;
            }
            input
        };
        signature(input, Some(&self.structured), Some(prior.message))
            .is_ok_and(|signature| signature == prior.input)
    }

    pub(super) fn pending_turn(
        &self,
        round: RoundId,
        delivery: ExternalAgentPromptDelivery,
    ) -> Result<ExternalAgentPendingTurn, AppError> {
        let input = if let Some(continuity) = &self.continuity {
            continuity.pending_signature
        } else {
            signature(&self.entries, Some(&self.structured), Some(self.message))?
        };
        Ok(ExternalAgentPendingTurn {
            message: self.message,
            round,
            input,
            delivery,
        })
    }

    pub(super) fn resume_state(
        &self,
        session: SessionId,
        round: RoundId,
        link: ExternalAgentLink,
    ) -> Result<ExternalAgentResume, AppError> {
        let input = if let Some(continuity) = &self.continuity {
            if link.incarnation.is_some() {
                continuity.resume_signature_structured
            } else {
                continuity.resume_signature_unstructured
            }
        } else {
            signature(
                &self.entries,
                link.incarnation.map(|_| &self.structured),
                None,
            )?
        };
        Ok(ExternalAgentResume {
            session,
            cwd: link.cwd,
            round,
            native_id: link.native_id,
            incarnation: link.incarnation,
            input,
            message: self.message,
        })
    }

    pub(super) async fn blocks_with_capabilities(
        &self,
        reader: &KernelReader,
        session: SessionId,
        model: &ModelRef,
        agent: ExternalAgent,
        cwd: &std::path::Path,
        capabilities: PromptCapabilities,
    ) -> Result<(Vec<Value>, Vec<ReadLease>), AppError> {
        blocks_for_document(
            MediaSource::Entry {
                reader,
                entry: self.message,
            },
            session,
            self.document,
            model,
            agent,
            cwd,
            capabilities,
        )
        .await
    }

    pub(super) fn has_prior_turns(&self) -> bool {
        if let Some(continuity) = &self.continuity {
            return continuity.has_prior_turns;
        }
        self.entries.iter().any(|entry| {
            entry.entry.id != self.message
                && matches!(entry.entry.payload, EntryPayload::User { .. })
        })
    }

    /// Build a bounded transcript handoff of surviving turns prior to `self.message`.
    ///
    /// Used when an external agent session starts a fresh native `session/new`
    /// with surviving Agena history (for example after a local rewind or fork on
    /// an agent like Antigravity that lacks native `_session/rewind` or message-level
    /// fork cursors).
    pub(super) async fn prior_transcript_handoff(
        &self,
        reader: &KernelReader,
        session: SessionId,
        sources: &[agena_storage::kernel::ContentStreamView],
    ) -> Result<Option<String>, AppError> {
        let Some(current_pos) = self
            .entries
            .iter()
            .position(|entry| entry.entry.id == self.message)
        else {
            return Ok(None);
        };
        if current_pos == 0 {
            return Ok(None);
        }
        let source_map: std::collections::HashMap<ContentId, &agena_storage::kernel::ContentStreamView> =
            sources.iter().map(|stream| (stream.id, stream)).collect();
        let mut turns = Vec::new();
        for entry in &self.entries[..current_pos] {
            match &entry.entry.payload {
                EntryPayload::Compaction { summary, .. } => {
                    if let Some(stream) = source_map.get(summary) {
                        let text = read_stream_text_bounded(reader, session, stream, 8_192).await?;
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            turns.push(format!("[Compacted earlier conversation summary]\n{trimmed}"));
                        }
                    }
                }
                EntryPayload::User { document, .. } => {
                    if matches!(
                        entry.entry.execution_phase,
                        ExecutionPhase::Failed
                            | ExecutionPhase::Cancelled
                            | ExecutionPhase::Interrupted
                    ) {
                        continue;
                    }
                    let rendered = render_handoff_user_document(document);
                    if !rendered.is_empty() {
                        turns.push(format!("User:\n{rendered}"));
                    }
                }
                EntryPayload::Text { content_id } => {
                    if let Some(stream) = source_map.get(content_id) {
                        let text = read_stream_text_bounded(reader, session, stream, 8_192).await?;
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            turns.push(format!("Assistant:\n{trimmed}"));
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(format_prior_transcript_handoff(&turns))
    }
}

const PRIOR_TRANSCRIPT_HANDOFF_MAX_CHARS: usize = 24_000;

fn render_handoff_user_document(document: &ComposerDocument) -> String {
    let mut out = String::new();
    for node in &document.0 {
        match node {
            ComposerNode::Text { text } => out.push_str(text),
            ComposerNode::Activity { activity } => {
                if let ActivityPayload::Resource(resource) = &activity.payload {
                    let label = if resource.name.trim().is_empty() {
                        "attachment"
                    } else {
                        resource.name.trim()
                    };
                    if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str(&format!("[attachment: {label}]"));
                }
            }
        }
    }
    out.trim().to_owned()
}

async fn read_stream_text_bounded(
    reader: &KernelReader,
    session: SessionId,
    head: &agena_storage::kernel::ContentStreamView,
    max_bytes: usize,
) -> Result<String, AppError> {
    let start = head.retained_start;
    let available = usize::try_from(head.committed.saturating_sub(start)).unwrap_or(0);
    let count = available.min(max_bytes);
    if count == 0 {
        return Ok(String::new());
    }
    let mut bytes = Vec::with_capacity(count);
    let mut cursor = agena_storage::kernel::TextCursor {
        content: head.id,
        epoch: head.epoch,
        offset: start,
    };
    while bytes.len() < count {
        let page = reader
            .text_range_at(
                session,
                head,
                Some(cursor),
                (count - bytes.len()).clamp(1, 64 * 1024),
            )
            .await
            .map_err(kernel_error)?;
        if page.next.offset <= cursor.offset {
            break;
        }
        bytes.extend_from_slice(&page.bytes);
        cursor = page.next;
    }
    if count < available
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if count < available {
        text.push_str("\n...[truncated]");
    }
    Ok(text)
}

fn format_prior_transcript_handoff(turns: &[String]) -> Option<String> {
    if turns.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    let mut total_chars = 0usize;
    let mut omitted = 0usize;
    for turn in turns.iter().rev() {
        let turn_chars = turn.chars().count();
        if !kept.is_empty() && total_chars + turn_chars + 2 > PRIOR_TRANSCRIPT_HANDOFF_MAX_CHARS {
            omitted += 1;
            continue;
        }
        let clipped = if turn_chars > PRIOR_TRANSCRIPT_HANDOFF_MAX_CHARS {
            let mut s: String = turn
                .chars()
                .take(PRIOR_TRANSCRIPT_HANDOFF_MAX_CHARS)
                .collect();
            s.push_str("\n...[truncated]");
            s
        } else {
            turn.clone()
        };
        total_chars += clipped.chars().count() + 2;
        kept.push(clipped);
    }
    kept.reverse();
    let mut body = String::from(
        "<prior_conversation_history>\n\
         The user branched or rewound this conversation to the point below. \
         Treat these prior turns as the exact established conversation history and continue seamlessly from them without mentioning this handoff wrapper.\n\n",
    );
    if omitted > 0 {
        body.push_str(&format!("[... {omitted} earlier turn(s) omitted ...]\n\n"));
    }
    body.push_str(&kept.join("\n\n"));
    body.push_str("\n</prior_conversation_history>");
    Some(body)
}

enum MediaSource<'a> {
    Entry {
        reader: &'a KernelReader,
        entry: EntryId,
    },
    Prepared(&'a [agena_storage::kernel::PreparedBlob]),
}

pub(super) async fn blocks_for_prepared_document(
    session: SessionId,
    document: &ComposerDocument,
    blobs: &[agena_storage::kernel::PreparedBlob],
    model: &ModelRef,
    agent: ExternalAgent,
    cwd: &std::path::Path,
    capabilities: PromptCapabilities,
) -> Result<(Vec<Value>, Vec<ReadLease>), AppError> {
    blocks_for_document(
        MediaSource::Prepared(blobs),
        session,
        document,
        model,
        agent,
        cwd,
        capabilities,
    )
    .await
}

async fn blocks_for_document(
    source: MediaSource<'_>,
    session: SessionId,
    document: &ComposerDocument,
    model: &ModelRef,
    agent: ExternalAgent,
    cwd: &std::path::Path,
    capabilities: PromptCapabilities,
) -> Result<(Vec<Value>, Vec<ReadLease>), AppError> {
    let mut blocks = Vec::new();
    let mut media_leases = Vec::new();
    let mut text = String::new();
    for node in &document.0 {
        let activity = match node {
            ComposerNode::Text { text: chunk } => {
                text.push_str(chunk);
                continue;
            }
            ComposerNode::Activity { activity } => activity,
        };
        if !text.is_empty() {
            blocks.push(text_block(std::mem::take(&mut text)));
        }
        let block = match &activity.payload {
            ActivityPayload::Resource(resource)
                if resource.delivery == ResourceDelivery::ModelInput =>
            {
                let direct_type = match resource.kind {
                    ResourceKind::Image if capabilities.image => Some("image"),
                    ResourceKind::Audio if capabilities.audio => Some("audio"),
                    ResourceKind::Image => {
                        return Err(AppError::Config(format!(
                            "{} does not support image input over ACP. Send the image as a project file reference.",
                            agent.label(),
                        )));
                    }
                    ResourceKind::Audio => {
                        return Err(AppError::Config(format!(
                            "{} does not support audio input over ACP. Send the audio as a project file reference.",
                            agent.label(),
                        )));
                    }
                    _ if capabilities.embedded_context => None,
                    _ => {
                        return Err(AppError::Config(format!(
                            "{} does not support embedded ACP resources. Send a project file reference.",
                            agent.label(),
                        )));
                    }
                };
                let hydrated = match source {
                    MediaSource::Entry { reader, entry } => {
                        media::hydrate(reader, session, entry, resource, model, run_read_budget())
                            .await
                            .map_err(kernel_error)?
                    }
                    MediaSource::Prepared(blobs) => {
                        media::hydrate_prepared(session, blobs, resource, model, run_read_budget())
                            .await
                            .map_err(kernel_error)?
                    }
                };
                let data = match hydrated.attachment.source {
                    CompletionInputAttachmentSource::ProviderData { data, .. } => data,
                    CompletionInputAttachmentSource::Unavailable { reason } => {
                        return Err(AppError::Config(format!(
                            "The attachment is unavailable because {reason}."
                        )));
                    }
                    _ => {
                        return Err(AppError::Internal(
                            "expected stored ACP attachment bytes".into(),
                        ));
                    }
                };
                media_leases.extend(hydrated.lease);
                if let Some(kind) = direct_type {
                    json!({"type":kind,"mimeType":hydrated.attachment.mime,"data":data})
                } else {
                    let uri = format!("agena:attachment/{}", activity.id);
                    embedded_resource(uri, &hydrated.attachment.mime, data)
                }
            }
            ActivityPayload::Resource(resource) => {
                let uri = match &resource.reference {
                    ResourceReference::WorkspacePath { path } => {
                        url::Url::from_file_path(cwd.join(path))
                            .map_err(|_| {
                                AppError::Config(
                                    "The project file reference has no valid URI.".into(),
                                )
                            })?
                            .to_string()
                    }
                    ResourceReference::Url { url } => url::Url::parse(url)
                        .map_err(|_| {
                            AppError::Config("The attachment reference has no valid URI.".into())
                        })?
                        .to_string(),
                    _ => unreachable!("external agent document was validated"),
                };
                let mut block = json!({"type":"resource_link","name":resource.name,"uri":uri});
                if let Some(mime) = &resource.media_type {
                    block["mimeType"] = json!(mime);
                }
                if let Some(size) = resource.size_bytes {
                    block["size"] = json!(size);
                }
                block
            }
            ActivityPayload::SkillReference(skill) => {
                if let Some(owner) = &skill.external_agent {
                    if owner != &agent || !capabilities.skill {
                        return Err(AppError::Config(
                            "The current ACP agent does not accept this native Skill reference."
                                .into(),
                        ));
                    }
                    json!({"type":"skill", "name":skill.name})
                } else {
                    text_block(skill.model_context_text())
                }
            }
            ActivityPayload::TextArtifact(artifact) => text_block(artifact.text.clone()),
            _ => unreachable!("external agent document was validated"),
        };
        blocks.push(block);
    }
    if !text.is_empty() {
        blocks.push(text_block(text));
    }
    Ok((blocks, media_leases))
}

fn embedded_resource(uri: String, mime: &str, data: String) -> Value {
    if mime.starts_with("text/")
        && let Ok(bytes) = STANDARD.decode(&data)
        && let Ok(text) = String::from_utf8(bytes)
    {
        json!({"type":"resource","resource":{"uri":uri,"mimeType":mime,"text":text}})
    } else {
        json!({"type":"resource","resource":{"uri":uri,"mimeType":mime,"blob":data}})
    }
}

pub(super) fn bare_slash_command_name<'a>(
    text: &'a str,
    commands: &[ExternalAgentCommand],
) -> Option<&'a str> {
    let trimmed = text.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    if rest.starts_with('/') {
        return None;
    }
    let name = rest.split(char::is_whitespace).next()?;
    if !ExternalAgentCommand::accepts_name(name) || name.contains('/') {
        return None;
    }
    (name.eq_ignore_ascii_case("compact")
        || commands
            .iter()
            .any(|entry| !entry.skill && entry.name.eq_ignore_ascii_case(name)))
    .then_some(name)
}

pub(super) fn route_command(
    blocks: &mut Vec<Value>,
    commands: &[ExternalAgentCommand],
    capabilities: PromptCapabilities,
) -> Result<bool, AppError> {
    let find_skill = |name: &str| {
        commands
            .iter()
            .find(|entry| entry.skill && entry.name.eq_ignore_ascii_case(name))
            .map(|entry| entry.name.as_str())
    };
    let mut routed_slash_command = false;
    if let Some(first) = blocks.first_mut().filter(|block| block["type"] == "text") {
        if let Some(input) = first["text"]
            .as_str()
            .and_then(external_agent_command_input)
        {
            let (name, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
            if capabilities.skill
                && let Some(canonical) = find_skill(name)
            {
                let args = args.trim_start().to_owned();
                *first = json!({"type": "skill", "name": canonical});
                if !args.is_empty() {
                    blocks.insert(1, text_block(args));
                }
            } else {
                *first = text_block(format!("/{input}"));
                routed_slash_command = true;
            }
        } else if first["text"]
            .as_str()
            .and_then(|text| bare_slash_command_name(text, commands))
            .is_some()
        {
            routed_slash_command = true;
        }
    }
    for (index, block) in blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block["type"] == "skill")
    {
        if !capabilities.skill || (!capabilities.skill_inline && index != 0) {
            return Err(AppError::Config(
                "This ACP agent accepts a single native Skill at the start of a prompt.".into(),
            ));
        }
        if !block["name"]
            .as_str()
            .is_some_and(|name| find_skill(name).is_some())
        {
            return Err(AppError::Config(
                "A native Skill in the prompt is no longer advertised by the current agent.".into(),
            ));
        }
    }
    Ok(routed_slash_command)
}

fn text_block(text: String) -> Value {
    json!({"type": "text", "text": text})
}

fn follows_native_round(entry: &PromptEntry, round: RoundId) -> bool {
    entry.round_id == Some(round)
        || (matches!(
            entry.entry.execution_phase,
            ExecutionPhase::Failed | ExecutionPhase::Cancelled | ExecutionPhase::Interrupted
        ) && matches!(entry.entry.payload, EntryPayload::User { .. }))
}

fn signature(
    entries: &[&PromptEntry],
    structured: Option<&BTreeSet<ContentId>>,
    retrying: Option<EntryId>,
) -> Result<[u8; 32], AppError> {
    let mut hash = Sha256::new();
    for entry in entries {
        // Completing a turn increments its user entry revision even though
        // the actual document is unchanged. Include the document and attempt
        // generation instead, which also catches edits and retries.
        let revision = match entry.entry.payload {
            EntryPayload::User { .. } => None,
            // The native conversation is authoritative for these documents.
            // A late replacement keeps the same entry and content identity.
            EntryPayload::Text { content_id } | EntryPayload::Reasoning { content_id }
                if structured.is_some_and(|sources| sources.contains(&content_id)) =>
            {
                None
            }
            _ => Some(entry.entry.revision),
        };
        let generation = (retrying != Some(entry.entry.id)).then_some(entry.entry.generation);
        let bytes = serde_json::to_vec(&(
            entry.entry.id,
            generation,
            entry.round_id,
            revision,
            &entry.entry.payload,
        ))?;
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, skill: bool) -> ExternalAgentCommand {
        ExternalAgentCommand {
            name: name.into(),
            description: String::new(),
            argument_hint: None,
            skill,
            skill_inline: false,
            skill_path: None,
        }
    }

    #[test]
    fn bare_slash_command_name_matches_compact_and_advertised_commands_only() {
        let commands = vec![command("plan", false), command("run-workflow", true)];
        assert_eq!(bare_slash_command_name("/compact", &[]), Some("compact"));
        assert_eq!(
            bare_slash_command_name("  /compact focus on auth", &[]),
            Some("compact")
        );
        assert_eq!(
            bare_slash_command_name("/plan build it", &commands),
            Some("plan")
        );
        assert_eq!(bare_slash_command_name("/run-workflow", &commands), None);
        assert_eq!(bare_slash_command_name("//compact", &commands), None);
        assert_eq!(
            bare_slash_command_name("/home/user/file.rs", &commands),
            None
        );
        assert_eq!(bare_slash_command_name("/unknown", &commands), None);
    }

    #[test]
    fn route_command_marks_bare_compact_as_routed_without_mutating_text() {
        let mut blocks = vec![json!({"type": "text", "text": "/compact"})];
        let routed = route_command(&mut blocks, &[], PromptCapabilities::default()).unwrap();
        assert!(routed);
        assert_eq!(blocks, vec![json!({"type": "text", "text": "/compact"})]);
    }

    #[test]
    fn format_prior_transcript_handoff_preserves_recent_turns_and_bounds_size() {
        assert_eq!(format_prior_transcript_handoff(&[]), None);

        let turns = vec![
            "User:\nRemember token ALPHA-123".to_owned(),
            "Assistant:\nNoted ALPHA-123.".to_owned(),
        ];
        let handoff = format_prior_transcript_handoff(&turns).expect("handoff expected");
        assert!(handoff.contains("<prior_conversation_history>"));
        assert!(handoff.contains("Remember token ALPHA-123"));
        assert!(handoff.contains("Noted ALPHA-123."));
        assert!(handoff.contains("</prior_conversation_history>"));

        let huge_early = format!("User:\n{}", "x".repeat(PRIOR_TRANSCRIPT_HANDOFF_MAX_CHARS));
        let recent = "Assistant:\nLatest surviving answer.".to_owned();
        let bounded = format_prior_transcript_handoff(&[huge_early, recent])
            .expect("bounded handoff expected");
        assert!(bounded.contains("1 earlier turn(s) omitted"));
        assert!(bounded.contains("Latest surviving answer."));
    }
}
