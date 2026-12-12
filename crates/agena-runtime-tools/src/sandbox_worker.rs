//! Isolated workers for native filesystem tools. Parent-side code
//! owns approval, cross-process mutation locks and exact-path publication.
//! Workers receive only the invocation and its resource snapshot, never the
//! application configuration, model credentials or a live storage handle.
use crate::{
    authorization::{ExecutionPrincipal, SandboxPermissionSnapshot},
    fs_broker::FileCapability,
    permission::{PermissionPolicy, ToolPermissionPolicy},
    tool::{
        ToolError, ToolExecutionView, ToolExecutor, ToolInvocationExecution, ToolRuntimeContext,
    },
};
use agena_domain::{AccessKind, PermissionDecision, ToolInvocation, ToolOutput};
use agena_plugin_host::{PluginHost, registry::RegisteredTool};
use agena_plugin_sdk::ToolInvokeOutput;
use agena_process::sandbox::SandboxPolicy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[path = "sandbox_worker/media.rs"]
mod media;
pub use media::{inspect_media_bytes_with_policy, read_media_with_policy};

const WORKER_ARGUMENT: &str = "--agena-tool-worker";
const MAX_TRANSFER: usize = 96 * 1024 * 1024;
const MAX_FILE: usize = 16 * 1024 * 1024;
const MAX_TRANSACTION: usize = 64 * 1024 * 1024;
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

/// Function pointer signature for a bundled in-process sandboxed tool worker.
pub type BundledWorker = fn(&str, Value, &Path) -> agena_plugin_sdk::Result<ToolInvokeOutput>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    input: Value,
    workspace_root: PathBuf,
    snapshot: SandboxPermissionSnapshot,
    read_paths: Vec<PathBuf>,
    write_paths: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Response {
    Ok {
        result: ToolInvokeOutput,
    },
    PolicyDenied {
        denial: agena_domain::PolicyDeniedResult,
    },
    Error {
        failure: WorkerFailure,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
enum WorkerFailure {
    Cancelled,
    InvalidInput {
        message: String,
        fields: Vec<agena_failure::FieldIssue>,
    },
    InvalidPatch {
        message: String,
    },
    Io {
        kind: WorkerIoKind,
        message: String,
    },
    Tool {
        public: Box<agena_failure::Failure>,
        diagnostic: String,
    },
}

macro_rules! worker_io_kinds {
    ($($kind:ident),+ $(,)?) => {
        #[derive(Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum WorkerIoKind { $($kind,)+ Other }

        impl From<std::io::ErrorKind> for WorkerIoKind {
            fn from(kind: std::io::ErrorKind) -> Self {
                match kind {
                    $(std::io::ErrorKind::$kind => Self::$kind,)+
                    _ => Self::Other,
                }
            }
        }

        impl From<WorkerIoKind> for std::io::ErrorKind {
            fn from(kind: WorkerIoKind) -> Self {
                match kind {
                    $(WorkerIoKind::$kind => Self::$kind,)+
                    WorkerIoKind::Other => Self::Other,
                }
            }
        }
    };
}

worker_io_kinds!(
    NotFound,
    PermissionDenied,
    AlreadyExists,
    InvalidInput,
    InvalidData,
    TimedOut,
    WouldBlock,
    Interrupted,
    UnexpectedEof,
    NotADirectory,
    IsADirectory,
    DirectoryNotEmpty,
    ReadOnlyFilesystem,
    StorageFull,
    WriteZero,
    BrokenPipe,
    Unsupported,
);

impl WorkerFailure {
    fn into_tool_error(self) -> ToolError {
        match self {
            Self::Cancelled => ToolError::Cancelled,
            Self::InvalidInput { message, fields } => {
                ToolError::invalid_input_with_fields(message, fields)
            }
            Self::InvalidPatch { message } => ToolError::invalid_patch(message),
            Self::Io { kind, message } => ToolError::Io(std::io::Error::new(kind.into(), message)),
            Self::Tool { public, diagnostic } => {
                ToolError::trusted_worker_failure(*public, diagnostic)
            }
        }
    }
}

pub(crate) struct Plan {
    pub(crate) operation: String,
    input: Value,
    workspace_root: PathBuf,
    pub(crate) reads: Vec<PathBuf>,
    pub(crate) writes: Vec<PathBuf>,
    pub(crate) labels: BTreeMap<String, PathBuf>,
    pub(crate) capabilities: BTreeMap<PathBuf, FileCapability>,
    capability_error: Option<std::io::Error>,
    pub(crate) patch: Option<Vec<crate::tool::apply_patch::PatchOp>>,
    moves: Vec<(PathBuf, PathBuf)>,
}

impl Plan {
    pub(crate) fn authorize(&mut self, executor: &ToolExecutor) -> Result<(), ToolError> {
        executor.authorize_sandbox_paths(&self.reads, &self.writes)?;
        if let Some(error) = self.capability_error.take() {
            return Err(error.into());
        }
        Ok(())
    }
}

fn required_string<'a>(input: &'a Value, name: &str) -> Result<&'a str, ToolError> {
    input
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError::invalid_input(format!("sandbox tool requires {name}")))
}

pub(crate) fn file_operation(resolution: &RegisteredTool) -> Option<&'static str> {
    if resolution.namespace() != "agena" {
        return None;
    }
    Some(match (resolution.plugin_name(), resolution.tool_name()) {
        ("fs", "read") => "read",
        ("fs", "read_media") => "read_media",
        ("fs", "glob") => "glob",
        ("fs", "grep") => "grep",
        ("fs", "apply_patch") => "apply_patch",
        ("fs", "write") => "fs.write",
        ("fs", "replace") => "fs.replace",
        ("fs", "read_many") => "fs.read_many",
        ("fs", "stat") => "fs.stat",
        _ => return None,
    })
}

