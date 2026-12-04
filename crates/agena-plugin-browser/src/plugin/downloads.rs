//! Chrome confirms download completion by GUID. One worker owns the context's
//! exclusive admission, deny-mode reset, and staging directory across cancellation.
use super::*;
use agena_plugin_host::sdk::{PluginErrorKind, permission_wait::Deadline};
use serde_json::{Value, json};
use sessions::{BrowserAccess, BrowserContext};
use tokio::sync::oneshot;

const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

enum DownloadTrigger {
    Navigate(String),
    Click {
        selector: String,
        frame_id: Option<String>,
    },
}

struct Download {
    path: PathBuf,
    size: u64,
    guid: String,
    filename: Option<String>,
    url: Option<String>,
}

struct Staging {
    dir: Option<PathBuf>,
    destination: PathBuf,
    published: bool,
}

impl Staging {
    async fn create(destination: PathBuf) -> SdkResult<Self> {
        tokio::task::spawn_blocking(move || {
            let parent = destination.parent().ok_or_else(|| {
                PluginError::internal("Download destination has no parent directory")
            })?;
            agena_storage_layout::secure_directory(parent)
                .map_err(|error| PluginError::internal_error(&error))?;
            let dir = tempfile::Builder::new()
                .prefix(".download-")
                .tempdir_in(parent)
                .map_err(|error| PluginError::internal_error(&error))?;
            Ok(Self {
                dir: Some(dir.keep()),
                destination,
                published: false,
            })
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?
    }

    fn path(&self) -> &Path {
        self.dir.as_deref().expect("download staging is owned")
    }

    fn commit(&mut self, guid: &str) -> SdkResult<()> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&self.destination)
            .map_err(|error| PluginError::internal_error(&error))?;
        self.published = true;
        // Only the matched GUID is published. Other staged artifacts are
        // reclaimed even if Chrome finished them before cancellation.
        std::fs::rename(self.path().join(guid), self.destination.join(guid))
            .map_err(|error| PluginError::internal_error(&error))
    }

    fn persist(mut self) -> PathBuf {
        self.published = false;
        std::mem::take(&mut self.destination)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let paths = self.dir.take().into_iter().chain(
            self.published
                .then(|| std::mem::take(&mut self.destination)),
        );
        for dir in paths {
            tokio::spawn(async move {
                for attempt in 0..7 {
                    match tokio::fs::remove_dir_all(&dir).await {
                        Ok(()) => return,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                        Err(error) if attempt == 6 => {
                            tracing::error!(%error, directory = %dir.display(), "could not remove browser download staging");
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(100 << attempt)).await,
                    }
                }
            });
        }
    }
}

struct DownloadMode {
    armed: bool,
    state: Arc<BrowserSessions>,
    context: Arc<BrowserContext>,
    host: Arc<dyn HostClient>,
}

impl Drop for DownloadMode {
    fn drop(&mut self) {
        if self.armed {
            self.state
                .retire_quarantined(self.context.clone(), self.host.clone());
        }
    }
}

#[derive(Default)]
struct Transfer {
    guid: Option<String>,
    filename: Option<String>,
    url: Option<String>,
    started: bool,
    completed: bool,
    warnings: Vec<String>,
}

impl BrowserPlugin {
    pub(super) async fn download_browser_file(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserDownloadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, true, &deadline)
            .await?;
        let trigger = match (&input.url, &input.selector, &input.frame_id) {
            (Some(url), None, None) => {
                let url = prepare_fetch_url(url).map_err(PluginError::invalid_params)?;
                deadline
                    .run(self.validate_browser_destination(access.page.preview.as_ref(), &url))
                    .await
                    .map_err(|_| timed_out())??;
                DownloadTrigger::Navigate(url.to_string())
            }
            (None, Some(selector), frame_id) => {
                if frame_id.is_some() {
                    deadline
                        .run(self.authorized_frame(&access.page, frame_id.as_deref()))
                        .await
                        .map_err(|_| timed_out())??;
                }
                DownloadTrigger::Click {
                    selector: selector.clone(),
                    frame_id: frame_id.clone(),
                }
            }
            _ => {
                return Err(PluginError::invalid_params(
                    "Supply exactly one of url and selector. frame_id requires selector.",
                ));
            }
        };
        let directory = browser_artifacts_root(
            context,
            if context.is_global() {
                Path::new("")
            } else {
                self.workspace_root()?
            },
        )
        .join("browser/downloads")
        .join(uuid::Uuid::new_v4().simple().to_string());
        let mode = DownloadMode {
            armed: false,
            state: self.browser_state.clone(),
            context: access.page.context.clone(),
            host: self.browser_state.activity_host(&self.state()?.host),
        };
        let (cancel, cancelled) = oneshot::channel();
        let callback = host_api::current_host_callback_context().unwrap_or_default();
        let worker = tokio::spawn(host_api::run_in_isolated_host_callback_context(
            callback,
            transfer(access, mode, trigger, directory, deadline, cancelled),
        ));
        let (mut result, staging, warnings) = worker
            .await
            .map_err(|error| PluginError::internal_error(&error))??;
        drop(cancel);
        result.path = staging.persist().join(&result.guid);
        Ok(download_output(&input.session_id, result, warnings))
    }
}

