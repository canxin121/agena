use std::collections::HashSet;

use agena_domain::{ArtifactRef, AttachmentSource, RawOutput, ViewBlock};
use serde_json::{Value, json};

use crate::tool::payload::ReadAttachmentOutput;

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    pub(super) fn read_attachment_has_media_card(
        description: &ReadAttachmentOutput,
        read_info: Option<&Value>,
        loaded_paths: &[String],
        raw: &RawOutput,
    ) -> bool {
        // Keep the original path visible even when the durable attachment is
        // now an opaque blob reference. Matching names alone cannot establish
        // that a media card represents this particular read result.
        if description.path.trim().is_empty()
            || !loaded_paths.iter().any(|path| path == &description.path)
        {
            return false;
        }
        let read_hash = read_info
            .filter(|info| {
                info.get("path").and_then(Value::as_str) == Some(description.path.as_str())
            })
            .and_then(|info| info.get("sha256"))
            .and_then(Value::as_str)
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
        raw.attachments.iter().any(|item| {
            if item.kind != description.kind
                || item.mime != description.mime
                || item.size_bytes != Some(description.size_bytes)
                || description
                    .filename
                    .as_ref()
                    .is_some_and(|name| item.filename.as_ref() != Some(name))
                || description
                    .width
                    .is_some_and(|width| item.width != Some(width))
                || description
                    .height
                    .is_some_and(|height| item.height != Some(height))
                || description
                    .duration_ms
                    .is_some_and(|duration| item.duration_ms != Some(duration))
                || description
                    .page_count
                    .is_some_and(|pages| item.page_count != Some(pages))
            {
                return false;
            }
            let same_bytes = read_hash.is_some_and(|hash| {
                item.sha256
                    .as_deref()
                    .is_some_and(|value| hash.eq_ignore_ascii_case(value))
            });
            match &item.source {
                AttachmentSource::LocalPath { path } => path == &description.path,
                AttachmentSource::Url { url } => {
                    if let Some(path) = url.strip_prefix("file://") {
                        path == description.path.as_str()
                    } else {
                        same_bytes
                            && ["agena:media:", "https://", "http://"]
                                .iter()
                                .any(|prefix| url.starts_with(prefix))
                    }
                }
                AttachmentSource::DataUrl { url } => {
                    same_bytes
                        && url.starts_with("data:")
                        && url
                            .split_once(',')
                            .is_some_and(|(_, data)| !data.is_empty())
                }
                AttachmentSource::Base64 { data } => same_bytes && !data.is_empty(),
                // These sources need their descriptive fallback; a Media
                // block alone does not make provider-only or expired bytes
                // available to either human client.
                AttachmentSource::FileId { .. }
                | AttachmentSource::ProviderData { .. }
                | AttachmentSource::Unavailable { .. } => false,
            }
        })
    }

    /// Converts a domain `AttachmentItem` into a display-oriented `ArtifactRef`.
    pub fn attachment_artifact(attachment: &agena_domain::AttachmentItem) -> ArtifactRef {
        let uri = match &attachment.source {
            AttachmentSource::Url { url } | AttachmentSource::DataUrl { url } => url.clone(),
            AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. } => {
                format!("data:{};base64,{data}", attachment.mime)
            }
            AttachmentSource::FileId { file_id } => format!("file-id:{file_id}"),
            AttachmentSource::LocalPath { path } => format!("file://{path}"),
            // The bytes are gone; keep a stable, non-resolvable uri so the
            // view still renders the attachment row instead of panicking.
            AttachmentSource::Unavailable { .. } => format!("unavailable:{}", attachment.kind),
        };
        ArtifactRef {
            uri,
            mime: attachment.mime.clone(),
            name: attachment
                .filename
                .clone()
                .or_else(|| attachment.title.clone()),
            size_bytes: attachment.size_bytes,
            sha256: attachment.sha256.clone(),
        }
    }

    pub(super) fn raw_attachment_blocks(blocks: &mut Vec<ViewBlock>, raw: &RawOutput) {
        let descriptor_rendered = blocks
            .iter()
            .any(|block| block.block_id() == Some("attachment"));
        let read_descriptor = raw
            .payload
            .as_ref()
            .and_then(|payload| payload.get("attachment"));
        let has_read_metadata = |attachment: &agena_domain::AttachmentItem| {
            descriptor_rendered
                && (raw.attachments.len() == 1
                    || read_descriptor.is_some_and(|descriptor| {
                        let name = descriptor["filename"]
                            .as_str()
                            .or_else(|| descriptor["path"].as_str()?.rsplit(['/', '\\']).next());
                        name.is_some()
                            && name == attachment.filename.as_deref()
                            && descriptor["mime"].as_str() == Some(attachment.mime.as_str())
                            && attachment
                                .size_bytes
                                .is_none_or(|size| descriptor["size_bytes"].as_u64() == Some(size))
                    }))
        };
        let existing_media = blocks
            .iter()
            .filter_map(|block| match block {
                ViewBlock::Media { artifact, .. } => Some(artifact.uri.as_str()),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let mut media = Vec::new();
        let mut seen = HashSet::new();
        let mut fallback = Vec::new();
        for (index, attachment) in raw
            .attachments
            .iter()
            .take(Self::MAX_DOCUMENT_BLOCKS - 1)
            .enumerate()
        {
            let (scheme, location, reason, inline_size) = match &attachment.source {
                AttachmentSource::Url { url } | AttachmentSource::DataUrl { url } => {
                    ("url", url.as_str(), None, url.len())
                }
                AttachmentSource::Base64 { data } => ("base64", data.as_str(), None, data.len()),
                AttachmentSource::ProviderData { route, data } => (
                    "provider",
                    route.as_str(),
                    Some("Available through the provider"),
                    data.len(),
                ),
                AttachmentSource::FileId { file_id } => {
                    ("file-id", file_id.as_str(), None, file_id.len())
                }
                AttachmentSource::LocalPath { path } => ("file", path.as_str(), None, path.len()),
                AttachmentSource::Unavailable { reason } => {
                    let reason = if reason.trim().is_empty() {
                        "Attachment unavailable"
                    } else {
                        reason.as_str()
                    };
                    ("unavailable", reason, Some(reason), 0)
                }
            };
            let oversized = inline_size > Self::MAX_DOCUMENT_BYTES - 512;
            let identity = (
                scheme,
                location,
                attachment.mime.as_str(),
                attachment.filename.as_deref(),
                attachment.sha256.as_deref(),
            );
            if !seen.insert(identity) {
                continue;
            }
            if !oversized && !matches!(&attachment.source, AttachmentSource::ProviderData { .. }) {
                let artifact = Self::attachment_artifact(attachment);
                if !existing_media.contains(artifact.uri.as_str()) {
                    media.push(ViewBlock::Media {
                        id: Some(if raw.attachments.len() == 1 {
                            "media".into()
                        } else {
                            format!("media-{index}")
                        }),
                        artifact,
                    });
                }
            }
            if let Some(reason) =
                reason.or(oversized.then_some("Attachment exceeds the inline preview limit"))
            {
                fallback.push((attachment, Self::bounded_generic_text(reason)));
            }
        }
        blocks.extend(media);

        if let [(attachment, reason)] = fallback.as_slice() {
            let id = "attachments";
            let (title, fields) = if has_read_metadata(attachment) {
                ("Attachment availability", vec![("Reason", reason.clone())])
            } else {
                (
                    "Attachment",
                    vec![
                        ("Kind", attachment.kind.to_string()),
                        ("Label", attachment.summary_label()),
                        ("MIME", attachment.mime.clone()),
                        ("Source", reason.clone()),
                        (
                            "Size",
                            attachment
                                .size_bytes
                                .map(|size| format!("{size} bytes"))
                                .unwrap_or_default(),
                        ),
                    ],
                )
            };
            blocks.push(Self::details_block(id, title, &fields));
        } else if !fallback.is_empty() {
            let rows = fallback
                .into_iter()
                .map(|(attachment, reason)| {
                    vec![
                        json!(attachment.summary_label()),
                        if has_read_metadata(attachment) {
                            Value::Null
                        } else {
                            json!(attachment.mime)
                        },
                        json!(reason),
                    ]
                })
                .collect();
            blocks.extend(Self::table_block(
                "attachments",
                vec!["Label", "MIME", "Availability"],
                rows,
            ));
        }
        if raw.attachments.len() >= Self::MAX_DOCUMENT_BLOCKS {
            blocks.push(Self::markdown_block(
                "attachments-omitted",
                "Some attachments were omitted from this view.",
            ));
        }
    }
}
