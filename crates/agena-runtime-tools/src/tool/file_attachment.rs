use std::io::Read;
use std::path::Path;

use mime_guess::MimeGuess;

use crate::part::{AttachmentItem, AttachmentKind, AttachmentSource};
use crate::tool::payload::ReadAttachmentOutput;

use super::{ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution, ToolPayloadOutput};

const HEADER_BYTES: u64 = 64 * 1024;
const MAX_FILE_BYTES: usize = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedFileAttachment {
    path: String,
    kind: AttachmentKind,
    mime: String,
    size_bytes: u64,
    filename: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    duration_ms: Option<u64>,
    page_count: Option<u32>,
    summary: String,
    attachment: AttachmentItem,
}

impl PreparedFileAttachment {
    fn read_attachment_output(&self) -> ReadAttachmentOutput {
        ReadAttachmentOutput {
            path: self.path.clone(),
            kind: self.kind,
            mime: self.mime.clone(),
            size_bytes: self.size_bytes,
            filename: self.filename.clone(),
            width: self.width,
            height: self.height,
            duration_ms: self.duration_ms,
            page_count: self.page_count,
        }
    }

    fn into_attachment(self) -> AttachmentItem {
        self.attachment
    }
}

/// Same result, for a caller that already resolved its own folder-aware target.
pub(super) fn execute_for_read_attachment_at(
    executor: &ToolExecutor,
    target: &Path,
    path: &str,
    file: std::fs::File,
) -> Result<ToolPayloadExecution, ToolError> {
    let prepared = prepare_file_attachment(executor, target, path, file)?;
    let output = ToolPayloadOutput::Read {
        read_info: None,
        preview: None,
        truncated: false,
        loaded_paths: vec![prepared.path.clone()],
        attachment: Some(prepared.read_attachment_output()),
    };
    let mut view = ToolExecutionView::simple(
        format!("Read {}", prepared.path),
        format!("{} · {} bytes", prepared.mime, prepared.size_bytes),
        prepared.summary.clone(),
    );
    populate_view_metadata(&mut view, &prepared);
    view.attachments.push(prepared.into_attachment());
    Ok(ToolPayloadExecution::new(output, view))
}

pub(super) fn should_attach_in_read_auto(path: &Path, bytes: &[u8]) -> bool {
    let mime = detect_mime(path, bytes);
    let filename = path.file_name().and_then(|name| name.to_str());
    let kind = AttachmentKind::detect(mime.as_str(), filename);
    kind != AttachmentKind::File || !looks_like_utf8_text(bytes)
}

fn prepare_file_attachment(
    executor: &ToolExecutor,
    target: &Path,
    input_path: &str,
    file: std::fs::File,
) -> Result<PreparedFileAttachment, ToolError> {
    let size = file.metadata()?.len();
    if size == 0 {
        return Err(ToolError::invalid_input(format!(
            "file attachment target is empty: {input_path}"
        )));
    }
    if size > MAX_FILE_BYTES as u64 {
        return Err(ToolError::invalid_input(format!(
            "file attachment mode supports files up to {MAX_FILE_BYTES} bytes: {}",
            target.display(),
        )));
    }
    let mut header = Vec::with_capacity(size.min(HEADER_BYTES) as usize);
    file.take(HEADER_BYTES).read_to_end(&mut header)?;
    Ok(build_file_attachment(executor, target, &header, size))
}

fn build_file_attachment(
    executor: &ToolExecutor,
    target: &Path,
    bytes: &[u8],
    size_bytes: u64,
) -> PreparedFileAttachment {
    let display_path = executor.display_path(target);
    let filename = target
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| display_path.clone());
    let mime = detect_mime(target, bytes);
    let kind = AttachmentKind::detect(mime.as_str(), Some(filename.as_str()));
    let (width, height) = match kind {
        AttachmentKind::Image => detect_dimensions(bytes),
        _ => (None, None),
    };

    let mut summary = render_summary(
        display_path.as_str(),
        kind,
        mime.as_str(),
        size_bytes,
        width,
        height,
    );

    summary.push_str("\nLocal reference only: file bytes were not sent to a model. To analyze content, use an explicit provider cloud media tool or send the attachment from the composer.");
    PreparedFileAttachment {
        path: display_path.clone(),
        kind,
        mime: mime.clone(),
        size_bytes,
        filename: Some(filename.clone()),
        width,
        height,
        duration_ms: None,
        page_count: None,
        summary,
        attachment: AttachmentItem {
            kind,
            mime,
            source: AttachmentSource::LocalPath {
                path: display_path.clone(),
            },
            filename: Some(filename),
            title: None,
            size_bytes: Some(size_bytes),
            sha256: None,
            width,
            height,
            duration_ms: None,
            page_count: None,
        },
    }
}

fn populate_view_metadata(view: &mut ToolExecutionView, prepared: &PreparedFileAttachment) {
    view.metadata
        .insert("kind".to_string(), prepared.kind.to_string());
    view.metadata
        .insert("path".to_string(), prepared.path.clone());
    if let Some(filename) = prepared.filename.as_ref() {
        view.metadata
            .insert("filename".to_string(), filename.clone());
    }
    view.metadata
        .insert("mime".to_string(), prepared.mime.clone());
    view.metadata
        .insert("size_bytes".to_string(), prepared.size_bytes.to_string());
    if let Some(width) = prepared.width {
        view.metadata.insert("width".to_string(), width.to_string());
    }
    if let Some(height) = prepared.height {
        view.metadata
            .insert("height".to_string(), height.to_string());
    }
}

fn render_summary(
    path: &str,
    kind: AttachmentKind,
    mime: &str,
    size_bytes: u64,
    width: Option<u32>,
    height: Option<u32>,
) -> String {
    match (kind, width, height) {
        (AttachmentKind::Image, Some(width), Some(height)) => {
            format!("Attached image file {path} ({width}x{height}, {mime}, {size_bytes} bytes).")
        }
        (AttachmentKind::Pdf, _, _) => {
            format!("Attached document file {path} ({mime}, {size_bytes} bytes).")
        }
        _ => format!(
            "Attached {} file {path} ({mime}, {size_bytes} bytes).",
            kind
        ),
    }
}

fn detect_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    match imagesize::blob_size(bytes) {
        Ok(size) => {
            let width = u32::try_from(size.width).ok();
            let height = u32::try_from(size.height).ok();
            (width, height)
        }
        Err(error) => {
            tracing::debug!(
                diagnostic = %error,
                attachment_bytes = bytes.len(),
                "attachment image dimensions are unavailable; keeping the attachment without optional dimensions"
            );
            (None, None)
        }
    }
}

fn detect_mime(path: &Path, bytes: &[u8]) -> String {
    if let Some(kind) = infer::get(bytes) {
        return kind.mime_type().to_owned();
    }
    let guess = MimeGuess::from_path(path);
    guess
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

fn looks_like_utf8_text(bytes: &[u8]) -> bool {
    content_inspector::inspect(bytes).is_text() && std::str::from_utf8(bytes).is_ok()
}