async fn transfer(
    access: BrowserAccess,
    mut mode: DownloadMode,
    trigger: DownloadTrigger,
    destination: PathBuf,
    deadline: Deadline,
    mut cancel: oneshot::Receiver<()>,
) -> SdkResult<(Download, Staging, Vec<String>)> {
    let (root, mut events, mut staging) = tokio::select! {
        biased;
        _ = &mut cancel => return Err(cancelled()),
        setup = deadline.run(async {
            let (tx, rx) = mpsc::channel(512);
            let root = BrowserDriver::connect_root(&mode.context.endpoint, Some(tx)).await?;
            Ok::<_, PluginError>((root, rx, Staging::create(destination).await?))
        }) => setup.map_err(|_| timed_out())??,
    };
    let page = &access.page.driver;
    let mut state = Transfer::default();
    let operation = async {
        let frame = page
            .document(match &trigger {
                DownloadTrigger::Click { frame_id, .. } => frame_id.as_deref(),
                DownloadTrigger::Navigate(_) => None,
            })
            .await?
            .id;
        mode.armed = true;
        let mut download_params = json!({
            "behavior": "allowAndName",
            "downloadPath": staging.path(),
            "eventsEnabled": true,
        });
        if let Some(cdp_context_id) = mode.context.cdp_context_id() {
            download_params["browserContextId"] = json!(cdp_context_id);
        }
        root.command("Browser.setDownloadBehavior", download_params)
            .await?;
        state.started = true;
        let action = trigger_download(page, &trigger, deadline.remaining());
        tokio::pin!(action);
        let mut action_finished = false;
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(event) => state.record(&root, mode.context.cdp_context_id(), &frame, event).await?,
                    None => return Err(PluginError::internal("Download event stream closed before completion")),
                },
                result = &mut action, if !action_finished => {
                    result?;
                    action_finished = true;
                }
                _ = tick.tick() => check_download_bytes(staging.path()).await?,
            }
            if state.completed
                && action_finished
                && let Some(guid) = &state.guid
                && let Some(size) = completed_artifact(staging.path(), guid).await?
            {
                return Ok(size);
            }
        }
    };
    let received = tokio::select! {
        biased;
        _ = &mut cancel => Err(cancelled()),
        result = deadline.run(operation) => result.map_err(|_| timed_out()).and_then(|outcome| outcome),
    };
    if received.is_err() {
        access.cancel_requests();
        if state.started {
            if let Err(error) = page
                .command_with_timeout("Page.stopLoading", json!({}), Duration::from_secs(2))
                .await
            {
                state.warnings.push(format!(
                    "Download navigation stop failed: {}",
                    error.failure.user.fallback
                ));
            }
            if let Some(guid) = &state.guid
                && let Err(error) = cancel_download(&root, mode.context.cdp_context_id(), guid).await
            {
                state.warnings.push(error.failure.user.fallback);
            }
        }
    }
    let reset = if mode.armed {
        let mut reset_params = json!({"behavior": "deny"});
        if let Some(cdp_context_id) = mode.context.cdp_context_id() {
            reset_params["browserContextId"] = json!(cdp_context_id);
        }
        let reset = root
            .command_with_timeout(
                "Browser.setDownloadBehavior",
                reset_params,
                Duration::from_secs(2),
            )
            .await;
        mode.armed = reset.is_err();
        reset.map(|_| ())
    } else {
        Ok(())
    };
    if let Err(error) = &reset {
        state.warnings.push(format!(
            "Download behavior reset failed: {}",
            error.failure.user.fallback
        ));
    }
    drop(mode);
    let size = received.map_err(|mut error| {
        if !state.warnings.is_empty() {
            error.diagnostic.message.push_str(&format!(
                ". Download cleanup: {}",
                state.warnings.join(". ")
            ));
        }
        if state.started
            && state.guid.is_none()
            && matches!(
                error.kind,
                PluginErrorKind::Timeout
                    | PluginErrorKind::Disconnected
                    | PluginErrorKind::Cancelled
            )
        {
            error = error.with_remote_effect_unknown();
        }
        error
    })?;
    reset?;
    let guid = state.guid.expect("completed download GUID");
    let confirmed = async {
        // Cancel late downloads queued while Chrome switched back to deny.
        for _ in 0..512 {
            let Ok(event) = events.try_recv() else { break };
            if event.method == "Browser.downloadWillBegin"
                && let Some(unmatched) = download_guid(&event.params)
                && unmatched != guid
            {
                cancel_download(&root, access.page.context.cdp_context_id(), unmatched).await?;
            }
        }
        if completed_artifact(staging.path(), &guid).await? != Some(size) {
            return Err(PluginError::internal(
                "Completed browser download changed before publication",
            ));
        }
        access.page.verify_preview_lease().await
    };
    tokio::select! {
        biased;
        _ = &mut cancel => return Err(cancelled()),
        lease = deadline.run(confirmed) => lease.map_err(|_| timed_out())??,
    }
    staging.commit(&guid)?;
    let result = Download {
        path: PathBuf::new(),
        size,
        guid,
        filename: state.filename,
        url: state.url,
    };
    Ok((result, staging, state.warnings))
}

