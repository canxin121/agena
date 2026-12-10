//! Tool terminal values contain bounded facts and immutable content/blob
//! references. Preparing this value never invokes the external effect again.
use super::*;
use crate::session::kernel::{
    json as result_json,
    media::{AttachmentRoute, MediaBinding, uri},
};
use agena_domain::{
    AttachmentSource, ContentField, ContentFormat, ContentKind, ContentRef,
    text::truncate_utf8_prefix,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Write};

const TOOL_JSON_INLINE_BYTES: usize = 64 * 1024;
const TOOL_JSON_MAX_BYTES: usize = 64 * 1024 * 1024;
const TEXT_CHUNK_BYTES: usize = 64 * 1024;
const MAX_ATTACHMENT_REFERENCE_BYTES: usize = 16 * 1024;

impl SessionManager {
    pub(super) async fn prepare_tool_result(
        &self,
        tool: &ToolHandle,
        session: SessionId,
        target: &super::media::MediaTarget,
        providers: &ProviderRegistry,
        executor: &ToolExecutor,
        invocation: &agena_domain::ToolInvocation,
        execution: ToolInvocationExecution,
    ) -> Result<(Value, Vec<PreparedBlob>), AppError> {
        let ToolInvocationExecution {
            output, mut view, ..
        } = execution;
        let mut raw = view.take_raw_output(output);
        let mut blobs = Vec::new();
        let mut media_bytes = 0usize;
        let max_attachments = agena_runtime_tools::media_input::MAX_MEDIA_INPUTS;
        // Bound the notice list even when a plugin returns an unbounded batch.
        let excess = raw.attachments.len().saturating_sub(2 * max_attachments);
        raw.attachments.truncate(2 * max_attachments);
        let needs_route = raw
            .attachments
            .iter()
            .take(max_attachments)
            .any(|attachment| {
                matches!(
                    attachment.source,
                    AttachmentSource::Base64 { .. }
                        | AttachmentSource::ProviderData { .. }
                        | AttachmentSource::DataUrl { .. }
                        | AttachmentSource::LocalPath { .. }
                        | AttachmentSource::FileId { .. }
                )
            });
        let route = needs_route
            .then(|| match target.route(providers) {
                Ok(route) => Some(AttachmentRoute {
                    model: target.model(),
                    route,
                }),
                Err(error) => {
                    tracing::warn!(%error, "tool media cannot be bound to the selected route");
                    None
                }
            })
            .flatten();
        let _preparation = if raw.attachments.is_empty() {
            None
        } else {
            Some(
                super::media::MEDIA_PREPARATIONS
                    .acquire()
                    .await
                    .map_err(|_| AppError::Cancelled)?,
            )
        };
        let mut has_file_id = false;
        for (index, attachment) in raw.attachments.iter_mut().enumerate() {
            bound_attachment_metadata(attachment);
            if index >= max_attachments {
                attachment.degrade("only the first eight tool attachments can be delivered");
                continue;
            }
            let bytes = match tool_attachment_bytes(attachment, route.as_ref(), executor).await {
                Ok(bytes) => bytes,
                Err(reason) => {
                    attachment.degrade(reason);
                    continue;
                }
            };
            let Some(bytes) = bytes else {
                has_file_id |= matches!(attachment.source, AttachmentSource::FileId { .. });
                continue;
            };
            if bytes.len() > agena_runtime_tools::media_input::MAX_MEDIA_BYTES
                || media_bytes.saturating_add(bytes.len())
                    > agena_runtime_tools::media_input::MAX_MEDIA_BATCH_BYTES
            {
                attachment.degrade("its bytes exceed the tool attachment budget");
                continue;
            }
            let hash = hex::encode(Sha256::digest(&bytes));
            let command = request_key("tool-attachment", &format!("{}:{index}", tool.id().get()));
            let blob = match self.prepare_immutable_blob(command, session, &bytes).await {
                Ok(blob) => blob,
                Err(error) => {
                    tracing::warn!(%error, "tool attachment could not be stored");
                    attachment.degrade("its bytes could not be stored");
                    continue;
                }
            };
            attachment.source = AttachmentSource::Base64 {
                data: String::new(),
            };
            attachment.size_bytes = Some(bytes.len() as u64);
            attachment.sha256 = Some(hash);
            let route = route.as_ref().expect("embedded bytes require a route");
            let binding = MediaBinding {
                version: 1,
                model: route.model.clone(),
                route: route.route.clone(),
                blob: blob.descriptor().id,
                attachment: attachment.clone(),
            };
            attachment.source = AttachmentSource::Url {
                url: uri(&binding).map_err(kernel_error)?,
            };
            media_bytes += bytes.len();
            blobs.push(blob);
        }
        if excess > 0
            && let Some(last) = raw.attachments.last_mut()
        {
            last.source = AttachmentSource::Unavailable {
                reason: format!(
                    "{} attachments exceeded the tool attachment count limit",
                    excess + 1
                ),
            };
        }
        // Persist oversized plain-text tool output as a session artifact so
        // large outputs never bloat context or trip the 768 KiB metadata cap.
        let max_inline_text = super::tool_output_budget::configured_max_inline_bytes();
        if raw.text_content().len() > max_inline_text {
            let artifacts_dir = agena_runtime_tools::project_state_dir(executor.workspace_root())
                .join("artifacts")
                .join(format!("session-{}", session.get()));
            let call_key = format!("tool-{}", tool.id().get());
            if let Some((preview, saved_path)) = super::tool_output_budget::spill_oversized_text(
                &artifacts_dir,
                &call_key,
                &invocation.name,
                raw.text_content(),
                max_inline_text,
            )
            .await
            {
                match raw.payload.as_mut() {
                    Some(Value::String(text)) => *text = preview,
                    Some(Value::Object(map)) if map.get("text").is_some_and(Value::is_string) => {
                        map.insert("text".to_owned(), Value::String(preview));
                    }
                    _ => {}
                }
                raw.truncated = true;
                if let Some(path) = saved_path {
                    view.metadata.insert(
                        "agena.output_artifact_path".to_owned(),
                        path.display().to_string(),
                    );
                }
            }
        }
        // A large structured result is stored exactly once as a JSON text
        // source. The row contains its pointer and clients read bounded pages.
        if let Some(payload) = &raw.payload
            && result_json::size(payload, TOOL_JSON_INLINE_BYTES).is_err()
        {
            let inline = spilled_inline_payload(payload, &invocation.name);
            let payload = std::mem::replace(&mut raw.payload, inline).expect("checked payload");
            raw.fields.push(spill_json(tool, payload).await?);
        }
        let mut value = json!({"raw_output":raw,"title":view.title,"summary":view.summary,"metadata":view.metadata,"invocation":invocation});
        if has_file_id {
            value["attachment_route"] = json!(route);
        }
        if result_json::size(&value, 768 * 1024).is_err() {
            return Err(AppError::Config(
                "tool result metadata exceeds its storage budget".into(),
            ));
        }
        Ok((value, blobs))
    }
    pub(super) async fn prepare_immutable_blob(
        &self,
        command: RequestId,
        session: SessionId,
        bytes: &[u8],
    ) -> Result<PreparedBlob, AppError> {
        prepare_immutable_blob(&self.kernel().sessions, command, session, bytes).await
    }
}