pub(crate) fn plan(
    executor: &ToolExecutor,
    resolution: &RegisteredTool,
    invocation: &ToolInvocation,
) -> Result<Option<Plan>, ToolError> {
    let Some(operation) = file_operation(resolution) else {
        return Ok(None);
    };
    let mut input = Value::from(invocation.input.clone());
    let folder = input
        .get("folder")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let workspace_root = executor.resolve_folder_base(folder.as_deref());
    let resolve = |path: &str| -> Result<PathBuf, ToolError> {
        if executor.is_global()
            && !Path::new(path).is_absolute()
            && folder
                .as_deref()
                .is_none_or(|base| !Path::new(base).is_absolute())
        {
            return Err(ToolError::invalid_input(
                "global filesystem tools require an absolute path or folder",
            ));
        }
        let path = executor.resolve_target_path_in_folder(path, folder.as_deref());
        if !path.is_absolute() {
            return Err(ToolError::invalid_input(
                "sandbox tool path must be absolute",
            ));
        }
        Ok(path)
    };
    let mut labels = BTreeMap::new();
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut moves = Vec::new();
    let mut patch = None;
    match operation {
        "apply_patch" => {
            let operations =
                crate::tool::apply_patch::parse_patch(required_string(&input, "patch")?)?;
            if operations.is_empty() {
                return Err(ToolError::invalid_patch("no operations in patch"));
            }
            for op in &operations {
                executor.ensure_not_cancelled()?;
                let (source, target) = op.paths();
                let mut bind = |label: &str| -> Result<PathBuf, ToolError> {
                    if let Some(path) = labels.get(label) {
                        return Ok(PathBuf::clone(path));
                    }
                    let path = resolve(label)?;
                    reads.push(path.clone());
                    writes.push(path.clone());
                    labels.insert(label.to_owned(), path.clone());
                    Ok(path)
                };
                let source = bind(source)?;
                if let Some(target) = target {
                    moves.push((source, bind(target)?));
                }
            }
            patch = Some(operations);
        }
        "fs.read_many" => {
            let paths = input
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| ToolError::invalid_input("fs.read_many requires paths"))?;
            let mut absolute = Vec::new();
            for path in paths {
                let label = path
                    .as_str()
                    .ok_or_else(|| ToolError::invalid_input("paths must contain strings"))?;
                let path = resolve(label)?;
                reads.push(path.clone());
                labels.insert(label.to_owned(), path.clone());
                absolute.push(Value::String(path.to_string_lossy().into_owned()));
            }
            input["paths"] = Value::Array(absolute);
        }
        _ => {
            let field = if operation == "read" {
                "file_path"
            } else {
                "path"
            };
            let label = match input.get(field).and_then(Value::as_str) {
                Some(value) if !value.trim().is_empty() => value.to_owned(),
                _ if matches!(operation, "glob" | "grep") => {
                    if workspace_root.as_os_str().is_empty() {
                        return Err(ToolError::invalid_input(
                            "global search requires a path or folder",
                        ));
                    }
                    workspace_root.to_string_lossy().into_owned()
                }
                _ => {
                    return Err(ToolError::invalid_input(format!(
                        "{operation} requires {field}"
                    )));
                }
            };
            let path = resolve(&label)?;
            input[field] = Value::String(path.to_string_lossy().into_owned());
            reads.push(path.clone());
            if matches!(operation, "fs.write" | "fs.replace") {
                writes.push(path.clone());
            }
            labels.insert(label, path);
        }
    }
    reads.sort();
    reads.dedup();
    writes.sort();
    writes.dedup();
    if writes.iter().any(|path| path.file_name().is_none()) {
        let reason = "mutation target must have a file name";
        return Err(if operation == "apply_patch" {
            ToolError::invalid_patch(reason)
        } else {
            ToolError::invalid_input(reason)
        });
    }
    // Bind existing ancestors before approval so renaming a workspace or
    // replacing a parent with a symlink cannot retarget the approved effect.
    let create_parents = operation == "apply_patch"
        || (operation == "fs.write"
            && input
                .get("create_parents")
                .and_then(Value::as_bool)
                .unwrap_or(false));
    let pinned = if matches!(operation, "read" | "read_media") {
        &reads
    } else {
        &writes
    };
    let mut capabilities = BTreeMap::new();
    let mut capability_error = None;
    for path in pinned.iter().filter(|path| path.file_name().is_some()) {
        match FileCapability::open(path, create_parents) {
            Ok(capability) => {
                capabilities.insert(path.clone(), capability);
            }
            Err(error) => {
                // The open still pins existing ancestors before approval,
                // but its error may reveal the denied path's structure.
                capability_error = Some(error);
                break;
            }
        }
    }
    Ok(Some(Plan {
        operation: operation.into(),
        input,
        workspace_root,
        reads,
        writes,
        labels,
        capabilities,
        capability_error,
        patch,
        moves,
    }))
}

pub(crate) async fn execute(
    executor: &ToolExecutor,
    plan: Plan,
) -> Result<ToolInvocationExecution, ToolError> {
    let cancel = executor.cancellation_token().map_or_else(
        tokio_util::sync::CancellationToken::new,
        tokio_util::sync::CancellationToken::child_token,
    );
    let _cancel_on_drop = cancel.clone().drop_guard();
    let worker_executor = executor.clone().with_cancellation_token(Some(cancel));
    let runtime = tokio::runtime::Handle::current();
    run_blocking(executor, move || {
        execute_staged(&worker_executor, plan, &runtime)
    })
    .await
}

async fn run_blocking<T: Send + 'static>(
    executor: &ToolExecutor,
    operation: impl FnOnce() -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    executor.ensure_not_cancelled()?;
    let admission = WORKERS.acquire();
    let permit = match executor.cancellation_token() {
        Some(cancel) => tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled),
            permit = admission => permit,
        },
        None => admission.await,
    }
    .map_err(|error| ToolError::plugin(format!("sandbox tool worker admission failed: {error}")))?;
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    });
    let _abort = agena_async::AbortOnDrop::new(&worker);
    worker
        .await
        .map_err(|error| ToolError::plugin(format!("sandbox tool worker failed: {error}")))?
}

pub(crate) async fn read_media(
    executor: &ToolExecutor,
    mut plan: Plan,
    expected_sha256: Option<&str>,
) -> Result<crate::media_input::PreparedMedia, ToolError> {
    executor.ensure_not_cancelled()?;
    let worker = executor.clone();
    let expected_sha256 = expected_sha256.map(str::to_owned);
    let runtime = tokio::runtime::Handle::current();
    run_blocking(executor, move || {
        let executor = worker;
        plan.authorize(&executor)?;
        let target = plan.reads.pop().expect("read_media has one bound source");
        if !executor.sandbox_enabled() {
            let file = match plan.capabilities.remove(&target) {
                Some(capability) => capability.open_regular()?.ok_or_else(|| {
                    ToolError::invalid_field(
                        "path",
                        agena_failure::FieldIssueKind::NotFound,
                        "media input no longer exists",
                    )
                })?,
                None => crate::fs_broker::open_regular_file(&target)?,
            };
            return crate::media_input::read_open_media(file, &target, expected_sha256.as_deref())
                .map_err(ToolError::invalid_input);
        }
        let mut policy = crate::shell_sandbox::policy_for_paths(
            &executor,
            std::slice::from_ref(&target),
            &[],
            &[],
        )?;
        let authorized_reads = policy.readonly_paths.clone();
        let authorized_writes = policy.readwrite_paths.clone();
        let scratch = tempfile::Builder::new()
            .prefix("agena-media-worker-")
            .tempdir()?;
        let scratch_path = fs::canonicalize(scratch.path())?;
        policy.readwrite_paths.push(scratch_path.clone());
        policy.private_paths.push(scratch_path.clone());
        let request = Request {
            operation: "media_read".into(),
            input: serde_json::json!({"path": target, "expected_sha256": expected_sha256}),
            workspace_root: executor.workspace_root().to_path_buf(),
            snapshot: executor.sandbox_permission_snapshot(),
            read_paths: authorized_reads,
            write_paths: authorized_writes,
        };
        let result = runtime.block_on(run_worker(&executor, &request, &scratch_path, &policy))?;
        executor.ensure_not_cancelled()?;
        let transfer: crate::media_input::PreparedMediaTransfer = serde_json::from_value(
            result
                .payload
                .ok_or_else(|| ToolError::plugin("sandbox media response has no payload"))?,
        )
        .map_err(|error| ToolError::invalid_input_error(&error))?;
        let prepared = transfer.into_prepared().map_err(ToolError::invalid_input)?;
        if let Some(expected) = expected_sha256.as_ref()
            && !prepared.sha256.eq_ignore_ascii_case(expected)
        {
            return Err(ToolError::invalid_input(
                "media revision changed before sandbox result delivery",
            ));
        }
        Ok(prepared)
    })
    .await
}

