//! Shared, network-free input preparation. Reading bytes is not authorization
//! to send them. Callers own read/egress permissions and bind the result to a
//! concrete provider route before placing it in a model request.
use agena_domain::{AttachmentItem, AttachmentKind, AttachmentSource};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub const MAX_MEDIA_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_MEDIA_BATCH_BYTES: usize = 40 * 1024 * 1024;
pub const MAX_MEDIA_INPUTS: usize = 8;
pub const MAX_IMAGE_PIXELS: u64 = 40_000_000;
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedMedia {
    pub filename: String,
    pub mime: String,
    pub kind: AttachmentKind,
    pub size_bytes: u64,
    pub sha256: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

/// Private IPC payload. Ordinary PreparedMedia serialization intentionally
/// remains metadata-only so callers cannot accidentally log media bytes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparedMediaTransfer {
    pub filename: String,
    pub mime: String,
    pub kind: AttachmentKind,
    pub size_bytes: u64,
    pub sha256: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bytes_base64: String,
}

impl From<PreparedMedia> for PreparedMediaTransfer {
    fn from(prepared: PreparedMedia) -> Self {
        Self {
            filename: prepared.filename,
            mime: prepared.mime,
            kind: prepared.kind,
            size_bytes: prepared.size_bytes,
            sha256: prepared.sha256,
            width: prepared.width,
            height: prepared.height,
            bytes_base64: STANDARD.encode(prepared.bytes),
        }
    }
}

impl PreparedMediaTransfer {
    /// Validate the untrusted worker envelope without running an image or
    /// document decoder again in the host process.
    pub(crate) fn into_prepared(self) -> Result<PreparedMedia, String> {
        let max_encoded = MAX_MEDIA_BYTES.div_ceil(3) * 4;
        if self.size_bytes == 0
            || self.size_bytes > MAX_MEDIA_BYTES as u64
            || self.bytes_base64.len() > max_encoded
        {
            return Err("sandbox media payload exceeds the 20 MiB limit or is empty".into());
        }
        let bytes = STANDARD
            .decode(self.bytes_base64)
            .map_err(|_| "sandbox media returned invalid base64".to_owned())?;
        PreparedMedia {
            filename: self.filename,
            mime: self.mime,
            kind: self.kind,
            size_bytes: self.size_bytes,
            sha256: self.sha256,
            width: self.width,
            height: self.height,
            bytes: Vec::new(),
        }
        .validate_worker_bytes(bytes)
    }
}

