//! Ephemeral HTTP media download bridge for remote MCP clients.
//!
//! Web-based AI clients connecting over Streamable HTTP MCP often cannot
//! inspect inline binary `image` blocks returned by MCP tools, or strip them
//! at the connector layer. To make rich media (screenshots, images, PDFs,
//! audio) accessible inside the client's own sandbox, Agena transcodes raster
//! images to compact JPEG, stores the bytes briefly in memory behind an
//! unguessable 256-bit capability token, and returns a short-lived download
//! URL alongside the tool's text output.

use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::Mutex,
    time::{Duration, Instant},
};

use agena_domain::{AttachmentItem, AttachmentKind, AttachmentSource};
use axum::{
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use super::*;

pub(super) const MCP_MEDIA_ROUTE: &str = "/mcp/media/{token}/{filename}";
pub(super) const MCP_MEDIA_TTL: Duration = Duration::from_secs(5 * 60);
pub(super) const MCP_MEDIA_MAX_DOWNLOADS: u8 = 5;
pub(super) const MCP_MEDIA_MAX_ENTRY_BYTES: usize = 20 * 1024 * 1024;
pub(super) const MCP_MEDIA_MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MCP_MEDIA_JPEG_MAX_DIMENSION: u32 = 2560;
const MCP_MEDIA_JPEG_QUALITY: u8 = 82;

struct EphemeralMediaEntry {
    bytes: Vec<u8>,
    mime: String,
    filename: String,
    created_at: Instant,
    expires_at: Instant,
    remaining_downloads: u8,
}

struct EphemeralMediaStoreInner {
    entries: HashMap<String, EphemeralMediaEntry>,
    total_bytes: usize,
}

pub(super) struct EphemeralMediaStore {
    inner: Mutex<EphemeralMediaStoreInner>,
    ttl: Duration,
    max_downloads: u8,
    max_entry_bytes: usize,
    max_total_bytes: usize,
}

#[derive(Debug, Clone)]
pub(super) struct RegisteredMedia {
    pub(super) token: String,
    pub(super) filename: String,
    pub(super) mime: String,
    pub(super) size_bytes: usize,
    pub(super) dimensions: Option<(u32, u32)>,
    pub(super) ttl_secs: u64,
    pub(super) max_downloads: u8,
}

#[derive(Debug, Clone)]
pub(super) struct PublishedMcpMedia {
    pub(super) url: String,
    pub(super) filename: String,
    pub(super) mime: String,
    pub(super) size_bytes: usize,
    pub(super) dimensions: Option<(u32, u32)>,
    pub(super) ttl_secs: u64,
    pub(super) max_downloads: u8,
}

#[derive(Debug, Clone)]
pub(super) struct ServedMedia {
    pub(super) bytes: Vec<u8>,
    pub(super) mime: String,
    pub(super) filename: String,
}

#[derive(Debug, Clone)]
pub(super) struct PreparedMcpMedia {
    pub(super) bytes: Vec<u8>,
    pub(super) mime: String,
    pub(super) filename: String,
    pub(super) dimensions: Option<(u32, u32)>,
}

impl EphemeralMediaStore {
    pub(super) fn new() -> Self {
        Self::with_limits(
            MCP_MEDIA_TTL,
            MCP_MEDIA_MAX_DOWNLOADS,
            MCP_MEDIA_MAX_ENTRY_BYTES,
            MCP_MEDIA_MAX_TOTAL_BYTES,
        )
    }

    pub(super) fn with_limits(
        ttl: Duration,
        max_downloads: u8,
        max_entry_bytes: usize,
        max_total_bytes: usize,
    ) -> Self {
        Self {
            inner: Mutex::new(EphemeralMediaStoreInner {
                entries: HashMap::new(),
                total_bytes: 0,
            }),
            ttl,
            max_downloads: max_downloads.max(1),
            max_entry_bytes,
            max_total_bytes,
        }
    }

    pub(super) fn register(
        &self,
        bytes: Vec<u8>,
        mime: String,
        filename: String,
        dimensions: Option<(u32, u32)>,
    ) -> Result<RegisteredMedia, String> {
        let size_bytes = bytes.len();
        if size_bytes == 0 {
            return Err("media payload is empty".to_owned());
        }
        if size_bytes > self.max_entry_bytes {
            return Err(format!(
                "media payload ({size_bytes} bytes) exceeds limit ({} bytes)",
                self.max_entry_bytes
            ));
        }

        let mut token_bytes = [0u8; 32];
        getrandom::fill(&mut token_bytes)
            .map_err(|error| format!("failed to generate media token: {error}"))?;
        let token = URL_SAFE_NO_PAD.encode(token_bytes);
        let safe_filename = sanitize_media_filename(&filename, &mime);
        let now = Instant::now();
        let expires_at = now + self.ttl;

        let mut guard = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        prune_expired(&mut guard, now);

        while guard.total_bytes.saturating_add(size_bytes) > self.max_total_bytes {
            let Some(oldest_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = guard.entries.remove(&oldest_key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes.len());
            }
        }

        guard.total_bytes = guard.total_bytes.saturating_add(size_bytes);
        guard.entries.insert(
            token.clone(),
            EphemeralMediaEntry {
                bytes,
                mime: mime.clone(),
                filename: safe_filename.clone(),
                created_at: now,
                expires_at,
                remaining_downloads: self.max_downloads,
            },
        );

        Ok(RegisteredMedia {
            token,
            filename: safe_filename,
            mime,
            size_bytes,
            dimensions,
            ttl_secs: self.ttl.as_secs(),
            max_downloads: self.max_downloads,
        })
    }

    pub(super) fn take(&self, token: &str, requested_filename: &str) -> Option<ServedMedia> {
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        prune_expired(&mut guard, now);

        let matches_entry = guard.entries.get(token).is_some_and(|entry| {
            entry.filename == requested_filename
                && now < entry.expires_at
                && entry.remaining_downloads > 0
        });
        if !matches_entry {
            return None;
        }

        let remove_after = guard
            .entries
            .get(token)
            .is_some_and(|entry| entry.remaining_downloads <= 1);
        if remove_after {
            let removed = guard.entries.remove(token)?;
            guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes.len());
            Some(ServedMedia {
                bytes: removed.bytes,
                mime: removed.mime,
                filename: removed.filename,
            })
        } else {
            let entry = guard.entries.get_mut(token)?;
            entry.remaining_downloads -= 1;
            Some(ServedMedia {
                bytes: entry.bytes.clone(),
                mime: entry.mime.clone(),
                filename: entry.filename.clone(),
            })
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entries
            .len()
    }
}

fn prune_expired(inner: &mut EphemeralMediaStoreInner, now: Instant) {
    inner.entries.retain(|_, entry| {
        if now >= entry.expires_at || entry.remaining_downloads == 0 {
            inner.total_bytes = inner.total_bytes.saturating_sub(entry.bytes.len());
            false
        } else {
            true
        }
    });
}

pub(super) fn sanitize_media_filename(raw: &str, mime: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim();

    let mut sanitized = String::with_capacity(base.len().min(120));
    for ch in base.chars() {
        if sanitized.len() >= 120 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            sanitized.push(ch);
        } else if ch.is_whitespace() {
            sanitized.push('_');
        }
    }
    let sanitized = sanitized.trim_matches('.').trim_matches('_').to_owned();
    if !sanitized.is_empty() && sanitized != "." && sanitized != ".." {
        return sanitized;
    }

    let ext = match mime.split(';').next().unwrap_or("").trim() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "video/mp4" => "mp4",
        _ => "bin",
    };
    format!("media.{ext}")
}