pub(super) use crate::session::kernel::input::tool_result::is_shell_exec;

fn bound_attachment_metadata(item: &mut agena_domain::AttachmentItem) {
    fn bound(text: &mut String) {
        text.truncate(truncate_utf8_prefix(text, 1024).retained_bytes);
    }
    bound(&mut item.mime);
    for text in [&mut item.filename, &mut item.title, &mut item.sha256]
        .into_iter()
        .flatten()
    {
        bound(text);
    }
    if let AttachmentSource::Unavailable { reason } = &mut item.source {
        bound(reason);
    }
}

async fn tool_attachment_bytes(
    item: &agena_domain::AttachmentItem,
    route: Option<&AttachmentRoute>,
    executor: &ToolExecutor,
) -> Result<Option<Vec<u8>>, &'static str> {
    let unbound = "it cannot be bound to the selected provider route";
    let data = match &item.source {
        AttachmentSource::Url { url } => {
            if url.len() > MAX_ATTACHMENT_REFERENCE_BYTES {
                return Err("its URL exceeds the tool attachment limit");
            }
            return Ok(None);
        }
        AttachmentSource::FileId { file_id } => {
            if file_id.trim().is_empty() || file_id.len() > MAX_ATTACHMENT_REFERENCE_BYTES {
                return Err("its provider file ID is invalid or exceeds the tool attachment limit");
            }
            route.ok_or(unbound)?;
            return Ok(None);
        }
        AttachmentSource::Unavailable { .. } => return Ok(None),
        AttachmentSource::Base64 { data } => data,
        AttachmentSource::ProviderData { route: bound, data } => {
            if route.ok_or(unbound)?.route != *bound {
                return Err("it was produced for a different provider route");
            }
            data
        }
        AttachmentSource::DataUrl { url } => {
            let (header, data) = url.split_once(',').ok_or("its data URL is malformed")?;
            if !header.starts_with("data:")
                || !header.ends_with(";base64")
                || header.len() > MAX_ATTACHMENT_REFERENCE_BYTES
            {
                return Err("its data URL must contain bounded base64 media");
            }
            data
        }
        AttachmentSource::LocalPath { path } => {
            let root = executor
                .workspace_root()
                .canonicalize()
                .map_err(|_| "its workspace is no longer readable")?;
            let target = root
                .join(path)
                .canonicalize()
                .map_err(|_| "its workspace file is no longer readable")?;
            if !target.starts_with(&root)
                && agena_runtime_tools::managed_attachment_root(&root, &target).is_none()
            {
                return Err("its path is outside the workspace and managed attachment roots");
            }
            if !matches!(
                executor.principal().authorize_path_access(
                    agena_domain::AccessKind::Read,
                    &root,
                    &target
                ),
                agena_domain::PermissionDecision::Allow
            ) {
                return Err("the current permissions do not allow reading its workspace file");
            }
            route.ok_or(unbound)?;
            let path = path.clone();
            let expected = item.sha256.clone();
            return match super::media::MEDIA_WORKERS
                .run(move || {
                    agena_runtime_tools::media_input::read_local(&root, &path, expected.as_deref())
                })
                .await
            {
                Ok(Ok(read)) => Ok(Some(read.bytes)),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "tool attachment file could not be read");
                    Err("its workspace file could not be read within the attachment limits")
                }
                Err(error) => {
                    tracing::warn!(%error, "tool attachment worker failed");
                    Err("its workspace file could not be read")
                }
            };
        }
    };
    if data.len() > agena_runtime_tools::media_input::MAX_MEDIA_BYTES.div_ceil(3) * 4 {
        return Err("its bytes exceed the tool attachment budget");
    }
    let bytes = STANDARD
        .decode(data)
        .map_err(|_| "its base64 data is malformed")?;
    if bytes.is_empty() {
        return Err("its media data is empty");
    }
    route.ok_or(unbound)?;
    Ok(Some(bytes))
}