impl Transfer {
    async fn record(
        &mut self,
        root: &BrowserDriver,
        context: Option<&str>,
        frame: &str,
        event: crate::driver::CdpEvent,
    ) -> SdkResult<()> {
        let p = &event.params;
        if event.method == "Browser.downloadWillBegin" {
            let guid = download_guid(p)
                .ok_or_else(|| PluginError::internal("Chrome returned an invalid download GUID"))?;
            if p["frameId"] != frame || self.guid.is_some() {
                cancel_download(root, context, guid).await?;
                if p["frameId"] == frame {
                    return Err(PluginError::invalid_params(
                        "The trigger produced multiple downloads",
                    ));
                }
                return Ok(());
            }
            self.guid = Some(guid.to_owned());
            self.filename = suggested_filename(p);
            self.url = p["url"].as_str().map(|url| {
                agena_domain::text::truncate_utf8_prefix(url, 2048)
                    .text
                    .to_owned()
            });
        } else if self.guid.as_deref().is_some_and(|guid| p["guid"] == guid) {
            if ["totalBytes", "receivedBytes"].into_iter().any(|field| {
                p[field]
                    .as_f64()
                    .is_some_and(|bytes| bytes > MAX_DOWNLOAD_BYTES as f64)
            }) {
                return Err(PluginError::invalid_params(
                    "In-flight browser download exceeds its byte limit",
                ));
            }
            match p["state"].as_str() {
                Some("canceled") => {
                    return Err(PluginError::internal("Chrome cancelled the download"));
                }
                Some("completed") => self.completed = true,
                _ => {}
            }
        }
        Ok(())
    }
}

async fn trigger_download(
    page: &BrowserDriver,
    trigger: &DownloadTrigger,
    remaining: Duration,
) -> SdkResult<()> {
    match trigger {
        DownloadTrigger::Navigate(url) => {
            let navigation = page
                .command_with_timeout("Page.navigate", json!({"url":url}), remaining)
                .await?;
            // An attachment aborts HTML navigation.
            if let Some(error) = navigation["errorText"].as_str()
                && !error.contains("ERR_ABORTED")
            {
                return Err(PluginError::internal(format!(
                    "Download navigation failed: {error}"
                )));
            }
        }
        DownloadTrigger::Click { selector, frame_id } => {
            let result = page
                .action(
                    json!({"action":"click","selector":selector,"frameId":frame_id}),
                    remaining,
                )
                .await?;
            if result["dialogOpened"] == true {
                return Err(PluginError::invalid_params(
                    "The click opened a dialog. Resolve it with browser.action.",
                ));
            }
        }
    }
    Ok(())
}