pub(super) fn replace_extension_with_jpg(filename: &str) -> String {
    let safe = sanitize_media_filename(filename, "image/jpeg");
    if let Some((stem, _ext)) = safe.rsplit_once('.')
        && !stem.is_empty()
    {
        return format!("{stem}.jpg");
    }
    format!("{safe}.jpg")
}

fn decode_attachment_bytes(source: &AttachmentSource) -> Option<Vec<u8>> {
    match source {
        AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. } => {
            STANDARD.decode(data.trim()).ok()
        }
        AttachmentSource::DataUrl { url } => {
            let rest = url.trim().strip_prefix("data:")?;
            let (meta, payload) = rest.split_once(',')?;
            if !meta
                .split(';')
                .any(|part| part.trim().eq_ignore_ascii_case("base64"))
            {
                return None;
            }
            STANDARD.decode(payload.trim()).ok()
        }
        AttachmentSource::LocalPath { path } => {
            let path = FsPath::new(path);
            let metadata = std::fs::metadata(path).ok()?;
            if !metadata.is_file() || metadata.len() > MCP_MEDIA_MAX_ENTRY_BYTES as u64 {
                return None;
            }
            std::fs::read(path).ok()
        }
        AttachmentSource::Url { .. }
        | AttachmentSource::FileId { .. }
        | AttachmentSource::Unavailable { .. } => None,
    }
}

