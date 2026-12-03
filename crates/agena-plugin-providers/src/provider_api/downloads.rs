use super::{
    AttachmentItem, AttachmentKind, AttachmentSource, MAX_TRANSCRIPT_PREVIEW, PluginError,
    ResourceResponse, Result, Service,
    accounting::BatchResults,
    invalid, json, official_service,
    transfer::{CHUNK, MAX_DOWNLOAD, StagedFile, TransferBudget, reserve},
};
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub(super) struct OutputTarget {
    directory: PathBuf,
    explicit_path: Option<PathBuf>,
    managed: bool,
}

impl OutputTarget {
    pub(super) async fn authorize(service: &Service<'_>, path: Option<&str>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::managed(service));
        };
        let path = official_service::resolve_local_path(service.root, path)?;
        let path = tokio::task::spawn_blocking(move || {
            agena_runtime_tools::canonicalize_mutation_path(&path)
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
        agena_plugin_support::permissions::require_path(
            service.host.as_ref(),
            agena_domain::PathKind::Write,
            &path.to_string_lossy(),
        )
        .await?;
        let directory = path
            .parent()
            .filter(|_| path.file_name().is_some())
            .ok_or_else(|| invalid("output_path must name a file"))?
            .to_owned();
        Ok(Self {
            managed: path.starts_with(service.layout.root()),
            directory,
            explicit_path: Some(path),
        })
    }

    pub(super) fn managed(service: &Service<'_>) -> Self {
        Self {
            directory: service
                .layout
                .artifacts_dir(service.root)
                .join("provider-tools")
                .join(service.provider),
            explicit_path: None,
            managed: true,
        }
    }

    fn path(&self, extension: &str) -> PathBuf {
        self.explicit_path.clone().unwrap_or_else(|| {
            self.directory
                .join(format!("{}.{}", uuid::Uuid::new_v4().simple(), extension))
        })
    }
}

pub(super) fn content_length(response: &reqwest::Response) -> Option<u64> {
    // The sandbox HTTP pipe has no size hint, but retains the upstream header.
    response.content_length().or_else(|| {
        if response.headers().contains_key("content-encoding") {
            return None;
        }
        response
            .headers()
            .get("content-length")?
            .to_str()
            .ok()?
            .parse()
            .ok()
    })
}

pub(super) struct Download {
    pub(super) batch_results: bool,
    pub(super) transcript: bool,
    pub(super) mime: String,
    pub(super) request_id: Option<String>,
}

impl Download {
    pub(super) async fn persist(
        self,
        service: &Service<'_>,
        target: &OutputTarget,
        response: reqwest::Response,
        budget: Option<TransferBudget>,
    ) -> ResourceResponse {
        let length = content_length(&response);
        let mut receipt = ResourceResponse::unmeasured(json!({"request_id":self.request_id}));
        let mut prefix = Vec::new();
        let mut batch = self.batch_results.then(BatchResults::default);
        let mut accounting_error = None;
        let artifact = async {
            if length.is_some_and(|length| length > MAX_DOWNLOAD) {
                return Err(invalid("provider file exceeds the download byte limit"));
            }
            let size = length.unwrap_or(MAX_DOWNLOAD);
            let _budget = match budget {
                Some(budget) => budget,
                None => reserve(size).await?,
            };
            let bytes = response.bytes_stream().map(|chunk| {
                chunk.map_err(|error| {
                    official_service::provider_transport_error(
                        service.provider,
                        "download",
                        &error,
                        Some(&service.connection),
                    )
                })
            });
            store(target, &self.mime, bytes, size, |chunk| {
                if self.transcript {
                    prefix.extend_from_slice(
                        &chunk[..chunk.len().min(MAX_TRANSCRIPT_PREVIEW - prefix.len())],
                    );
                }
                if let Some(results) = &mut batch
                    && let Err(error) = results.push(chunk)
                {
                    accounting_error = Some(error);
                    batch = None;
                }
            })
            .await
        }
        .await;
        match artifact {
            Ok(attachment) => {
                receipt.value["download"] = json!(&attachment);
                receipt.attachments.push(attachment);
                if let Some(batch) = batch {
                    match batch.finish() {
                        Ok(usage) => receipt.batch_usage = usage,
                        Err(error) => accounting_error = Some(error),
                    }
                }
            }
            Err(error) => receipt
                .persistence_warnings
                .push(error.failure.user.fallback),
        }
        if let Some(error) = accounting_error {
            receipt.accounting_warning = Some(error.failure.user.fallback);
        }
        if !prefix.is_empty() {
            receipt.value["transcript_preview"] = json!(String::from_utf8_lossy(&prefix).trim());
        }
        receipt
    }
}

pub(super) async fn save_binary(
    target: &OutputTarget,
    mime: &str,
    bytes: &[u8],
) -> Result<AttachmentItem> {
    store(
        target,
        mime,
        futures_util::stream::iter(bytes.chunks(CHUNK).map(Ok)),
        bytes.len() as u64,
        |_| {},
    )
    .await
}

pub(super) async fn store<B: AsRef<[u8]>>(
    target: &OutputTarget,
    mime: &str,
    mut stream: impl Stream<Item = Result<B>> + Unpin,
    limit: u64,
    mut observe: impl FnMut(&[u8]),
) -> Result<AttachmentItem> {
    let pcm_rate = pcm_rate(mime)?;
    let directory = target.directory.clone();
    let managed = target.managed;
    let explicit = target.explicit_path.is_some();
    let (stage, file) = tokio::task::spawn_blocking(move || {
        if explicit {
            check_destination(&directory)?;
        }
        StagedFile::create(&directory, managed)
    })
    .await
    .map_err(|error| PluginError::internal_error(&error))?
    .map_err(write_error)?;
    let mut file = tokio::fs::File::from_std(file);
    if pcm_rate.is_some() {
        file.write_all(&[0; 44]).await.map_err(write_error)?;
    }
    let mut sha256 = Sha256::new();
    let mut size = 0;
    let mut magic = Vec::with_capacity(12);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let bytes = chunk.as_ref();
        if bytes.len() as u64 > limit - size {
            return Err(invalid("provider file exceeds the download byte limit"));
        }
        size += bytes.len() as u64;
        magic.extend_from_slice(&bytes[..bytes.len().min(12 - magic.len())]);
        observe(bytes);
        if pcm_rate.is_none() {
            sha256.update(bytes);
        }
        // Tokio's file writer retains at most one bounded chunk.
        for piece in bytes.chunks(CHUNK) {
            file.write_all(piece).await.map_err(write_error)?;
        }
    }
    let mime = if let Some(rate) = pcm_rate {
        if !size.is_multiple_of(2) {
            return Err(invalid("invalid provider PCM format"));
        }
        let header = wav_header(size as u32, rate);
        file.rewind().await.map_err(write_error)?;
        file.write_all(&header).await.map_err(write_error)?;
        file.rewind().await.map_err(write_error)?;
        // The RIFF length is only known at EOF for chunked downloads.
        let mut buffer = vec![0; CHUNK];
        loop {
            let count = file.read(&mut buffer).await.map_err(write_error)?;
            if count == 0 {
                break;
            }
            sha256.update(&buffer[..count]);
        }
        size += header.len() as u64;
        "audio/wav"
    } else if mime.starts_with("image/") {
        official_service::image_mime(&magic).unwrap_or(mime)
    } else if mime.starts_with("audio/")
        && (magic.starts_with(b"ID3")
            || (magic.len() > 1 && magic[0] == 0xff && magic[1] & 0xe0 == 0xe0))
    {
        "audio/mpeg"
    } else {
        mime
    };
    file.flush().await.map_err(write_error)?;
    file.sync_all().await.map_err(write_error)?;
    drop(file);
    let (kind, extension) = attachment_type(mime);
    let path = target.path(extension);
    let destination = path.clone();
    let cancellation = agena_plugin_host::current_plugin_call_completion()
        .map(|completion| completion.cancellation_token())
        .unwrap_or_default();
    let _cancel_publication = cancellation.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        agena_runtime_tools::with_file_mutation_locks(std::slice::from_ref(&destination), || {
            if cancellation.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "provider output cancelled",
                ));
            }
            if explicit {
                check_destination(&destination)?;
            }
            stage.publish(&destination)
        })?
    })
    .await
    .map_err(|error| PluginError::internal_error(&error))?
    .map_err(write_error)?;
    Ok(AttachmentItem {
        kind,
        mime: mime.into(),
        source: AttachmentSource::LocalPath {
            path: path.to_string_lossy().into_owned(),
        },
        filename: path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
        title: Some("Provider output".into()),
        size_bytes: Some(size),
        sha256: Some(hex::encode(sha256.finalize())),
        width: None,
        height: None,
        duration_ms: None,
        page_count: None,
    })
}