async fn cancel_download(root: &BrowserDriver, context: Option<&str>, guid: &str) -> SdkResult<()> {
    let mut params = json!({"guid": guid});
    if let Some(context) = context {
        params["browserContextId"] = json!(context);
    }
    match root
        .command_with_timeout(
            "Browser.cancelDownload",
            params,
            Duration::from_secs(2),
        )
        .await
    {
        Ok(_) => Ok(()),
        // Browser-wide events can describe an item in a different context.
        Err(error)
            if error
                .diagnostic_message()
                .contains("No download item found") =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn download_guid(params: &Value) -> Option<&str> {
    params["guid"].as_str().filter(|guid| {
        !guid.is_empty()
            && guid.len() <= 64
            && guid
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn cancelled() -> PluginError {
    PluginError::from_kind(PluginErrorKind::Cancelled, "Browser download cancelled")
}

fn timed_out() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::Timeout,
        "Browser download deadline exceeded",
    )
}

async fn artifact_metadata(path: &Path) -> SdkResult<Option<std::fs::Metadata>> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(PluginError::internal_error(&error)),
    }
}

async fn completed_artifact(dir: &Path, guid: &str) -> SdkResult<Option<u64>> {
    let path = dir.join(guid);
    let Some(metadata) = artifact_metadata(&path).await? else {
        return Ok(None);
    };
    if !metadata.is_file() || metadata.len() > MAX_DOWNLOAD_BYTES {
        return Err(PluginError::invalid_params(
            "Completed download is not a bounded regular file",
        ));
    }
    agena_storage_layout::secure_file(&path)
        .map_err(|error| PluginError::internal_error(&error))?;
    Ok(Some(metadata.len()))
}

async fn check_download_bytes(dir: &Path) -> SdkResult<()> {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    let mut bytes = 0u64;
    let mut count = 0;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| PluginError::internal_error(&error))?
    {
        if let Some(metadata) = artifact_metadata(&entry.path()).await? {
            if !metadata.is_file() {
                return Err(PluginError::invalid_params(
                    "Download staging must contain regular files",
                ));
            }
            bytes = bytes.saturating_add(metadata.len());
            count += 1;
        }
        if bytes > MAX_DOWNLOAD_BYTES || count > 8 {
            return Err(PluginError::invalid_params(
                "Partial downloads exceed the artifact budget",
            ));
        }
    }
    Ok(())
}

fn suggested_filename(params: &Value) -> Option<String> {
    let name = params["suggestedFilename"]
        .as_str()?
        .rsplit(['/', '\\'])
        .next()?;
    let name: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(200)
        .collect();
    (!matches!(name.trim(), "" | "." | "..")).then_some(name)
}

fn download_output(session: &str, result: Download, warnings: Vec<String>) -> ToolInvokeOutput {
    let filename = result.filename.as_deref().unwrap_or("Browser download");
    let attachment = AttachmentItem {
        kind: AttachmentKind::detect("", result.filename.as_deref()),
        mime: "application/octet-stream".into(),
        source: AttachmentSource::LocalPath {
            path: result.path.display().to_string(),
        },
        filename: result.filename.clone(),
        title: Some("Browser download".into()),
        size_bytes: Some(result.size),
        sha256: None,
        width: None,
        height: None,
        duration_ms: None,
        page_count: None,
    };
    let summary = format!("{filename} · {} bytes", result.size);
    let text = if warnings.is_empty() {
        summary.clone()
    } else {
        format!("{summary}\n{}", warnings.join("\n"))
    };
    ToolInvokeOutput::from_parts(
        "Browser download",
        summary,
        text,
        Some(
            json!({"session_id":session,"url":result.url,"filename":result.filename,"path":result.path,
            "size_bytes":result.size,"download_guid":result.guid,"state":"completed","cleanup_warnings":warnings}),
        ),
        Default::default(),
        vec![attachment],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn staged_files_publish_only_on_commit_and_cancelled_commit_is_reclaimed() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("download");
        let mut staging = Staging::create(destination.clone()).await.unwrap();
        tokio::fs::write(staging.path().join("guid"), b"fixture")
            .await
            .unwrap();
        assert!(!destination.exists());
        tokio::fs::write(staging.path().join("unmatched"), b"unmatched")
            .await
            .unwrap();
        staging.commit("guid").unwrap();
        assert!(!destination.join("unmatched").exists());
        assert_eq!(
            tokio::fs::read(destination.join("guid")).await.unwrap(),
            b"fixture"
        );
        drop(staging);
        tokio::time::timeout(Duration::from_secs(2), async {
            while destination.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
}
