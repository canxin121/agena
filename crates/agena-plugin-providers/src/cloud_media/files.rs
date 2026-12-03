//! Signed, session/workspace/credential-scoped remote handles. Metadata is
//! durable but raw local bytes and API keys are never written to these records.
use super::*;
use crate::provider_api::{
    transfer::{self, MAX_UPLOAD, UploadSource},
    uploads::{PreparedUploadRequest, prepare_resumable},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    sync::{LazyLock, Mutex, Weak},
};
static GATES: LazyLock<Mutex<BTreeMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub handle: String,
    pub provider: String,
    pub owner_session: i64,
    pub owner_workspace: String,
    pub connection: String,
    pub reference: String,
    pub remote_id: String,
    pub filename: String,
    pub mime: String,
    pub kind: agena_domain::AttachmentKind,
    pub sha256: String,
    pub size_bytes: u64,
    pub state: String,
    pub expires_at: Option<String>,
    pub request_id: Option<String>,
    pub signature: String,
}
fn hmac(key: &[u8], message: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner = block.map(|b| b ^ 0x36);
    let outer = block.map(|b| b ^ 0x5c);
    let mut digest = Sha256::new();
    digest.update(inner);
    digest.update(message);
    let result = digest.finalize();
    let mut digest = Sha256::new();
    digest.update(outer);
    digest.update(result);
    hex::encode(digest.finalize())
}
impl Record {
    pub(super) fn is_expired(&self) -> bool {
        self.expires_at.as_deref().is_some_and(|value| {
            value
                .parse::<i64>()
                .map(|seconds| seconds <= chrono::Utc::now().timestamp())
                .unwrap_or_else(|_| {
                    chrono::DateTime::parse_from_rfc3339(value)
                        .is_ok_and(|when| when <= chrono::Utc::now())
                })
        })
    }
    fn sign(&mut self, key: &str) {
        self.signature.clear();
        self.signature = hmac(
            key.as_bytes(),
            &serde_json::to_vec(self).expect("record serialization"),
        );
    }
    fn valid_signature(&self, key: &str) -> bool {
        let mut signed = self.clone();
        signed.sign(key);
        self.signature.len() == signed.signature.len()
            && self
                .signature
                .bytes()
                .zip(signed.signature.bytes())
                .fold(0, |diff, (a, b)| diff | (a ^ b))
                == 0
    }
    fn output(
        &self,
        warning: Option<String>,
        persistence_failed: bool,
    ) -> SdkResult<ToolInvokeOutput> {
        let text = format!(
            "Cloud file {} · {}\nProvider: {}\nFile: {} ({} bytes, {})\nContent SHA-256: {}\nRemote file ID: {}\nExpiry reported by provider: {:?}\nThis handle is bound to this workspace/session/connection. It is not a local file or an analysis result.{}",
            self.handle,
            self.state,
            self.provider,
            self.filename,
            self.size_bytes,
            self.mime,
            self.sha256,
            self.remote_id,
            self.expires_at,
            warning
                .as_ref()
                .map(|w| format!("\nWarning: {w}"))
                .unwrap_or_default()
        );
        Ok(ToolInvokeOutput::from_parts(
            format!("{} cloud file", self.provider),
            if persistence_failed {
                format!("{} · local manifest persistence failed", self.state)
            } else {
                format!("{} · {} bytes", self.state, self.size_bytes)
            },
            text,
            Some(json!({
                "handle":self.handle,"provider":self.provider,"execution_location":"vendor_cloud","state":self.state,"remote_file_id":self.remote_id,"filename":self.filename,"mime":self.mime,"size_bytes":self.size_bytes,"sha256":self.sha256,"expires_at":self.expires_at,"request_id":self.request_id,"storage_warning":warning,"partial_success":persistence_failed,"safe_to_repeat_upload_automatically":false,"deletion_acknowledged":self.state=="deleted","physical_erasure_guaranteed":false,
            })),
            Default::default(),
            Vec::new(),
        ))
    }
}
impl Service<'_> {
    fn connection(&self, key: &str) -> SdkResult<String> {
        Ok(hmac(
            key.as_bytes(),
            format!(
                "agena-cloud-media-connection\0{}\0{}\0{}",
                self.connection.provider_id,
                self.provider,
                self.base()?
            )
            .as_bytes(),
        ))
    }
    fn record_path(&self, handle: &str) -> SdkResult<PathBuf> {
        if !handle.starts_with("media_")
            || handle.len() != 38
            || !handle[6..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(PluginError::invalid_params("invalid cloud media handle"));
        }
        Ok(self.record_root().join(format!("{handle}.json")))
    }
    fn record_root(&self) -> PathBuf {
        self.layout
            .artifacts_dir(self.root)
            .join("provider-tools/media")
    }
    /// Exclusive gate over this provider's record store for the workspace.
    ///
    /// Handles embed the *call id*, so two concurrent `analyze`/`delete` calls
    /// never name the same record; the gate instead makes the store's
    /// read-modify-write of the record directory atomic, and gives a
    /// directory-wide sequential point that [`Service::save`] and
    /// [`Service::send`] both rely on.
    async fn gate(&self) -> SdkResult<tokio::sync::OwnedMutexGuard<()>> {
        let root = self
            .record_root()
            .join(format!("provider-{}", self.provider));
        let gate = {
            let mut gates = GATES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            gates.retain(|_, g| g.strong_count() > 0);
            if let Some(gate) = gates.get(&root).and_then(Weak::upgrade) {
                gate
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                gates.insert(root, Arc::downgrade(&gate));
                gate
            }
        };
        Ok(gate.lock_owned().await)
    }
    async fn save(&self, record: &Record, create: bool) -> SdkResult<()> {
        let path = self.record_path(&record.handle)?;
        let root = self.record_root();
        let bytes = serde_json::to_vec(record).map_err(|e| PluginError::internal_error(&e))?;
        tokio::task::spawn_blocking(move || {
            agena_storage_layout::secure_directory(&root)?;
            if root.canonicalize()? != root || !path.starts_with(&root) {
                return Err(std::io::Error::other(
                    "media record escapes its managed directory",
                ));
            }
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(std::io::Error::other("media record cannot be a symlink"));
            }
            if create {
                #[cfg(unix)]
                let permissions = {
                    use std::os::unix::fs::PermissionsExt;
                    Some(std::fs::Permissions::from_mode(0o600))
                };
                #[cfg(not(unix))]
                let permissions = None;
                agena_runtime_tools::atomic_create_file(&path, &bytes, permissions)?;
            } else {
                agena_runtime_tools::atomic_write_file(&path, &bytes)?;
            }
            agena_storage_layout::secure_file(&path)
        })
        .await
        .map_err(|e| PluginError::internal(format!("media record worker failed: {e}")))?
        .map_err(|e| PluginError::internal_error(&e))
    }
    pub(super) async fn load_record(
        &self,
        context: &ToolInvokeContext<'_>,
        handle: &str,
        key: &str,
    ) -> SdkResult<Record> {
        let path = self.record_path(handle)?;
        let root = self.record_root();
        let data = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            let canonical_root = root.canonicalize()?;
            let target = path.canonicalize()?;
            if canonical_root != root || !target.starts_with(&canonical_root) {
                return Err(std::io::Error::other(
                    "cloud record escapes its managed directory",
                ));
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(path)?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other("invalid cloud record"));
            }
            let mut bytes = Vec::new();
            file.take(32769).read_to_end(&mut bytes)?;
            if bytes.len() > 32768 {
                return Err(std::io::Error::other("cloud record exceeds safety limit"));
            }
            Ok(bytes)
        })
        .await
        .map_err(|e| PluginError::internal(format!("media record read failed: {e}")))?
        .map_err(|_| PluginError::invalid_params("cloud handle was not found in this workspace"))?;
        let record: Record = serde_json::from_slice(&data)
            .map_err(|_| PluginError::invalid_params("invalid cloud media record"))?;
        if !record.valid_signature(key)
            || record.owner_session != context.session_id
            || record.provider != self.provider
            || record.handle != handle
            || record.owner_workspace
                != self
                    .root
                    .canonicalize()
                    .map_err(|e| PluginError::internal_error(&e))?
                    .display()
                    .to_string()
            || record.connection != self.connection(key)?
        {
            return Err(PluginError::invalid_params(
                "cloud handle is not owned by this session/provider/connection or its record was modified; no remote request was sent",
            ));
        }
        Ok(record)
    }
    fn remote_endpoint(&self, id: &str) -> SdkResult<String> {
        let path = if self.provider == "gemini" {
            let token = id.strip_prefix("files/").ok_or_else(|| {
                PluginError::internal("Google file response omitted files/ identity")
            })?;
            if token.is_empty()
                || !token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(PluginError::internal(
                    "unsafe Google remote file identifier",
                ));
            }
            id.to_owned()
        } else {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(PluginError::internal(
                    "unsafe provider remote file identifier",
                ));
            }
            format!("files/{id}")
        };
        self.endpoint(&path)
    }
    fn update_remote(&self, record: &mut Record, value: &Value) -> SdkResult<()> {
        let value = value.get("file").unwrap_or(value);
        let id=value.get(if self.provider=="gemini"{"name"}else{"id"}).and_then(Value::as_str).ok_or_else(||PluginError::internal("cloud upload response omitted a file identity; inspect the request receipt before repeating"))?;
        let endpoint = self.remote_endpoint(id)?;
        if !record.remote_id.is_empty() && record.remote_id != id {
            return Err(PluginError::internal(
                "cloud file response identity changed",
            ));
        }
        record.remote_id = id.into();
        record.reference = if self.provider == "gemini" {
            let uri = value
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or(&endpoint);
            let uri = url::Url::parse(uri).map_err(|e| PluginError::internal_error(&e))?;
            if uri.origin() != self.base()?.origin()
                || uri.query().is_some()
                || uri.fragment().is_some()
            {
                return Err(PluginError::internal(
                    "cloud file URI is outside the approved provider origin",
                ));
            }
            uri.to_string()
        } else {
            id.to_owned()
        };
        record.state = match self.provider {
            "gemini" => match value.get("state").and_then(Value::as_str) {
                Some("ACTIVE") => "ready",
                Some("PROCESSING") => "processing",
                Some("FAILED") => "failed",
                _ => "unknown",
            },
            "chatgpt" => match value.get("status").and_then(Value::as_str) {
                Some("error" | "failed") => "failed",
                Some("uploaded" | "processing") => "processing",
                Some("processed") | None => "ready",
                _ => "unknown",
            },
            _ => "ready",
        }
        .into();
        record.expires_at = value
            .get("expirationTime")
            .or_else(|| value.get("expires_at"))
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            });
        if record.is_expired() {
            record.state = "expired".into();
        }
        Ok(())
    }
    pub async fn upload(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &UploadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.base()?;
        if self.provider == "gemini" && input.expires_in_seconds.is_some() {
            return Err(PluginError::invalid_params(
                "Google Files controls its own expiration; omit expires_in_seconds and inspect the returned expires_at",
            ));
        }
        let expiry = input.expires_in_seconds.unwrap_or(86400);
        if !(3600..=2592000).contains(&expiry) {
            return Err(PluginError::invalid_params(
                "expires_in_seconds must be 3600..2592000",
            ));
        }
        let key = &self.connection.receipt_key;
        let local = transfer::UploadInput::authorize(
            self,
            &input.path,
            input.expected_sha256.as_deref(),
            MAX_UPLOAD,
        )
        .await?;
        let budget = transfer::reserve(local.size()).await?;
        let mut source = local.snapshot(budget).await?;
        let mut filename = std::path::Path::new(&input.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("input")
            .to_owned();
        // Use bounded samples for container signatures. Smaller media retain
        // the original offline validation before being stored in a handle.
        let large = source.size > media_input::MAX_MEDIA_BYTES as u64;
        let sample = source
            .sample(if large {
                4096
            } else {
                media_input::MAX_MEDIA_BYTES
            })
            .await?;
        let media = agena_plugin_support::sandbox_operations::inspect_media(
            self.host.as_ref(),
            &filename,
            sample,
        )
        .await?
        .filter(|m| {
            !large
                || matches!(
                    m.kind,
                    agena_domain::AttachmentKind::Audio | agena_domain::AttachmentKind::Video
                )
        });
        let (mime, kind) = match media {
            Some(media) => {
                filename = media.filename;
                (media.mime, media.kind)
            }
            None => (
                "application/octet-stream".into(),
                agena_domain::AttachmentKind::File,
            ),
        };
        let _gate = self.gate().await?;
        let handle = format!(
            "media_{}",
            &hex::encode(Sha256::digest(format!(
                "{}:{}:{}:{}",
                self.root.display(),
                self.provider,
                context.session_id,
                context.call_id
            )))[..32]
        );
        let mut record = Record {
            handle,
            provider: self.provider.into(),
            owner_session: context.session_id,
            owner_workspace: self
                .root
                .canonicalize()
                .map_err(|e| PluginError::internal_error(&e))?
                .display()
                .to_string(),
            connection: self.connection(key)?,
            reference: String::new(),
            remote_id: String::new(),
            filename,
            mime,
            kind,
            sha256: source.sha256.clone(),
            size_bytes: source.size,
            state: "submission_unknown".into(),
            expires_at: None,
            request_id: None,
            signature: String::new(),
        };
        if self.record_path(&record.handle)?.exists() {
            let prior = self.load_record(context, &record.handle, key).await?;
            if prior.sha256 != record.sha256 {
                return Err(PluginError::invalid_params(
                    "call id already reserved for different media bytes",
                ));
            }
            return prior.output(Some("Existing upload attempt was not repeated. Query status; an unknown submission may require provider-side inspection.".into()), false);
        }
        let prepared = self.prepare_upload(&record, source, expiry).await?;
        record.sign(key);
        self.save(&record, true).await?;
        let attempt = self
            .response(&prepared.client, prepared.request, "file upload")
            .await;
        let response = match attempt {
            Ok(response) => response,
            Err(error) => {
                return record.output(
                    Some(error.with_remote_effect_unknown().failure.user.fallback),
                    false,
                );
            }
        };
        record.request_id = response.request_id;
        if let Err(error) = self.update_remote(&mut record, &response.value) {
            record.state = "response_invalid".into();
            record.sign(key);
            let persistence_failed = self.save(&record, false).await.is_err();
            let persistence = if persistence_failed {
                " Local metadata could not be updated."
            } else {
                ""
            };
            return record.output(Some(format!("Provider response was received but metadata validation failed: {}. Inspect provider records before retrying.{persistence}",error.failure.user.fallback)), persistence_failed);
        }
        record.sign(key);
        let warning=self.save(&record,false).await.err().map(|e|format!("Remote upload succeeded, but its local manifest could not be saved: {}. Retain the remote file ID; do not repeat upload.",e.failure.user.fallback));
        let persistence_failed = warning.is_some();
        record.output(warning, persistence_failed)
    }
    async fn prepare_upload(
        &self,
        record: &Record,
        source: UploadSource,
        expiry: u32,
    ) -> SdkResult<PreparedUploadRequest> {
        if self.provider == "gemini" {
            let mut start = self.base()?;
            let original = start.path().trim_end_matches('/');
            let (prefix, version) = original.rsplit_once('/').unwrap_or(("", "v1beta"));
            start.set_path(&format!("{prefix}/upload/{version}/files"));
            return prepare_resumable(
                self,
                start,
                source,
                &record.mime,
                &json!({"file":{"display_name":record.filename}}),
            )
            .await;
        }
        let url = self.endpoint("files")?;
        let client = self.client(&url).await?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", source.part(record.filename.clone(), &record.mime)?);
        if self.provider == "chatgpt" {
            form = form
                .text("purpose", "user_data")
                .text("expires_after[anchor]", "created_at")
                .text("expires_after[seconds]", expiry.to_string());
        } else {
            form = form.text("expires_in_seconds", expiry.to_string());
        }
        let request = client
            .post(url)
            .headers(self.headers(&[CLAUDE_FILES_BETA])?)
            .multipart(form)
            .build()
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        Ok(PreparedUploadRequest { client, request })
    }
    pub async fn file_control(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &FileInput,
        delete: bool,
    ) -> SdkResult<ToolInvokeOutput> {
        self.base()?;
        let key = &self.connection.receipt_key;
        let _gate = self.gate().await?;
        let mut record = self.load_record(context, &input.handle, key).await?;
        if record.state == "deleted" || record.remote_id.is_empty() {
            return record.output(None, false);
        }
        let url = self.remote_endpoint(&record.remote_id)?;
        let client = self.client(&url).await?;
        let request = if delete {
            client.delete(url)
        } else {
            client.get(url)
        }
        .headers(self.headers(&[CLAUDE_FILES_BETA])?)
        .build()
        .map_err(|error| PluginError::invalid_params_error(&error))?;
        if delete {
            record.state = "deletion_unconfirmed".into();
            record.sign(key);
            self.save(&record, false).await?;
        }
        let response = client.execute(request).await.map_err(|error| {
            let error = official_service::provider_transport_error(
                self.provider,
                if delete {
                    "file deletion"
                } else {
                    "file status"
                },
                &error,
                Some(&self.connection),
            );
            if delete {
                error.with_remote_effect_unknown()
            } else {
                error
            }
        })?;
        let status = response.status();
        if delete && (status.is_success() || status == reqwest::StatusCode::NOT_FOUND) {
            record.request_id =
                official_service::response_request_id(response.headers(), &self.connection.headers);
            if self.provider == "chatgpt"
                && status.is_success()
                && status != reqwest::StatusCode::NO_CONTENT
            {
                let (_, request_id, body) = official_service::read_json_response_bounded(
                    response,
                    self.provider,
                    "file deletion",
                    &self.connection.headers,
                )
                .await
                .map_err(PluginError::with_remote_effect_unknown)?;
                record.request_id = request_id;
                if body.get("deleted").and_then(Value::as_bool) != Some(true)
                    || body.get("id").and_then(Value::as_str) != Some(record.remote_id.as_str())
                {
                    return record.output(Some("Provider did not confirm deletion of the requested file; query status before retrying.".into()), false);
                }
            }
            record.state = "deleted".into();
        } else if status == reqwest::StatusCode::NOT_FOUND {
            record.state = "unavailable".into();
        } else {
            let operation = if delete {
                "file deletion"
            } else {
                "file status"
            };
            let (status, request_id, value) = official_service::read_json_response_bounded(
                response,
                self.provider,
                operation,
                &self.connection.headers,
            )
            .await
            .map_err(|error| {
                if delete {
                    error.with_remote_effect_unknown()
                } else {
                    error
                }
            })?;
            if !status.is_success() {
                let error = official_service::provider_http_error(
                    self.provider,
                    operation,
                    status,
                    request_id.as_deref(),
                    &value,
                    &self.connection.headers,
                );
                return Err(if delete {
                    error.with_remote_effect_unknown()
                } else {
                    error
                });
            }
            self.update_remote(&mut record, &value)?;
            record.request_id = request_id;
        }
        record.sign(key);
        let warning = self.save(&record, false).await.err().map(|e| {
            format!(
                "Remote response received; local status persistence failed: {}",
                e.failure.user.fallback
            )
        });
        let persistence_failed = warning.is_some();
        record.output(warning, persistence_failed)
    }
}