/// Extract raw bytes from an `AttachmentItem` and transcode raster images to
/// compact JPEG so remote web AI clients receive small, universally supported
/// `.jpg` files.
pub(super) fn prepare_attachment_for_mcp_media(
    attachment: &AttachmentItem,
) -> Option<PreparedMcpMedia> {
    let raw_bytes = decode_attachment_bytes(&attachment.source)?;
    if raw_bytes.is_empty() {
        return None;
    }

    let raw_mime = attachment
        .mime
        .trim()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let base_name = attachment
        .filename
        .as_deref()
        .or(attachment.title.as_deref())
        .or(match &attachment.source {
            AttachmentSource::LocalPath { path } => Some(path.as_str()),
            _ => None,
        })
        .unwrap_or("attachment");

    let is_raster_image = (attachment.kind == AttachmentKind::Image
        || raw_mime.starts_with("image/"))
        && raw_mime != "image/svg+xml";

    if is_raster_image {
        match agena_runtime_tools::media_input::transcode_image_to_jpeg(
            &raw_bytes,
            MCP_MEDIA_JPEG_MAX_DIMENSION,
            MCP_MEDIA_JPEG_QUALITY,
        ) {
            Ok(jpeg) => {
                return Some(PreparedMcpMedia {
                    bytes: jpeg.bytes,
                    mime: "image/jpeg".to_owned(),
                    filename: replace_extension_with_jpg(base_name),
                    dimensions: Some((jpeg.width, jpeg.height)),
                });
            }
            Err(error) => {
                tracing::warn!(
                    target: "agena::server::mcp",
                    mime = %raw_mime,
                    %error,
                    "failed to transcode MCP image attachment to JPEG; falling back to original bytes"
                );
            }
        }
    }

    let mime = if raw_mime.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        raw_mime
    };
    let dimensions = attachment.width.zip(attachment.height);
    Some(PreparedMcpMedia {
        bytes: raw_bytes,
        mime: mime.clone(),
        filename: sanitize_media_filename(base_name, &mime),
        dimensions,
    })
}

pub(super) fn media_base_url_for_resource(resource: &str) -> String {
    let trimmed = resource.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix(MCP_PATH)
        && !prefix.is_empty()
    {
        return prefix.to_owned();
    }
    issuer_for_resource(resource)
}

pub(super) fn build_mcp_media_url(base_url: &str, token: &str, filename: &str) -> String {
    append_public_endpoint(base_url, &format!("/mcp/media/{token}/{filename}"))
}

pub(super) fn format_mcp_media_appendix(published: &[PublishedMcpMedia]) -> String {
    if published.is_empty() {
        return String::new();
    }
    let ttl_secs = published[0].ttl_secs;
    let max_downloads = published[0].max_downloads;
    let mut lines = Vec::with_capacity(published.len() + 2);
    lines.push(format!(
        "Media attachments (temporary download URLs, valid for {ttl_secs}s, up to {max_downloads} downloads each):"
    ));
    for item in published {
        let dims = item
            .dimensions
            .map(|(w, h)| format!(", {w}x{h}"))
            .unwrap_or_default();
        lines.push(format!(
            "- {} ({}, {} bytes{}): {}",
            item.filename, item.mime, item.size_bytes, dims, item.url
        ));
    }
    let example = &published[0];
    lines.push(format!(
        "To inspect an attachment locally in your sandbox, download it with curl (for example: `curl -sL \"{}\" -o /tmp/{}`) and open the saved file with your local file/image viewer tool.",
        example.url, example.filename
    ));
    lines.join("\n")
}

pub(super) async fn serve_mcp_media(
    State(state): State<Arc<McpServerState>>,
    Path((token, filename)): Path<(String, String)>,
) -> Response {
    let Some(media) = state.media.take(&token, &filename) else {
        let mut response = StatusCode::NOT_FOUND.into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    };

    let content_type = HeaderValue::from_str(&media.mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = HeaderValue::from_str(&format!(
        "inline; filename=\"{}\"",
        media.filename.replace('"', "")
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("inline"));

    let mut response = (StatusCode::OK, media.bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    response
}