struct StagedFile {
    label: String,
    actual: PathBuf,
    staged: PathBuf,
    original: Option<Vec<u8>>,
    identity: Option<crate::fs_broker::FileIdentity>,
    permissions: Option<fs::Permissions>,
    capability: FileCapability,
    output_capability: FileCapability,
}

fn stage_mutation_inputs(
    executor: &ToolExecutor,
    plan: &mut Plan,
    scratch_path: &Path,
) -> Result<Vec<StagedFile>, ToolError> {
    let mut staged = Vec::new();
    let mut total = 0_usize;
    let mut unique = BTreeMap::new();
    for (label, path) in &plan.labels {
        unique.entry(path.clone()).or_insert(label.clone());
    }
    for (index, (path, label)) in unique.into_iter().enumerate() {
        executor.ensure_not_cancelled()?;
        let capability = plan
            .capabilities
            .remove(&path)
            .ok_or_else(|| ToolError::invalid_input("mutation target has no file capability"))?;
        let snapshot = capability.snapshot(MAX_FILE, executor.cancellation_token());
        executor.ensure_not_cancelled()?;
        let (original, permissions, identity) = match snapshot? {
            Some(snapshot) => (
                Some(snapshot.bytes),
                Some(snapshot.permissions),
                Some(snapshot.identity),
            ),
            None => (None, None, None),
        };
        total = total
            .checked_add(original.as_ref().map_or(0, Vec::len))
            .ok_or_else(|| ToolError::invalid_input("sandbox staging size overflow"))?;
        if total > MAX_TRANSACTION {
            return Err(ToolError::invalid_input(
                "sandbox transaction exceeds 64 MiB",
            ));
        }
        let stage = scratch_path.join(format!("file-{index}"));
        if let Some(bytes) = &original {
            let mut file = fs::File::create(&stage)?;
            for chunk in bytes.chunks(64 * 1024) {
                executor.ensure_not_cancelled()?;
                file.write_all(chunk)?;
            }
        }
        let output_capability = FileCapability::open(&stage, false)?;
        staged.push(StagedFile {
            label,
            actual: path,
            staged: stage,
            original,
            identity,
            permissions,
            capability,
            output_capability,
        });
    }
    Ok(staged)
}

