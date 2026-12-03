use super::*;
use agena_plugin_host::sdk::host_api::PathPermissionQuery;
use serde_json::json;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use tokio::sync::{Semaphore, SemaphorePermit};

const UPLOAD_UNIT: u64 = 64 * 1024;
static UPLOAD_BUDGET: Semaphore = Semaphore::const_new((512 * 1024 * 1024 / UPLOAD_UNIT) as usize);

const MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
const MAX_PAGE_UPLOAD_BYTES: u64 = 2 * MAX_UPLOAD_BYTES;
const MAX_PAGE_UPLOAD_FILES: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id"),
    non_empty("session_id", "selector"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserUploadInput {
    session_id: String,
    /// CSS or @eN selector for an input of type file.
    #[arg(max_chars = 4096)]
    selector: String,
    /// Workspace-relative or absolute paths, including local attachment paths.
    #[schemars(length(min = 1, max = 16))]
    files: Vec<String>,
    /// Discover frame_id with browser.frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[serde(default = "default_return_snapshot")]
    return_snapshot: bool,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
}

#[derive(Default)]
pub(super) struct UploadStore {
    dirs: Vec<StagedUpload>,
    bytes: u64,
    files: usize,
}

impl BrowserPlugin {
    pub(super) async fn upload_browser_files(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserUploadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        let page = &access.page;
        let (staged, files) = deadline.run(async {
            if input.frame_id.is_some() {
                self.authorized_frame(page, input.frame_id.as_deref()).await?;
            }
            let mut sources = Vec::with_capacity(input.files.len());
            let host = self.state()?.host.as_ref();
            for requested in &input.files {
                let path = requested.trim();
                if path.is_empty() || path.len() > 4096 {
                    return Err(PluginError::invalid_params("Each file requires a nonempty path"));
                }
                let path = Path::new(path);
                let absolute = if path.is_absolute() {
                    path.to_owned()
                } else if context.is_global() {
                    return Err(PluginError::invalid_params("Global sessions require absolute upload paths"));
                } else {
                    self.workspace_root()?.join(path)
                };
                let name = absolute.file_name().filter(|name| name.to_str().is_some())
                    .ok_or_else(|| PluginError::invalid_params("Each upload requires a UTF-8 filename"))?
                    .to_owned();
                let authorize = |path: &Path| {
                    let authorized = path.to_str().map(str::to_owned);
                    async move {
                        let authorized = authorized.ok_or_else(|| PluginError::invalid_params("Upload paths must be UTF-8"))?;
                        host.require_path_permission(PathPermissionQuery::read(authorized)).await
                    }
                };
                authorize(&absolute).await?;
                let canonical = tokio::fs::canonicalize(&absolute).await
                    .map_err(|error| PluginError::internal_error(&error))?;
                if canonical != absolute {
                    authorize(&canonical).await?;
                }
                sources.push((canonical, name));
            }
            let maximum = {
                let store = page.uploads.lock().await;
                if store.files + sources.len() > MAX_PAGE_UPLOAD_FILES {
                    return Err(PluginError::invalid_params("This page's staged file limit was reached. Open another page to continue."));
                }
                MAX_UPLOAD_BYTES.min(MAX_PAGE_UPLOAD_BYTES.saturating_sub(store.bytes))
            };
            let worker = agena_plugin_support::BLOCKING_PLUGIN_WORKERS.acquire()
                .await.map_err(|error| PluginError::internal_error(&error))?;
            tokio::task::spawn_blocking(move || {
                let _worker = worker;
                stage_files(sources, maximum)
            }).await.map_err(|error| PluginError::internal_error(&error))?
        }).await.map_err(|_| sessions::action_timeout())??;
        {
            // Chrome can access these files after the tool returns. The tab
            // owns the staging and its disk admission until it closes.
            let mut store = page.uploads.lock().await;
            store.bytes += staged.bytes;
            store.files += files.len();
            store.dirs.push(staged);
        }
        let output = self.run_browser_command(
            &access, "upload",
            json!({"action":"upload", "selector":input.selector, "files":files, "frameId":input.frame_id}),
            &deadline, input.return_snapshot,
        ).await;
        if output.as_ref().is_err_and(definite_failure) {
            let mut store = page.uploads.lock().await;
            let staged = store
                .dirs
                .pop()
                .expect("the action holds exclusive access to its tab");
            store.bytes -= staged.bytes;
            store.files -= files.len();
        }
        output
    }
}

fn definite_failure(error: &PluginError) -> bool {
    let message = error.diagnostic_message();
    error.kind == agena_plugin_host::sdk::PluginErrorKind::InvalidParams
        || [
            "Element not found:",
            "Element not found in the selected frame:",
            "Unknown ref:",
            "Could not get backendNodeId for file input",
            "CDP error (DOM.describeNode):",
            "CDP error (DOM.setFileInputFiles):",
        ]
        .iter()
        .any(|prefix| message.starts_with(prefix))
        || (message.starts_with("Element ref ") && message.ends_with(" is stale"))
}

struct StagedUpload {
    _directory: tempfile::TempDir,
    _budget: SemaphorePermit<'static>,
    bytes: u64,
}

fn stage_files(
    paths: Vec<(PathBuf, std::ffi::OsString)>,
    byte_limit: u64,
) -> SdkResult<(StagedUpload, Vec<PathBuf>)> {
    let mut size = 0_u64;
    let mut sources = Vec::with_capacity(paths.len());
    for (path, name) in paths {
        let file = open_regular_file(&path).map_err(|error| PluginError::internal_error(&error))?;
        let metadata = file
            .metadata()
            .map_err(|error| PluginError::internal_error(&error))?;
        size = size.saturating_add(metadata.len());
        if size > byte_limit {
            return Err(PluginError::invalid_params(
                "Upload exceeds the allowed staging size",
            ));
        }
        sources.push((file, metadata, name));
    }
    let permit = UPLOAD_BUDGET.try_acquire_many(size.div_ceil(UPLOAD_UNIT) as u32)
        .map_err(|_| PluginError::from_kind(
            agena_plugin_host::sdk::PluginErrorKind::HostUnavailable,
            "Browser upload staging is full. Close tabs with staged files or try a smaller upload.",
        ))?;
    let dir = tempfile::Builder::new()
        .prefix("agena-browser-upload-")
        .tempdir()
        .map_err(|error| PluginError::internal_error(&error))?;
    let mut staged = Vec::with_capacity(sources.len());
    for (index, (file, before, name)) in sources.into_iter().enumerate() {
        let path = dir.path().join(index.to_string()).join(name);
        copy_file(file, &before, &path).map_err(|error| PluginError::internal_error(&error))?;
        staged.push(path);
    }
    Ok((
        StagedUpload {
            _directory: dir,
            _budget: permit,
            bytes: size,
        },
        staged,
    ))
}

fn open_regular_file(path: &Path) -> io::Result<File> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Upload must be the authorized regular file",
        )
    };
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || fs::canonicalize(path)? != path {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // Refuse a last-component link and avoid waiting on a substituted FIFO.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const NONBLOCK: i32 = 0o4000;
        const NOFOLLOW: i32 = if cfg!(target_arch = "arm") {
            0o100000
        } else {
            0o400000
        };
        options.custom_flags(NONBLOCK | NOFOLLOW);
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x4 | 0x100); // O_NONBLOCK | O_NOFOLLOW
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || fs::canonicalize(path)? != path {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = fs::symlink_metadata(path)?;
        let file_id = |metadata: &fs::Metadata| (metadata.dev(), metadata.ino());
        if file_id(&before) != file_id(&opened) || file_id(&after) != file_id(&opened) {
            return Err(invalid());
        }
    }
    Ok(file)
}

fn copy_file(mut file: File, before: &fs::Metadata, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination.parent().expect("staging folder"))?;
    let mut output = File::create_new(destination)?;
    let size = io::copy(
        &mut (&mut file).take(before.len().saturating_add(1)),
        &mut output,
    )?;
    let after = file.metadata()?;
    if size != before.len()
        || size != after.len()
        || before.modified().ok() != after.modified().ok()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Upload file changed while it was copied",
        ));
    }
    Ok(())
}