fn spilled_inline_payload(payload: &Value, tool_name: &str) -> Option<Value> {
    use crate::session::kernel::input::tool_result::{inline_ui_model, result_facts};
    if agena_domain::is_inline_ui_prepare_tool(tool_name) {
        return inline_ui_model(payload);
    }
    result_facts(payload, is_shell_exec(tool_name))
}

pub(super) async fn prepare_immutable_blob(
    sessions: &SessionCommands,
    command: RequestId,
    session: SessionId,
    bytes: &[u8],
) -> Result<PreparedBlob, AppError> {
    let mut wait = Duration::from_millis(25);
    loop {
        let mut input = std::io::Cursor::new(bytes);
        match sessions
            .prepare_blob(command, session, bytes.len() as u64, &mut input)
            .await
        {
            Ok(blob) => return Ok(blob),
            Err(error) if transient(&error) => {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(1));
            }
            Err(error) => return Err(kernel_error(error)),
        }
    }
}
pub(super) async fn append_text_chunks(
    source: &TextOutput,
    text: &str,
) -> agena_storage::kernel::Result<()> {
    let mut start = 0;
    while start < text.len() {
        let chunk = truncate_utf8_prefix(&text[start..], TEXT_CHUNK_BYTES).text;
        append_text_chunk(source, chunk).await?;
        start += chunk.len();
    }
    Ok(())
}
async fn append_text_chunk(source: &TextOutput, chunk: &str) -> agena_storage::kernel::Result<()> {
    loop {
        match source.append(chunk).await {
            Ok(_) => return Ok(()),
            Err(KernelError::Busy) => tokio::time::sleep(Duration::from_millis(10)).await,
            Err(error) => return Err(error),
        }
    }
}