fn execute_staged(
    executor: &ToolExecutor,
    mut plan: Plan,
    runtime: &tokio::runtime::Handle,
) -> Result<ToolInvocationExecution, ToolError> {
    executor.ensure_not_cancelled()?;
    plan.authorize(executor)?;
    let mut policy =
        crate::shell_sandbox::policy_for_paths(executor, &plan.reads, &plan.writes, &[])?;
    // Kernel mount policies resolve symlinks. Preserve lstat's lexical-link
    // contract in the trusted metadata broker; no target bytes are read here.
    if plan.operation == "fs.stat" {
        let label = plan.labels.first_key_value().expect("bound stat").0;
        let raw = if Path::new(label).is_absolute() {
            PathBuf::from(label)
        } else {
            plan.workspace_root.join(label)
        };
        if let Ok(metadata) = fs::symlink_metadata(&raw)
            && metadata.file_type().is_symlink()
        {
            let modified = metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| ToolError::invalid_input_error(&error))?
                .as_millis();
            let payload = serde_json::json!({
                "path": label, "kind": "symlink", "size": metadata.len(),
                "modified_at_ms": i64::try_from(modified).map_err(|error| ToolError::invalid_input_error(&error))?,
                "readonly": metadata.permissions().readonly(), "sha256": Value::Null,
                "hash_skipped": false, "symlink_target": fs::read_link(&raw)?.to_string_lossy(),
            });
            executor.ensure_not_cancelled()?;
            return from_response(ToolInvokeOutput::from_parts(
                format!("stat {label}"),
                format!("symlink · {} bytes", metadata.len()),
                serde_json::to_string_pretty(&payload)
                    .map_err(|error| ToolError::invalid_input_error(&error))?,
                Some(payload),
                BTreeMap::from([("sandbox".into(), "authorized_metadata_broker".into())]),
                Vec::new(),
            ));
        }
    }
    let scratch = tempfile::Builder::new()
        .prefix("agena-tool-worker-")
        .tempdir()?;
    let scratch_path = fs::canonicalize(scratch.path())?;
    policy.private_paths.push(scratch_path.clone());
    let staged = if plan.writes.is_empty() {
        Vec::new()
    } else {
        stage_mutation_inputs(executor, &mut plan, &scratch_path)?
    };
    if !staged.is_empty() {
        if let Some(mut ops) = plan.patch.take() {
            let stages = staged
                .iter()
                .map(|file| {
                    (
                        &file.actual,
                        file.staged.to_str().expect("UTF-8 staging path"),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let labels = plan
                .labels
                .iter()
                .map(|(label, actual)| (label.as_str(), stages[actual]))
                .collect::<BTreeMap<_, _>>();
            for op in &mut ops {
                op.remap_paths(&labels)?;
            }
            plan.input = serde_json::json!({"parsed_patch": ops});
        } else {
            plan.input["path"] = Value::String(staged[0].staged.to_string_lossy().into_owned());
        }
        plan.input["folder"] = Value::Null;
        plan.workspace_root = scratch_path.clone();
        // A mutation worker sees copied inputs and private outputs. No host
        // writable directory is mounted; exact publication happens below.
        policy.readonly_paths.clear();
        policy.readwrite_paths = vec![scratch_path.clone()];
    }
    let (request_read_paths, request_write_paths) =
        prepare_worker_request_paths(&mut policy, &scratch_path, !staged.is_empty());
    // Private copies have already passed the host's original-path authority.
    // The worker filter must use their new locations; applying host path rules
    // to random staging names would reject valid workspace-only policies.
    let snapshot = if staged.is_empty() {
        executor.sandbox_permission_snapshot()
    } else {
        ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .sandbox_permission_snapshot(&scratch_path)
    };
    let request = Request {
        operation: plan.operation.clone(),
        input: plan.input,
        workspace_root: plan.workspace_root,
        snapshot,
        read_paths: request_read_paths,
        write_paths: request_write_paths,
    };
    let mut response = runtime.block_on(run_worker(executor, &request, &scratch_path, &policy))?;
    executor.ensure_not_cancelled()?;
    response.metadata.insert(
        "sandbox".into(),
        if policy.disabled { "disabled" } else { "mxc" }.into(),
    );
    if staged.is_empty() {
        return from_response(response);
    }
    response
        .metadata
        .insert("sandbox_publication".into(), "approved_paths_only".into());
    let labels = staged
        .iter()
        .map(|file| {
            (
                file.staged.to_string_lossy().into_owned(),
                file.label.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    translate_mutation_receipt(&mut response, &plan.operation, &labels);
    let receipt = from_response(response)?;
    let modes = plan
        .moves
        .iter()
        .filter_map(|(source, target)| {
            staged
                .iter()
                .find(|file| &file.actual == source)
                .and_then(|file| file.permissions.clone())
                .map(|mode| (target.clone(), mode))
        })
        .collect::<BTreeMap<_, _>>();
    let mut total = 0;
    let mut changes = Vec::new();
    for file in staged {
        executor.ensure_not_cancelled()?;
        let snapshot = file
            .output_capability
            .snapshot(MAX_FILE, executor.cancellation_token());
        executor.ensure_not_cancelled()?;
        let updated = snapshot?.map(|snapshot| snapshot.bytes);
        if plan.operation != "apply_patch" && updated.is_none() {
            return Err(ToolError::invalid_input(
                "sandbox mutation removed its output file",
            ));
        }
        total += updated.as_ref().map_or(0, Vec::len);
        if total > MAX_TRANSACTION {
            return Err(ToolError::invalid_input("sandbox output exceeds 64 MiB"));
        }
        let permissions = modes.get(&file.actual).cloned().or(file.permissions);
        changes.push((
            file.capability,
            crate::tool::apply_patch::SandboxFileChange {
                path: file.actual,
                original: file.original,
                identity: file.identity,
                updated,
                permissions,
            },
        ));
    }
    executor
        .sandbox_permission_snapshot()
        .filesystem_restrictions(&plan.reads, &plan.writes)
        .map_err(|error| {
            ToolError::invalid_input(format!("sandbox publication denied: {error}"))
        })?;
    let cancel = executor.cancellation_token();
    crate::atomic_file::with_bound_mutation_locks(&plan.writes, cancel, || {
        crate::fs_broker::commit_cancellable(changes, cancel)
    })?;
    Ok(receipt)
}

fn prepare_worker_request_paths(
    policy: &mut SandboxPolicy,
    scratch_path: &Path,
    staged: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if staged {
        return (
            policy
                .readonly_paths
                .iter()
                .chain(&policy.readwrite_paths)
                .cloned()
                .collect(),
            policy.readwrite_paths.clone(),
        );
    }
    // Capture authorized host paths before mounting the worker's private
    // scratch directory into the OS sandbox policy. Otherwise the worker's
    // PathFilter validates `scratch_path` against the user's host policy
    // (where `external` defaults to `deny`), breaking every read-only tool.
    let authorized_reads = policy
        .readonly_paths
        .iter()
        .chain(&policy.readwrite_paths)
        .cloned()
        .collect();
    let authorized_writes = policy.readwrite_paths.clone();
    policy.readwrite_paths.push(scratch_path.to_path_buf());
    (authorized_reads, authorized_writes)
}

fn translate_mutation_receipt(
    response: &mut ToolInvokeOutput,
    operation: &str,
    labels: &BTreeMap<String, String>,
) {
    let Some(payload) = response.payload.as_mut() else {
        return;
    };
    let translate = |path: &mut Value| {
        if let Some(label) = path.as_str().and_then(|value| labels.get(value)) {
            *path = Value::String(label.clone());
        }
    };
    if operation != "apply_patch" {
        if let Some(path) = payload.get_mut("path") {
            translate(path);
        }
        if let Some(label) = labels.values().next() {
            let text = |field| {
                payload
                    .get(field)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            let number = |field| {
                payload
                    .get(field)
                    .and_then(Value::as_u64)
                    .unwrap_or_default()
            };
            if operation == "fs.write" {
                let kind = if text("kind") == "created" {
                    "Created"
                } else {
                    "Updated"
                };
                response.title = format!("{kind} {label}");
                response.output_text = format!(
                    "{kind} '{label}' ({} bytes, sha256={}).",
                    number("bytes"),
                    text("sha256")
                );
            } else {
                response.title = format!("Replaced text in {label}");
                response.output_text = format!(
                    "Replaced {} occurrence(s) in '{label}' (sha256 {} -> {}).",
                    number("replacements"),
                    text("before_sha256"),
                    text("after_sha256")
                );
            }
            if response.metadata.contains_key("path") {
                response.metadata.insert("path".into(), label.clone());
            }
        }
    }
    if let Some(changes) = payload.get_mut("changes").and_then(Value::as_array_mut) {
        for change in changes.iter_mut() {
            for field in ["path", "from_path"] {
                if let Some(path) = change.get_mut(field) {
                    translate(path);
                }
            }
        }
        response.output_text = format!("Applied patch to {} file(s).", changes.len());
    }
    if let Some(progress) = payload.get_mut("progress").and_then(Value::as_array_mut) {
        for entry in progress {
            let line = entry.as_str().unwrap_or_default();
            if let Some(paths) = line.strip_prefix("applied move ")
                && let Some((from, to)) = paths.split_once(" -> ")
                && let (Some(from), Some(to)) = (labels.get(from), labels.get(to))
            {
                *entry = Value::String(format!("applied move {from} -> {to}"));
            } else {
                for prefix in ["applied add ", "applied delete ", "applied update "] {
                    if let Some(label) = line.strip_prefix(prefix).and_then(|path| labels.get(path))
                    {
                        *entry = Value::String(format!("{prefix}{label}"));
                        break;
                    }
                }
            }
        }
    }
    if let Some(diff) = payload.get_mut("diff")
        && let Some(text) = diff.as_str()
    {
        let mut translated = String::with_capacity(text.len());
        let mut in_hunk = false;
        let label = |path: &str| {
            labels
                .get(path)
                .map_or_else(|| path.to_owned(), String::clone)
        };
        for line in text.split_inclusive('\n') {
            if let Some(header) = line.strip_prefix("diff --git a/")
                && let Some((from, to)) = header.trim_end_matches('\n').split_once(" b/")
            {
                in_hunk = false;
                translated.push_str(&format!("diff --git a/{} b/{}\n", label(from), label(to)));
            } else if !in_hunk
                && let Some((prefix, path)) = [
                    "rename from ",
                    "rename to ",
                    "--- a/",
                    "+++ b/",
                    "--- ",
                    "+++ ",
                ]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix).map(|path| (prefix, path)))
            {
                translated.push_str(&format!("{prefix}{}\n", label(path.trim_end_matches('\n'))));
            } else {
                in_hunk |= line.starts_with("@@");
                translated.push_str(line);
            }
        }
        *diff = Value::String(translated);
    }
}

async fn run_worker(
    executor: &ToolExecutor,
    request: &Request,
    cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<ToolInvokeOutput, ToolError> {
    run_worker_request(request, cwd, policy, executor.cancellation_token()).await
}

async fn run_worker_request(
    request: &Request,
    cwd: &Path,
    policy: &SandboxPolicy,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<ToolInvokeOutput, ToolError> {
    if !policy.disabled && !agena_process::sandbox::enabled() {
        return Err(ToolError::invalid_input(
            "MXC is required by this worker but the native sandbox launcher is disabled",
        ));
    }
    let bytes =
        serde_json::to_vec(request).map_err(|error| ToolError::invalid_input_error(&error))?;
    if bytes.len() > MAX_TRANSFER {
        return Err(ToolError::invalid_input(
            "sandbox worker request exceeds 96 MiB",
        ));
    }
    let executable = agena_process::sandbox::launcher_executable()?;
    let mut command = agena_process::sandbox::command(
        executable
            .to_str()
            .ok_or_else(|| ToolError::invalid_input("sandbox worker executable is not UTF-8"))?,
        &[WORKER_ARGUMENT.into()],
        cwd,
        &std::env::vars().collect(),
        policy,
    )?;
    if policy.disabled {
        let environment = agena_process::sandbox::sanitize_environment(&std::env::vars().collect());
        command.env_clear().envs(environment);
    }
    let result =
        agena_process::output_with_input(command, &bytes, Duration::from_secs(120), MAX_TRANSFER);
    let output = match cancel {
        Some(cancel) => {
            tokio::select! { biased; _ = cancel.cancelled() => return Err(ToolError::Cancelled), result = result => result? }
        }
        None => result.await?,
    };
    if !output.status.success() {
        return Err(ToolError::invalid_input(format!(
            "MXC tool worker failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    match serde_json::from_slice::<Response>(&output.stdout)
        .map_err(|error| ToolError::plugin(format!("invalid sandbox worker response: {error}")))?
    {
        Response::Ok { result } => Ok(result),
        Response::PolicyDenied { denial } => Err(ToolError::PolicyDenied(Box::new(denial))),
        Response::Error { failure } => Err(failure.into_tool_error()),
    }
}

fn execute_worker_request(
    request: Request,
    bundled: BundledWorker,
) -> Result<ToolInvokeOutput, ToolError> {
    let snapshot = request.snapshot.clone();
    let reads = request.read_paths.clone();
    let writes = request.write_paths.clone();
    let filter_workspace = request.workspace_root.clone();
    let filter = agena_tool::path_filter::PathFilter::<ToolError>::new(move |path| match snapshot
        .check_granted_path(AccessKind::Read, path, &reads, &writes)
    {
        PermissionDecision::Allow => Ok(()),
        PermissionDecision::Deny { reason }
        | PermissionDecision::Ask { reason }
        | PermissionDecision::Auto { reason } => {
            let action = agena_domain::PermissionAction::PathAccess {
                access_kind: "read".to_owned(),
                workspace_root: filter_workspace.to_string_lossy().into_owned(),
                target_path: path.to_string_lossy().into_owned(),
            };
            Err(ToolError::PolicyDenied(Box::new(
                agena_domain::PolicyDeniedResult {
                    action: action.clone(),
                    related_actions: Vec::new(),
                    denied_actions: vec![action],
                    explanation: reason.clone(),
                    reason,
                    source: Some("sandbox_policy".into()),
                    scope: None,
                    operator: None,
                    authority: agena_domain::PermissionAuthorityKind::StaticPolicy,
                    rule_id: None,
                    rule_revision_ms: None,
                    trace: Vec::new(),
                },
            )))
        }
    });
    let predicate = filter.predicate();
    let executor = ToolExecutor::new(
        &request.workspace_root,
        ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        ),
        PluginHost::new_empty(),
        None,
        None,
    )
    .with_read_path_authorizer(Arc::new({
        let predicate = predicate.clone();
        move |path| {
            if predicate.allows(path) {
                Ok(())
            } else {
                Err(ToolError::invalid_input(format!(
                    "sandbox read is outside approved paths: {}",
                    path.display()
                )))
            }
        }
    }));
    let result = if request.operation == "media_read" {
        let path = required_string(&request.input, "path")?;
        if !predicate.allows(Path::new(path)) {
            Err(ToolError::invalid_input(
                "sandbox media path is outside approved reads",
            ))
        } else {
            let prepared = crate::media_input::read_local(
                Path::new(""),
                path,
                request.input.get("expected_sha256").and_then(Value::as_str),
            )
            .map_err(ToolError::invalid_input)?;
            let transfer = crate::media_input::PreparedMediaTransfer::from(prepared);
            let mut result = ToolInvokeOutput::text("Media prepared in MXC sandbox");
            result.payload = Some(
                serde_json::to_value(transfer)
                    .map_err(|error| ToolError::invalid_input_error(&error))?,
            );
            Ok(result)
        }
    } else if request.operation == "media_inspect" {
        media::inspect_in_worker(request.input)
    } else if request.operation == "apply_patch" {
        let ops: Vec<crate::tool::apply_patch::PatchOp> = serde_json::from_value(
            request
                .input
                .get("parsed_patch")
                .cloned()
                .unwrap_or(Value::Null),
        )
        .map_err(|error| ToolError::invalid_patch(error.to_string()))?;
        let mut labels = BTreeMap::new();
        let mut capabilities = BTreeMap::new();
        for op in &ops {
            let (source, target) = op.paths();
            for path in std::iter::once(source).chain(target) {
                let actual = PathBuf::from(path);
                if !predicate.allows(&actual) || !actual.starts_with(&request.workspace_root) {
                    return Err(ToolError::invalid_patch(
                        "stage path is outside the patch workspace",
                    ));
                }
                labels.insert(path.to_owned(), actual.clone());
                capabilities.insert(
                    actual.clone(),
                    FileCapability::open_anchored(&request.workspace_root, &actual, false)?,
                );
            }
        }
        crate::tool::apply_patch::execute_bound(&executor, ops, labels, capabilities)
            .and_then(crate::tool::orchestrator::render_patch)
            .map(crate::tool::router::tool_execution_to_invoke_output)
    } else if request.operation == "read" {
        let input = crate::part::ReadToolInput::parse_input(request.input)
            .map_err(ToolError::from_plugin_error)?;
        if !predicate.allows(Path::new(&input.file_path)) {
            return filter.finish(Err(ToolError::invalid_input(
                "sandbox read is outside approved paths",
            )));
        }
        crate::tool::read::execute_in_worker(&executor, &input)
            .map(crate::tool::router::tool_execution_to_invoke_output)
    } else if matches!(request.operation.as_str(), "glob" | "grep") {
        crate::tool::orchestrator::execute_tool(
            &executor,
            &request.operation,
            request.input,
            ToolRuntimeContext::default(),
        )
        .map(crate::tool::router::tool_execution_to_invoke_output)
    } else {
        bundled(&request.operation, request.input, &request.workspace_root)
            .map_err(ToolError::from_plugin_error)
    };
    filter.finish(result)
}

fn encode_worker_response(result: Result<ToolInvokeOutput, ToolError>) -> Response {
    let failure = match result {
        Ok(result) => return Response::Ok { result },
        Err(ToolError::PolicyDenied(denial)) => return Response::PolicyDenied { denial: *denial },
        Err(ToolError::Cancelled) => WorkerFailure::Cancelled,
        Err(ToolError::InvalidInput { diagnostic, fields }) => WorkerFailure::InvalidInput {
            message: diagnostic.to_string(),
            fields,
        },
        Err(ToolError::InvalidPatch(diagnostic)) => WorkerFailure::InvalidPatch {
            message: diagnostic.to_string(),
        },
        Err(ToolError::Io(error)) => WorkerFailure::Io {
            kind: error.kind().into(),
            message: error.to_string(),
        },
        Err(ToolError::Plugin(failure)) => {
            let diagnostic = failure.to_string();
            WorkerFailure::Tool {
                public: Box::new(failure.public),
                diagnostic,
            }
        }
        Err(error) => {
            let diagnostic = error.to_string();
            let plugin = error.into_plugin_error();
            WorkerFailure::Tool {
                public: plugin.failure,
                diagnostic,
            }
        }
    };
    Response::Error { failure }
}

fn from_response(response: ToolInvokeOutput) -> Result<ToolInvocationExecution, ToolError> {
    let output = ToolOutput::from_json_payload(response.payload.as_ref()).map_err(|error| {
        ToolError::from_plugin_error(agena_plugin_host::schema::output_contract_error(error))
    })?;
    let apply_patch = agena_tool::ApplyPatchExecution::from_tool_payload(
        response.payload.as_ref().unwrap_or(&Value::Null),
    );
    Ok(ToolInvocationExecution {
        output,
        apply_patch,
        view: ToolExecutionView {
            title: response.title,
            summary: response.summary,
            output_text: response.output_text,
            metadata: response.metadata,
            attachments: response.attachments,
        },
    })
}

/// Called by the executable before normal CLI parsing or runtime initialization.
/// Return None for ordinary invocations. The bundled handler contains only pure
/// native file operations, with no model or plugin bootstrap.
pub fn try_run_worker(bundled: BundledWorker) -> Option<i32> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(WORKER_ARGUMENT)) {
        return None;
    }
    let result = (|| -> Result<ToolInvokeOutput, ToolError> {
        if std::env::args_os().count() != 2 {
            return Err(ToolError::invalid_input("invalid sandbox worker arguments"));
        }
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_TRANSFER as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_TRANSFER {
            return Err(ToolError::invalid_input("sandbox worker request too large"));
        }
        let request: Request = serde_json::from_slice(&bytes)
            .map_err(|error| ToolError::invalid_input_error(&error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let _guard = runtime.enter();
        execute_worker_request(request, bundled)
    })();
    let response = encode_worker_response(result);
    let result = serde_json::to_writer(std::io::stdout().lock(), &response);
    match result {
        Ok(()) => {
            let _ = std::io::stdout().flush();
            Some(0)
        }
        Err(error) => {
            eprintln!("sandbox response serialization failed: {error}");
            Some(125)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filesystem_tool(name: &str) -> RegisteredTool {
        RegisteredTool::new(
            "agena.fs".parse().unwrap(),
            agena_plugin_host::sdk::ToolDefinition {
                name: name.into(),
                contract: Default::default(),
                docs: Default::default(),
                runtime: Default::default(),
                tags: vec![],
                applies_to: Default::default(),
                mcp_exposure: None,
            },
        )
        .unwrap()
    }

    fn executor(root: &Path) -> ToolExecutor {
        ToolExecutor::new(
            root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            PluginHost::new_empty(),
            None,
            None,
        )
        .with_sandbox_enabled(false)
    }

    #[test]
    fn capability_open_error_is_disclosed_only_after_path_authorization() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let private = root.join("private");
        fs::write(&private, "fixture").unwrap();
        let allowed = executor(&root);
        let denied = allowed.clone().with_permission_config(
            &serde_json::from_value(serde_json::json!({
                "path": {"workspace":"readwrite", "rules":{"<workspace>/private":"deny"}}
            }))
            .unwrap(),
        );
        let tool = filesystem_tool("read");
        let invocation = ToolInvocation::new(
            "fs.read",
            serde_json::json!({
                "file_path": "private/descendant"
            })
            .try_into()
            .unwrap(),
        );
        let mut checks = Vec::new();
        let mut denied_plan = denied
            .collect_builtin_effect_checks(&mut checks, &tool, &invocation, None)
            .unwrap()
            .unwrap();
        assert!(
            matches!(checks.as_slice(), [check] if matches!(check.decision, PermissionDecision::Deny { .. }))
        );
        assert!(matches!(
            denied_plan.authorize(&denied),
            Err(ToolError::PolicyDenied(_))
        ));
        assert_eq!(fs::read_to_string(&private).unwrap(), "fixture");
        let mut allowed_plan = plan(&allowed, &tool, &invocation).unwrap().unwrap();
        assert!(
            matches!(allowed_plan.authorize(&allowed), Err(ToolError::Io(error))
            if error.kind() == std::io::ErrorKind::NotADirectory)
        );
    }

    #[cfg(unix)]
    #[test]
    fn patch_planning_and_unbound_execution_reject_root_as_an_invalid_patch() {
        let fixture = tempfile::tempdir().unwrap();
        let executor = executor(fixture.path());
        let patch = "*** Begin Patch\n*** Add File: /\n+fixture\n*** End Patch";
        let invocation = ToolInvocation::new(
            "fs.apply_patch",
            serde_json::json!({"patch":patch}).try_into().unwrap(),
        );
        let error = plan(&executor, &filesystem_tool("apply_patch"), &invocation)
            .err()
            .unwrap();
        assert!(matches!(error, ToolError::InvalidPatch(_)));
        let result = crate::tool::apply_patch::execute_bound(
            &executor,
            crate::tool::apply_patch::parse_patch(patch).unwrap(),
            BTreeMap::from([("/".into(), PathBuf::from("/"))]),
            BTreeMap::new(),
        );
        assert!(matches!(result, Err(ToolError::InvalidPatch(_))));
    }

    #[cfg(unix)]
    #[test]
    fn staging_accepts_long_file_names_and_keeps_the_receipt_path() {
        let fixture = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let name = format!("{}.txt", "a".repeat(251));
        let path = root.join(&name);
        fs::write(&path, b"original").unwrap();
        let executor = executor(&root);
        let invocation = ToolInvocation::new(
            "fs.write",
            serde_json::json!({
                "path": name, "content": "changed"
            })
            .try_into()
            .unwrap(),
        );
        let mut plan = plan(&executor, &filesystem_tool("write"), &invocation)
            .unwrap()
            .unwrap();
        plan.authorize(&executor).unwrap();
        let files = stage_mutation_inputs(
            &executor,
            &mut plan,
            &scratch.path().canonicalize().unwrap(),
        )
        .unwrap();
        let [file] = files.as_slice() else {
            panic!("expected one staged file")
        };
        assert_eq!(file.actual, path);
        assert_eq!(fs::read(&file.staged).unwrap(), b"original");
        let mut response = ToolInvokeOutput::text("Staged result");
        response.payload =
            Some(serde_json::json!({"path": file.staged, "kind": "updated", "bytes": 7}));
        translate_mutation_receipt(
            &mut response,
            "fs.write",
            &BTreeMap::from([(
                file.staged.to_string_lossy().into_owned(),
                file.label.clone(),
            )]),
        );
        assert_eq!(response.payload.unwrap()["path"], name);
        assert!(response.output_text.contains(&name));
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires AGENA_TEST_SANDBOX_LAUNCHER and native MXC prerequisites"]
    fn native_filesystem_worker_writes_only_the_writable_child_of_a_readonly_parent() {
        use sha2::Digest;

        let launcher = std::env::var_os("AGENA_TEST_SANDBOX_LAUNCHER")
            .expect("set AGENA_TEST_SANDBOX_LAUNCHER to an existing Agena executable");
        agena_process::sandbox::configure_launcher(PathBuf::from(launcher)).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        fs::create_dir(root.join("output")).unwrap();
        let path = root.join("output/result.txt");
        let executor = ToolExecutor::new(
            &root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            PluginHost::new_empty(),
            None,
            None,
        )
        .with_permission_config(
            &serde_json::from_value(serde_json::json!({
                "path": {"workspace":"readonly", "external":"deny", "rules": {
                    "<workspace>/output":"readwrite"
                }},
                "network": {"default":"deny"}
            }))
            .unwrap(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for content in ["created through MXC", "replaced through MXC"] {
            let mut input = serde_json::json!({"path":path,"content":content});
            if path.exists() {
                input["expected_sha256"] =
                    Value::String(hex::encode(sha2::Sha256::digest(fs::read(&path).unwrap())));
            }
            let plan = Plan {
                operation: "fs.write".into(),
                input,
                workspace_root: root.clone(),
                reads: vec![path.clone()],
                writes: vec![path.clone()],
                labels: BTreeMap::from([("output/result.txt".into(), path.clone())]),
                capabilities: BTreeMap::from([(
                    path.clone(),
                    FileCapability::open(&path, true).unwrap(),
                )]),
                capability_error: None,
                patch: None,
                moves: vec![],
            };
            let result = runtime.block_on(execute(&executor, plan)).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert_eq!(
                result.view.metadata.get("sandbox").map(String::as_str),
                Some("mxc")
            );
        }
        let readonly = root.join("readonly.txt");
        fs::write(&readonly, "unchanged").unwrap();
        let denied = Plan {
            operation: "fs.write".into(),
            input: serde_json::json!({
                "path":readonly,
                "content":"forbidden",
                "expected_sha256":hex::encode(sha2::Sha256::digest(fs::read(&readonly).unwrap()))
            }),
            workspace_root: root,
            reads: vec![readonly.clone()],
            writes: vec![readonly.clone()],
            labels: BTreeMap::from([("readonly.txt".into(), readonly.clone())]),
            capabilities: BTreeMap::from([(
                readonly.clone(),
                FileCapability::open(&readonly, true).unwrap(),
            )]),
            capability_error: None,
            patch: None,
            moves: vec![],
        };
        assert!(runtime.block_on(execute(&executor, denied)).is_err());
        assert_eq!(fs::read_to_string(readonly).unwrap(), "unchanged");
    }

    #[test]
    fn sandbox_mutation_rechecks_write_before_reading_or_starting_worker() {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let path = root.join("input.txt");
        fs::write(&path, b"original").unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = seen.clone();
        let executor = ToolExecutor::new(
            &root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            PluginHost::new_empty(),
            None,
            None,
        )
        .with_path_effect_authorizer(Arc::new(move |access, path| {
            observed.lock().unwrap().push((access, path.to_owned()));
            if access == AccessKind::Write {
                Err(ToolError::invalid_input(
                    "write target needs its current invocation approval",
                ))
            } else {
                Ok(())
            }
        }));
        let plan = Plan {
            operation: "fs.write".into(),
            input: serde_json::json!({"path":path,"content":"changed"}),
            workspace_root: root,
            reads: vec![path.clone()],
            writes: vec![path.clone()],
            labels: BTreeMap::from([("input.txt".into(), path.clone())]),
            capabilities: BTreeMap::from([(
                path.clone(),
                FileCapability::open(&path, true).unwrap(),
            )]),
            capability_error: None,
            patch: None,
            moves: vec![],
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = execute_staged(&executor, plan, runtime.handle()).unwrap_err();
        assert!(error.to_string().contains("current invocation approval"));
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(AccessKind::Read, path.clone()), (AccessKind::Write, path)]
        );
    }

    #[test]
    fn worker_keeps_field_issues_and_partial_publication_disposition() {
        let roundtrip = |error| {
            let json = serde_json::to_vec(&encode_worker_response(Err(error))).unwrap();
            let Response::Error { failure } = serde_json::from_slice(&json).unwrap() else {
                panic!("expected worker failure")
            };
            failure.into_tool_error()
        };
        let error = roundtrip(ToolError::invalid_field(
            "file_path",
            agena_failure::FieldIssueKind::NotFound,
            "missing",
        ));
        assert_eq!(
            error.field_issues(),
            &[agena_failure::FieldIssue::new(
                "file_path",
                agena_failure::FieldIssueKind::NotFound
            )]
        );
        let error = roundtrip(ToolError::incomplete_rollback(
            "publication failed and rollback failed for two files".into(),
        ));
        let ToolError::Plugin(problem) = error else {
            panic!("expected partial publication problem")
        };
        assert_eq!(problem.public.code.as_str(), "fs.rollback_incomplete");
        assert_eq!(
            problem.public.impact,
            agena_failure::FailureImpact::PartialSuccess
        );
        assert_eq!(problem.public.retry, agena_failure::RetryDirective::Never);
    }

    #[test]
    fn output_path_rewrite_preserves_structured_types() {
        let mut response = ToolInvokeOutput::text("fixture");
        response.payload = Some(serde_json::json!({
            "changes": [{"path": "/private/stage/a"}],
            "diff": "--- /private/stage/a\n@@ -1 +1 @@\n+literal /private/stage/a\n",
            "count": 2, "ok": true
        }));
        translate_mutation_receipt(
            &mut response,
            "apply_patch",
            &BTreeMap::from([("/private/stage/a".into(), "src/a.rs".into())]),
        );
        let value = response.payload.unwrap();
        assert_eq!(value["changes"][0]["path"], "src/a.rs");
        assert_eq!(
            value["diff"],
            "--- src/a.rs\n@@ -1 +1 @@\n+literal /private/stage/a\n"
        );
        assert_eq!(value["count"], 2);
        assert_eq!(value["ok"], true);
    }

    #[test]
    fn read_only_worker_request_excludes_scratch_path_under_external_deny() {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("secret")).unwrap();
        fs::write(root.join("docs/guide.md"), "# Guide\n").unwrap();
        fs::write(root.join("secret/token.txt"), "top-secret").unwrap();

        let scratch = tempfile::Builder::new()
            .prefix("agena-tool-worker-test-")
            .tempdir()
            .unwrap();
        let scratch_path = fs::canonicalize(scratch.path()).unwrap();
        let scratch_probe = scratch_path.join("probe.txt");
        fs::write(&scratch_probe, "private").unwrap();

        let permission: agena_domain::PermissionConfig =
            serde_json::from_value(serde_json::json!({
                "path": {
                    "workspace": "readwrite",
                    "external": "deny",
                    "rules": {
                        "<workspace>/secret": "deny"
                    }
                }
            }))
            .unwrap();
        let executor = ToolExecutor::new(
            &root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            PluginHost::new_empty(),
            None,
            None,
        )
        .with_permission_config(&permission);

        let mut policy = crate::shell_sandbox::policy_for_paths(
            &executor,
            std::slice::from_ref(&root),
            &[],
            &[],
        )
        .unwrap();
        policy.private_paths.push(scratch_path.clone());
        let (request_reads, request_writes) =
            prepare_worker_request_paths(&mut policy, &scratch_path, false);

        assert!(policy.readwrite_paths.contains(&scratch_path));
        assert!(!request_reads.contains(&scratch_path));
        assert!(request_writes.is_empty());

        let snapshot = executor.sandbox_permission_snapshot();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();

        let unused_bundled: BundledWorker = |_, _, _| {
            Err(agena_plugin_sdk::PluginError::internal(
                "unexpected bundled call",
            ))
        };

        // 1. Default global permissions (workspace: readwrite, external: readonly):
        //    glob at workspace root must succeed without being tripped by scratch_path.
        let default_executor = ToolExecutor::new(
            &root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            PluginHost::new_empty(),
            None,
            None,
        )
        .with_permission_config(&agena_domain::PermissionConfig::global_default());
        let mut default_policy = crate::shell_sandbox::policy_for_paths(
            &default_executor,
            std::slice::from_ref(&root),
            &[],
            &[],
        )
        .unwrap();
        default_policy.private_paths.push(scratch_path.clone());
        let (default_reads, default_writes) =
            prepare_worker_request_paths(&mut default_policy, &scratch_path, false);
        assert!(default_policy.readwrite_paths.contains(&scratch_path));
        assert!(!default_reads.contains(&scratch_path));
        assert!(default_writes.is_empty());

        let default_glob = Request {
            operation: "glob".into(),
            input: serde_json::json!({
                "pattern": "**/*.md",
                "path": root,
            }),
            workspace_root: root.clone(),
            snapshot: default_executor.sandbox_permission_snapshot(),
            read_paths: default_reads,
            write_paths: default_writes,
        };
        let default_glob_output = execute_worker_request(default_glob, unused_bundled).unwrap();
        assert!(
            default_glob_output.output_text.contains("guide.md"),
            "expected guide.md in glob output, got: {}",
            default_glob_output.output_text
        );

        // 2. Scoped glob with a sibling denied subtree must succeed inside docs/
        let glob_request = Request {
            operation: "glob".into(),
            input: serde_json::json!({
                "pattern": "**/*.md",
                "path": root.join("docs"),
            }),
            workspace_root: root.clone(),
            snapshot: snapshot.clone(),
            read_paths: request_reads.clone(),
            write_paths: request_writes.clone(),
        };
        let glob_output = execute_worker_request(glob_request, unused_bundled).unwrap();
        assert!(
            glob_output.output_text.contains("guide.md"),
            "expected guide.md in glob output, got: {}",
            glob_output.output_text
        );

        // 2. read inside workspace must succeed
        let read_request = Request {
            operation: "read".into(),
            input: serde_json::json!({
                "file_path": root.join("docs/guide.md"),
            }),
            workspace_root: root.clone(),
            snapshot: snapshot.clone(),
            read_paths: request_reads.clone(),
            write_paths: request_writes.clone(),
        };
        let read_output = execute_worker_request(read_request, unused_bundled).unwrap();
        assert!(read_output.output_text.contains("# Guide"));

        // 3. glob hitting a denied subtree fails as clean PolicyDenied (not garbled InvalidInput)
        let denied_request = Request {
            operation: "glob".into(),
            input: serde_json::json!({
                "pattern": "**/*",
                "path": root,
            }),
            workspace_root: root.clone(),
            snapshot: snapshot.clone(),
            read_paths: request_reads.clone(),
            write_paths: request_writes.clone(),
        };
        let denied_err = execute_worker_request(denied_request, unused_bundled).unwrap_err();
        match &denied_err {
            ToolError::PolicyDenied(denial) => {
                assert!(!denial.reason.contains("Deny {"), "{}", denial.reason);
                assert_eq!(denial.source.as_deref(), Some("sandbox_policy"));
            }
            other => panic!("expected PolicyDenied, got {other:?}"),
        }
        assert!(matches!(
            encode_worker_response(Err(denied_err)),
            Response::PolicyDenied { .. }
        ));

        // 4. walking private scratch dir is also blocked by the read-only worker filter
        let scratch_request = Request {
            operation: "glob".into(),
            input: serde_json::json!({
                "pattern": "**/*",
                "path": scratch_path,
            }),
            workspace_root: root.clone(),
            snapshot: snapshot.clone(),
            read_paths: request_reads,
            write_paths: request_writes,
        };
        assert!(matches!(
            execute_worker_request(scratch_request, unused_bundled),
            Err(ToolError::PolicyDenied(_))
        ));

        // 5. read_media authorization check passes without scratch_path in write_paths
        let media_target = root.join("docs/guide.md");
        let media_policy = crate::shell_sandbox::policy_for_paths(
            &executor,
            std::slice::from_ref(&media_target),
            &[],
            &[],
        )
        .unwrap();
        assert!(matches!(
            snapshot.check_granted_path(
                AccessKind::Read,
                &media_target,
                &media_policy.readonly_paths,
                &media_policy.readwrite_paths,
            ),
            PermissionDecision::Allow
        ));
    }
}
