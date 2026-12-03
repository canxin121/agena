//! Bounded file snapshots and atomic publication for provider transfers.
use super::{Result, Service, invalid, official_service};
use agena_plugin_sdk::{PluginError, PluginErrorKind, host_api::HostProcessResources};
use agena_process::sandbox_http::WorkerCancellation;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
mod source;

use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::{Semaphore, SemaphorePermit},
};

pub(crate) const MAX_UPLOAD: u64 = 512 * 1024 * 1024;
pub(super) const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;
pub(super) const CHUNK: usize = 64 * 1024;
const MIB: u64 = 1024 * 1024;
const IN_FLIGHT_MIB: usize = 1024;
static IN_FLIGHT: Semaphore = Semaphore::const_new(IN_FLIGHT_MIB);

pub(crate) type TransferBudget = Arc<SemaphorePermit<'static>>;

pub(crate) async fn reserve(bytes: u64) -> Result<TransferBudget> {
    let units = bytes.div_ceil(MIB).max(1);
    if units > IN_FLIGHT_MIB as u64 {
        return Err(invalid(
            "provider transfer exceeds the in-flight byte budget",
        ));
    }
    IN_FLIGHT
        .acquire_many(units as u32)
        .await
        .map(Arc::new)
        .map_err(|error| PluginError::internal_error(&error))
}

/// Authorize and measure each part before staging any data. The measured
/// length becomes its immutable cap, including if the source grows later.
pub(crate) struct UploadInput {
    source: File,
    metadata: std::fs::Metadata,
    expected: Option<String>,
    staging_directory: PathBuf,
}

impl UploadInput {
    pub(crate) async fn authorize(
        service: &Service<'_>,
        path: &str,
        expected: Option<&str>,
        remaining: u64,
    ) -> Result<Self> {
        let path = official_service::resolve_local_path(service.root, path)?;
        let path = authorize_source(path, async |path: String| {
            agena_plugin_support::permissions::require_path(
                service.host.as_ref(),
                agena_domain::PathKind::Read,
                &path,
            )
            .await
        })
        .await?;
        if expected.is_some_and(|hash| {
            hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(invalid(
                "expected_sha256 must contain 64 hexadecimal characters",
            ));
        }
        let policy = agena_plugin_support::sandbox_operations::policy(
            service.host.as_ref(),
            HostProcessResources {
                reads: vec![path.to_str().expect("authorized UTF-8 path").to_owned()],
                ..Default::default()
            },
        )
        .await?;
        let (source, metadata) = tokio::task::spawn_blocking(move || {
            if !policy.disabled {
                agena_process::sandbox::validate_configured_resource_paths(std::slice::from_ref(
                    &path,
                ))
                .map_err(policy_error)?;
                let narrowed =
                    agena_process::worker::restrict_read(&policy, &path).map_err(policy_error)?;
                if narrowed.readonly_paths.first() != Some(&path) {
                    return Err(PluginError::from_kind(
                        PluginErrorKind::PolicyDenied,
                        "Upload target changed after authorization",
                    ));
                }
            }
            open_upload(&path, remaining)
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))??;
        Ok(Self {
            source,
            metadata,
            expected: expected.map(str::to_owned),
            staging_directory: service.layout.temp_dir(),
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.metadata.len()
    }

    pub(crate) async fn snapshot(self, budget: TransferBudget) -> Result<UploadSource> {
        let cancellation = agena_plugin_host::current_plugin_call_completion()
            .map(|completion| completion.cancellation_token());
        let size = self.size();
        let copying = budget.clone();
        // The host brokers this bounded raw-byte copy using the exact handle
        // admitted above. A sandbox worker reopening the name could get a
        // different file after the permission check or size reservation.
        let (file, sha256, stage) = tokio::task::spawn_blocking(move || {
            let _copying = copying;
            let (stage, mut file) = StagedFile::create(&self.staging_directory, true)?;
            let sha256 = self.copy_snapshot(&mut file, cancellation.as_ref())?;
            file.rewind()?;
            Ok::<_, io::Error>((file, sha256, stage))
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?
        .map_err(input_error)?;
        Ok(UploadSource {
            file: tokio::fs::File::from_std(file),
            size,
            sha256,
            _staging: stage,
            _budget: budget,
        })
    }

    fn copy_snapshot(
        mut self,
        destination: &mut File,
        cancellation: Option<&WorkerCancellation>,
    ) -> io::Result<String> {
        let size = self.size();
        let unchanged = |metadata: &std::fs::Metadata| {
            metadata.len() == size && metadata.modified().ok() == self.metadata.modified().ok()
        };
        if !unchanged(&self.source.metadata()?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload input changed before being read",
            ));
        }
        let mut buffer = vec![0; CHUNK];
        let mut digest = Sha256::new();
        let mut left = size;
        while left > 0 {
            if cancellation.is_some_and(WorkerCancellation::is_cancelled) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "upload snapshot cancelled",
                ));
            }
            let chunk = &mut buffer[..left.min(CHUNK as u64) as usize];
            self.source.read_exact(chunk)?;
            destination.write_all(chunk)?;
            digest.update(&*chunk);
            left -= chunk.len() as u64;
        }
        if !unchanged(&self.source.metadata()?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload input changed while being read",
            ));
        }
        let sha256 = hex::encode(digest.finalize());
        if self
            .expected
            .as_ref()
            .is_some_and(|expected| !sha256.eq_ignore_ascii_case(expected))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file changed: expected_sha256 does not match",
            ));
        }
        Ok(sha256)
    }
}