fn check_destination(path: &Path) -> io::Result<()> {
    if agena_runtime_tools::canonicalize_mutation_path(path) != path {
        return Err(io::Error::other(
            "authorized output path changed before publication",
        ));
    }
    Ok(())
}

fn write_error(error: io::Error) -> PluginError {
    PluginError::internal(format!("cannot persist provider output: {error}"))
}

fn pcm_rate(mime: &str) -> Result<Option<u32>> {
    let normalized = mime.to_ascii_lowercase();
    if !normalized.starts_with("audio/pcm") && !normalized.starts_with("audio/l16") {
        return Ok(None);
    }
    let rate = normalized
        .split(';')
        .find_map(|parameter| parameter.trim().strip_prefix("rate=")?.parse().ok())
        .unwrap_or(24000);
    if !(8000..=192000).contains(&rate) {
        return Err(invalid("invalid provider PCM format"));
    }
    Ok(Some(rate))
}

fn wav_header(size: u32, rate: u32) -> [u8; 44] {
    let mut header =
        *b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\x02\0\x10\0data\0\0\0\0";
    header[4..8].copy_from_slice(&(36 + size).to_le_bytes());
    header[24..28].copy_from_slice(&rate.to_le_bytes());
    header[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    header[40..44].copy_from_slice(&size.to_le_bytes());
    header
}

fn attachment_type(mime: &str) -> (AttachmentKind, &'static str) {
    let kind = if mime.starts_with("image/") {
        AttachmentKind::Image
    } else if mime.starts_with("audio/") {
        AttachmentKind::Audio
    } else if mime.starts_with("video/") {
        AttachmentKind::Video
    } else if mime.starts_with("application/pdf") {
        AttachmentKind::Pdf
    } else {
        AttachmentKind::File
    };
    let extension = match mime.split(';').next().unwrap_or(mime).trim() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "video/mp4" => "mp4",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "application/x-ndjson" | "application/jsonl" => "jsonl",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/vtt" => "vtt",
        "application/x-subrip" => "srt",
        "audio/opus" => "opus",
        "audio/aac" => "aac",
        _ => "bin",
    };
    (kind, extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[tokio::test]
    async fn binary_download_limits_are_cumulative_and_only_complete_artifacts_are_published() {
        let directory = crate::TestDirectory::new();
        let final_path = directory.0.join("provider.bin");
        let target = OutputTarget {
            directory: directory.0.clone(),
            explicit_path: Some(final_path.clone()),
            managed: false,
        };
        let chunks = [Ok(b"one"), Ok(b"two")];
        let error = store(
            &target,
            "application/octet-stream",
            stream::iter(chunks),
            5,
            |_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, agena_plugin_sdk::PluginErrorKind::InvalidParams);
        assert!(!final_path.exists());
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);

        let chunks = [Ok(b"one"), Ok(b"two")];
        let attachment = store(
            &target,
            "application/octet-stream",
            stream::iter(chunks),
            6,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), b"onetwo");
        assert_eq!(
            attachment.sha256,
            Some(hex::encode(Sha256::digest(b"onetwo")))
        );
        assert_eq!(attachment.size_bytes, Some(6));
        assert!(
            save_binary(&target, "application/octet-stream", b"replace")
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&final_path).unwrap(), b"onetwo");
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn streamed_pcm_is_hashed_as_the_published_wav() {
        let directory = crate::TestDirectory::new();
        let final_path = directory.0.join("provider.wav");
        let target = OutputTarget {
            directory: directory.0.clone(),
            explicit_path: Some(final_path.clone()),
            managed: false,
        };
        let chunks = [Ok([1_u8, 2]), Ok([3, 4])];
        let attachment = store(
            &target,
            "audio/pcm;rate=24000",
            stream::iter(chunks),
            4,
            |_| {},
        )
        .await
        .unwrap();
        let bytes = std::fs::read(final_path).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[24..28], &24_000_u32.to_le_bytes());
        assert_eq!(&bytes[40..44], &4_u32.to_le_bytes());
        assert_eq!(&bytes[44..], &[1, 2, 3, 4]);
        assert_eq!(attachment.mime, "audio/wav");
        assert_eq!(attachment.sha256, Some(hex::encode(Sha256::digest(bytes))));
        assert_eq!(attachment.size_bytes, Some(48));
    }
}