async fn spill_json(tool: &ToolHandle, payload: Value) -> Result<ContentField, AppError> {
    // Check the encoded length before opening a stream. A capped writer
    // alone would leave already committed chunks from an oversized document.
    let payload = tokio::task::spawn_blocking(move || {
        result_json::size(&payload, TOOL_JSON_MAX_BYTES)?;
        Ok::<_, serde_json::Error>(payload)
    })
    .await
    .map_err(|error| AppError::internal_error(&error))??;
    let id = tool.id().get().to_string();
    let command = request_key("tool-result-json", &id);
    let source = persist(|| tool.begin_text(command))
        .await
        .map_err(kernel_error)?
        .value;
    let (send, mut receive) = tokio::sync::mpsc::channel(2);
    let serialize = tokio::task::spawn_blocking(move || {
        let mut writer = JsonChunks {
            send,
            pending: Vec::with_capacity(TEXT_CHUNK_BYTES),
        };
        result_json::write(&mut writer, &payload, TOOL_JSON_MAX_BYTES)?;
        writer.flush().map_err(serde_json::Error::io)
    });
    while let Some(chunk) = receive.recv().await {
        append_text_chunk(&source, &chunk)
            .await
            .map_err(kernel_error)?;
    }
    serialize
        .await
        .map_err(|error| AppError::internal_error(&error))??;
    let seal = request_key("tool-result-json-sealed", &id);
    persist(|| source.finish(seal))
        .await
        .map_err(kernel_error)?;
    Ok(ContentField {
        pointer: String::new(),
        resource: ContentRef {
            resource_id: source.id(),
            kind: ContentKind::Text,
        },
        format: ContentFormat::Json,
    })
}

struct JsonChunks {
    send: tokio::sync::mpsc::Sender<String>,
    pending: Vec<u8>,
}

impl JsonChunks {
    fn emit(&mut self, end: usize) -> io::Result<()> {
        let mut next = Vec::with_capacity(TEXT_CHUNK_BYTES);
        next.extend_from_slice(&self.pending[end..]);
        self.pending.truncate(end);
        let bytes = std::mem::replace(&mut self.pending, next);
        let text = String::from_utf8(bytes).map_err(io::Error::other)?;
        self.send
            .blocking_send(text)
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Write for JsonChunks {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let original = bytes.len();
        while !bytes.is_empty() {
            let count = bytes.len().min(TEXT_CHUNK_BYTES - self.pending.len());
            self.pending.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if self.pending.len() == TEXT_CHUNK_BYTES {
                let end = std::str::from_utf8(&self.pending)
                    .map_or_else(|error| error.valid_up_to(), str::len);
                self.emit(end)?;
            }
        }
        Ok(original)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.emit(self.pending.len())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spilled_shell_output_keeps_verification_facts_at_their_original_paths() {
        let output_resource = ContentRef {
            resource_id: agena_domain::ContentId::new(),
            kind: ContentKind::Log,
        };
        let payload = json!({
            "output": "x".repeat(64 * 1024),
            "exit_code": 23,
            "status": "exited",
            "output_resource": output_resource,
            "metadata": {"workdir":"/workspace/checkout","final_command":"test-command", "shell":"bash"},
            crate::tool::POST_EDIT_VALIDATION: {"ok":true},
        });
        assert!(serde_json::to_vec(&payload).unwrap().len() > 64 * 1024);
        let inline = spilled_inline_payload(&payload, "agena.shell.exec").unwrap();
        assert_eq!(
            inline,
            json!({
                "exit_code": 23,
                "status": "exited",
                "output_resource": output_resource,
                "metadata": {"workdir":"/workspace/checkout","final_command":"test-command"},
                crate::tool::POST_EDIT_VALIDATION: {"ok":true},
            })
        );
        assert_eq!(
            spilled_inline_payload(&payload, "other.tool"),
            Some(json!({
                "exit_code": 23, "status": "exited", "output_resource": output_resource,
                crate::tool::POST_EDIT_VALIDATION: {"ok":true},
            }))
        );
    }
}