async fn authorize_source(
    path: PathBuf,
    require: impl AsyncFnOnce(String) -> Result<()>,
) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(invalid("upload requires an absolute resolved path"));
    }
    let path = tokio::fs::canonicalize(path).await.map_err(input_error)?;
    let authority = path
        .to_str()
        .ok_or_else(|| invalid("upload path is not UTF-8"))?;
    require(authority.to_owned()).await?;
    Ok(path)
}

fn policy_error(error: io::Error) -> PluginError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        PluginError::from_kind(PluginErrorKind::PolicyDenied, error)
    } else {
        input_error(error)
    }
}

fn open_upload(path: &Path, remaining: u64) -> Result<(File, std::fs::Metadata)> {
    let source = source::open(path).map_err(input_error)?;
    let metadata = source.metadata().map_err(input_error)?;
    if !metadata.is_file() {
        return Err(invalid("upload input must be a regular file"));
    }
    if metadata.len() > remaining.min(MAX_UPLOAD) {
        return Err(invalid("file exceeds the remaining upload byte limit"));
    }
    Ok((source, metadata))
}

pub(crate) struct UploadSource {
    file: tokio::fs::File,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    _staging: StagedFile,
    _budget: TransferBudget,
}

impl UploadSource {
    pub(crate) async fn sample(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; self.size.min(limit as u64) as usize];
        self.file
            .read_exact(&mut bytes)
            .await
            .map_err(input_error)?;
        self.file.rewind().await.map_err(input_error)?;
        Ok(bytes)
    }

    pub(crate) fn body(self) -> reqwest::Body {
        let size = self.size;
        reqwest::Body::wrap_stream(futures_util::stream::try_unfold(
            (self, size),
            |(mut source, remaining)| async move {
                if remaining == 0 {
                    return Ok::<_, io::Error>(None);
                }
                let mut chunk = vec![0; remaining.min(CHUNK as u64) as usize];
                source.file.read_exact(&mut chunk).await?;
                let left = remaining - chunk.len() as u64;
                Ok(Some((chunk, (source, left))))
            },
        ))
    }

    pub(crate) fn part(self, filename: String, mime: &str) -> Result<reqwest::multipart::Part> {
        let size = self.size;
        reqwest::multipart::Part::stream_with_length(self.body(), size)
            .file_name(filename)
            .mime_str(mime)
            .map_err(|error| PluginError::invalid_params_error(&error))
    }
}

fn input_error(error: io::Error) -> PluginError {
    if error.kind() == io::ErrorKind::Interrupted {
        return PluginError::from_kind(PluginErrorKind::Cancelled, error);
    }
    invalid(format!("input file read failed: {error}"))
}

pub(super) struct StagedFile(PathBuf);