impl PreparedMedia {
    pub(crate) fn validate_worker_bytes(mut self, bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.is_empty() || bytes.len() > MAX_MEDIA_BYTES {
            return Err("sandbox media payload exceeds the 20 MiB limit or is empty".into());
        }
        if self.filename.is_empty()
            || self.filename.len() > 1024
            || agena_domain::safe_attachment_filename(&self.filename) != self.filename
        {
            return Err("sandbox media returned an invalid filename".into());
        }
        let valid_mime = match self.kind {
            AttachmentKind::Image => matches!(
                self.mime.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ),
            AttachmentKind::Audio => matches!(
                self.mime.as_str(),
                "audio/wav"
                    | "audio/flac"
                    | "audio/aiff"
                    | "audio/aac"
                    | "audio/mpeg"
                    | "audio/ogg"
                    | "audio/mp4"
            ),
            AttachmentKind::Video => matches!(
                self.mime.as_str(),
                "video/quicktime" | "video/mp4" | "video/avi" | "video/webm"
            ),
            AttachmentKind::Pdf => self.mime == "application/pdf",
            AttachmentKind::File => self.mime == "text/plain",
        };
        if !valid_mime {
            return Err("sandbox media returned an inconsistent kind or MIME type".into());
        }
        match (self.kind, self.width, self.height) {
            (AttachmentKind::Image, Some(width), Some(height))
                if width > 0
                    && height > 0
                    && width <= 16384
                    && height <= 16384
                    && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS => {}
            (AttachmentKind::Image, _, _) => {
                return Err("sandbox image dimensions exceed supported limits".into());
            }
            (_, None, None) => {}
            _ => {
                return Err(
                    "sandbox non-image input unexpectedly contains image dimensions".into(),
                );
            }
        }
        if bytes.len() as u64 != self.size_bytes {
            return Err("sandbox media byte count does not match its metadata".into());
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        if !sha256.eq_ignore_ascii_case(&self.sha256) {
            return Err("sandbox media SHA-256 does not match its contents".into());
        }
        if self.kind == AttachmentKind::File {
            if bytes.len() > MAX_TEXT_BYTES {
                return Err("sandbox text input exceeds the 1 MiB limit".into());
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "sandbox text input is not UTF-8".to_owned())?;
            if text.contains('\0') {
                return Err("sandbox text input contains binary NUL bytes".into());
            }
        }
        self.sha256 = sha256;
        self.bytes = bytes;
        Ok(self)
    }

    /// Encodes this validated media payload into a base64 `AttachmentItem`.
    pub fn attachment(&self, route: Option<&str>) -> AttachmentItem {
        let data = STANDARD.encode(&self.bytes);
        AttachmentItem {
            kind: self.kind,
            mime: self.mime.clone(),
            source: match route {
                Some(route) => AttachmentSource::ProviderData {
                    route: route.into(),
                    data,
                },
                None => AttachmentSource::Base64 { data },
            },
            filename: Some(self.filename.clone()),
            title: None,
            size_bytes: Some(self.size_bytes),
            sha256: Some(self.sha256.clone()),
            width: self.width,
            height: self.height,
            duration_ms: None,
            page_count: None,
        }
    }
}
/// Reads, sniffs, and validates a local media file relative to `root`.
pub fn read_local(
    root: &Path,
    path: &str,
    expected_sha256: Option<&str>,
) -> Result<PreparedMedia, String> {
    if path.trim().is_empty() {
        return Err("media input path is empty".into());
    }
    let target = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let target = std::path::absolute(&target).map_err(|error| error.to_string())?;
    let file = crate::fs_broker::open_regular_file(&target)
        .map_err(|error| format!("cannot open media input: {error}"))?;
    read_open_media(file, &target, expected_sha256)
}

pub(crate) fn read_open_media(
    file: std::fs::File,
    target: &Path,
    expected_sha256: Option<&str>,
) -> Result<PreparedMedia, String> {
    let before = file.metadata().map_err(|e| e.to_string())?;
    if !before.is_file() {
        return Err("media input must be a regular file, not a directory/device/pipe".into());
    }
    if before.len() == 0 || before.len() > MAX_MEDIA_BYTES as u64 {
        return Err("media input must be nonempty and at most 20 MiB".into());
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&file)
        .take(MAX_MEDIA_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let after = file.metadata().map_err(|e| e.to_string())?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || bytes.len() as u64 != after.len()
    {
        return Err("media input changed while reading; select it again".into());
    }
    let filename = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("input");
    let prepared = from_bytes(filename, bytes, None)?;
    if expected_sha256.is_some_and(|hash| !hash.eq_ignore_ascii_case(&prepared.sha256)) {
        return Err("media input revision changed; no content was sent".into());
    }
    Ok(prepared)
}
/// Validates raw media bytes and constructs a `LoadedMediaInput` with detected MIME metadata.
pub fn from_bytes(
    filename: &str,
    bytes: Vec<u8>,
    declared_mime: Option<&str>,
) -> Result<PreparedMedia, String> {
    if bytes.is_empty() || bytes.len() > MAX_MEDIA_BYTES {
        return Err("media input must be nonempty and at most 20 MiB".into());
    }
    let filename = agena_domain::safe_attachment_filename(filename);
    let filename = if filename.is_empty() {
        "input".into()
    } else {
        filename
    };
    let raster = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    };
    let (kind, mime, width, height) = if let Some(mime) = raster {
        let (width, height) = validate_raster(&bytes, mime)?;
        (
            AttachmentKind::Image,
            mime.to_owned(),
            Some(width),
            Some(height),
        )
    } else if bytes.starts_with(b"%PDF-") {
        (AttachmentKind::Pdf, "application/pdf".into(), None, None)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        (AttachmentKind::Audio, "audio/wav".into(), None, None)
    } else if bytes.starts_with(b"fLaC") {
        (AttachmentKind::Audio, "audio/flac".into(), None, None)
    } else if bytes.starts_with(b"FORM") && matches!(bytes.get(8..12), Some(b"AIFF" | b"AIFC")) {
        (AttachmentKind::Audio, "audio/aiff".into(), None, None)
    } else if bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0xf6 == 0xf0 {
        (AttachmentKind::Audio, "audio/aac".into(), None, None)
    } else if bytes.starts_with(b"ID3")
        || bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0
    {
        (AttachmentKind::Audio, "audio/mpeg".into(), None, None)
    } else if bytes.starts_with(b"OggS") {
        (AttachmentKind::Audio, "audio/ogg".into(), None, None)
    } else if bytes.get(4..8) == Some(b"ftyp") {
        match bytes.get(8..12) {
            Some(b"M4A " | b"M4B " | b"M4P ") => (AttachmentKind::Audio, "audio/mp4".into(), None, None),
            Some(b"qt  ") => (AttachmentKind::Video, "video/quicktime".into(), None, None),
            Some(b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"avif" | b"avis") => return Err("HEIF/AVIF media is not supported by this preparation path; convert the image to PNG/JPEG first".into()),
            _ => (AttachmentKind::Video, "video/mp4".into(), None, None),
        }
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"AVI ") {
        (AttachmentKind::Video, "video/avi".into(), None, None)
    } else if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        (AttachmentKind::Video, "video/webm".into(), None, None)
    } else {
        let name = filename.to_ascii_lowercase();
        if [
            ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".pdf", ".mp3", ".wav",
            ".mp4", ".m4a", ".m4b", ".flac", ".aac", ".aiff", ".aif", ".ogg", ".mov", ".webm",
            ".avi", ".heic", ".heif", ".avif",
        ]
        .iter()
        .any(|ext| name.ends_with(ext))
        {
            return Err("media bytes do not match a supported image/document format; filename extensions are not proof".into());
        }
        if bytes.len() > MAX_TEXT_BYTES {
            return Err("text model inputs must be at most 1 MiB; select a smaller file".into());
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "unsupported binary input; use an explicitly supported media format")?;
        if text.contains('\0') {
            return Err("binary NUL bytes are not valid text model inputs".into());
        }
        (AttachmentKind::File, "text/plain".into(), None, None)
    };
    if let Some(declared) = declared_mime
        .map(|m| m.split(';').next().unwrap_or(m).trim())
        .filter(|m| !m.is_empty() && *m != "application/octet-stream")
    {
        let normalized_declared =
            agena_domain::normalize_attachment_mime(declared, Some(&filename));
        let normalized = if normalized_declared == "image/jpg" {
            "image/jpeg"
        } else {
            normalized_declared.as_str()
        };
        if normalized != mime
            && !(kind == AttachmentKind::File
                && (normalized.starts_with("text/")
                    || matches!(
                        normalized,
                        "application/json" | "application/xml" | "application/yaml"
                    )))
        {
            return Err(format!(
                "declared MIME {declared} does not match actual content {mime}"
            ));
        }
    }
    Ok(PreparedMedia {
        filename,
        mime,
        kind,
        size_bytes: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&bytes)),
        width,
        height,
        bytes,
    })
}

/// Verify the declared format, header dimensions and bounded decode for both
/// incoming media and generated raster artifacts.
pub(crate) fn validate_raster(bytes: &[u8], declared_mime: &str) -> Result<(u32, u32), String> {
    use image::ImageFormat;
    let format = image::guess_format(bytes).map_err(|_| "unrecognized raster image")?;
    let mime = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        _ => return Err("unsupported raster format".into()),
    };
    let declared = if declared_mime == "image/jpg" {
        "image/jpeg"
    } else {
        declared_mime
    };
    if declared != mime {
        return Err("declared MIME does not match image bytes".into());
    }
    let size =
        imagesize::blob_size(bytes).map_err(|_| "image has invalid or incomplete dimensions")?;
    if size.width == 0
        || size.height == 0
        || size.width > 16384
        || size.height > 16384
        || size.width as u64 * size.height as u64 > MAX_IMAGE_PIXELS
    {
        return Err("image dimensions exceed the 40 megapixel/16384 pixel limit".into());
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|_| "image content is corrupt or exceeds decoded-memory limits")?;
    if decoded.width() as usize != size.width || decoded.height() as usize != size.height {
        return Err("image dimensions changed during decoding".into());
    }
    Ok((decoded.width(), decoded.height()))
}

/// Output of transcoding a raster image into a compact JPEG payload.
#[derive(Debug, Clone)]
pub struct TranscodedJpeg {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decode a raster image (PNG, JPEG, WebP, GIF, BMP), optionally downscale it
/// so neither dimension exceeds `max_dimension`, flatten any alpha channel onto
/// a white background, and encode as baseline JPEG at the requested `quality`
/// (clamped to `1..=100`).
pub fn transcode_image_to_jpeg(
    bytes: &[u8],
    max_dimension: u32,
    quality: u8,
) -> Result<TranscodedJpeg, String> {
    let format = image::guess_format(bytes).map_err(|_| "unrecognized raster image".to_owned())?;
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
            | image::ImageFormat::Bmp
    ) {
        return Err("unsupported raster format".to_owned());
    }
    let size = imagesize::blob_size(bytes)
        .map_err(|_| "image has invalid or incomplete dimensions".to_owned())?;
    if size.width == 0
        || size.height == 0
        || size.width > 16384
        || size.height > 16384
        || size.width as u64 * size.height as u64 > MAX_IMAGE_PIXELS
    {
        return Err("image dimensions exceed the 40 megapixel/16384 pixel limit".to_owned());
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4);
    reader.limits(limits);
    let mut decoded = reader
        .decode()
        .map_err(|_| "image content is corrupt or exceeds decoded-memory limits".to_owned())?;
    if max_dimension > 0 && (decoded.width() > max_dimension || decoded.height() > max_dimension) {
        decoded = decoded.resize(
            max_dimension,
            max_dimension,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let width = decoded.width();
    let height = decoded.height();
    let rgba = decoded.to_rgba8();
    let mut rgb_raw = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        if a == 255 {
            rgb_raw.push(r);
            rgb_raw.push(g);
            rgb_raw.push(b);
        } else if a == 0 {
            rgb_raw.push(255);
            rgb_raw.push(255);
            rgb_raw.push(255);
        } else {
            let alpha = u16::from(a);
            let inv_alpha = 255 - alpha;
            rgb_raw.push(((u16::from(r) * alpha + 255 * inv_alpha + 127) / 255) as u8);
            rgb_raw.push(((u16::from(g) * alpha + 255 * inv_alpha + 127) / 255) as u8);
            rgb_raw.push(((u16::from(b) * alpha + 255 * inv_alpha + 127) / 255) as u8);
        }
    }
    let rgb = image::RgbImage::from_raw(width, height, rgb_raw)
        .ok_or_else(|| "failed to construct RGB buffer for JPEG encoding".to_owned())?;
    let mut output = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality.clamp(1, 100));
    encoder
        .encode_image(&rgb)
        .map_err(|error| format!("JPEG encoding failed: {error}"))?;
    Ok(TranscodedJpeg {
        bytes: output,
        width,
        height,
    })
}