impl StagedFile {
    pub(super) fn create(parent: &Path, managed: bool) -> io::Result<(Self, File)> {
        if managed {
            agena_storage_layout::secure_directory(parent)?;
        } else {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = parent.join(format!(
            ".agena-provider-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let file = create_private_file(&temporary)?;
        let stage = Self(temporary);
        if managed {
            agena_storage_layout::secure_file(&stage.0)?;
        }
        Ok((stage, file))
    }

    /// The stage and destination share a directory. A hard link publishes the
    /// complete file atomically and fails if the target already exists.
    pub(super) fn publish(self, path: &Path) -> io::Result<()> {
        if path.parent() != self.0.parent() {
            return Err(io::Error::other(
                "provider artifact destination changed after staging",
            ));
        }
        std::fs::hard_link(&self.0, path)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_authorizes_the_canonical_path_and_refuses_replacement_links() {
        use std::os::unix::fs::symlink;

        let directory = crate::TestDirectory::new();
        let root = directory.0.canonicalize().unwrap();
        let approved = root.join("approved");
        let alternate = root.join("alternate");
        std::fs::create_dir(&approved).unwrap();
        std::fs::create_dir(&alternate).unwrap();
        let target = approved.join("input");
        let other = alternate.join("input");
        std::fs::write(&target, b"approved").unwrap();
        std::fs::write(&other, b"alternate").unwrap();
        let alias = root.join("alias");
        symlink(&target, &alias).unwrap();
        let denied = authorize_source(alias.clone(), async |path| {
            assert_eq!(Path::new(&path), target);
            Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "fixture denial",
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(denied.kind, PluginErrorKind::PolicyDenied);

        let authorized = authorize_source(alias, async |path| {
            assert_eq!(Path::new(&path), target);
            std::fs::rename(&approved, root.join("previous")).unwrap();
            symlink(&alternate, &approved).unwrap();
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(authorized, target);
        assert_eq!(
            open_upload(&authorized, MAX_UPLOAD).unwrap_err().kind,
            PluginErrorKind::InvalidParams
        );
        assert_eq!(std::fs::read(other).unwrap(), b"alternate");
    }

    #[tokio::test]
    async fn upload_copies_the_measured_handle_after_the_path_is_replaced() {
        let directory = crate::TestDirectory::new();
        let path = directory.0.canonicalize().unwrap().join("input");
        std::fs::write(&path, b"original").unwrap();
        let (source, metadata) = open_upload(&path, MAX_UPLOAD).unwrap();
        let upload = UploadInput {
            source,
            metadata,
            expected: None,
            staging_directory: directory.0.join("stage"),
        };
        std::fs::rename(&path, path.with_extension("old")).unwrap();
        std::fs::write(path, b"replaced").unwrap();
        let budget = reserve(upload.size()).await.unwrap();
        let mut snapshot = upload.snapshot(budget).await.unwrap();
        assert_eq!(snapshot.sample(64).await.unwrap(), b"original");
        assert_eq!(snapshot.sha256, hex::encode(Sha256::digest(b"original")));
    }

    #[tokio::test]
    async fn multipart_parts_obey_remaining_budget_and_stream_the_verified_snapshot() {
        let directory = crate::TestDirectory::new();
        let input = directory.0.join("input");
        let bytes = vec![0xa5; CHUNK * 3 + 7];
        std::fs::write(&input, &bytes).unwrap();
        let remaining = bytes.len() as u64 * 2 - 1;
        let input = input.canonicalize().unwrap();
        let (source, metadata) = open_upload(&input, remaining).unwrap();
        let length = metadata.len();
        let error = open_upload(&input, remaining - length).unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::InvalidParams);
        assert!(error.to_string().contains("remaining upload byte limit"));

        let budget = reserve(length).await.unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        let plan = UploadInput {
            source,
            metadata,
            expected: Some(digest.clone()),
            staging_directory: directory.0.join("staging"),
        };
        let source = plan.snapshot(budget).await.unwrap();
        assert_eq!(source.sha256, digest);
        std::fs::write(&input, b"new revision").unwrap();
        let part = source
            .part("upload.bin".into(), "application/octet-stream")
            .unwrap();
        let streamed = reqwest::multipart::Form::new()
            .part("file", part)
            .into_stream();
        let body = streamed
            .try_fold(Vec::new(), |mut body, chunk| async move {
                assert!(chunk.len() <= CHUNK);
                body.extend_from_slice(&chunk);
                Ok(body)
            })
            .await
            .unwrap();
        assert!(body.windows(bytes.len()).any(|window| window == bytes));
        assert_eq!(
            std::fs::read_dir(directory.0.join("staging"))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn in_flight_budget_retains_permits_until_the_last_transfer_owner_drops() {
        let full = reserve(MIB * IN_FLIGHT_MIB as u64).await.unwrap();
        let upload_body = full.clone();
        let waiting = reserve(1);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(full);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(upload_body);
        assert!(waiting.await.is_ok());
    }
}
