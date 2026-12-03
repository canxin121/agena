use std::collections::BTreeMap;
#[cfg(test)]
use std::fs;
use std::fs::Permissions;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

mod edit;
mod format;
#[cfg(test)]
mod sandbox_tests;
use edit::{MatchBudget, apply_hunks};
pub(crate) use format::parse_patch;
use uuid::Uuid;

use crate::{
    fs_broker::{FileCapability, FileIdentity},
    part::ApplyPatchToolInput,
};

use super::{ToolError, ToolExecutor};
use agena_tool::{AppliedFileChange, ApplyPatchExecution, PatchOpKind};

pub(crate) const MAX_PATCH_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_PATCH_OPERATIONS: usize = 256;
pub(crate) const MAX_PATCH_TRANSACTION_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum PatchOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Hunk {
    old: String,
    new: String,
    contexts: Vec<String>,
    end_of_file: bool,
    old_no_newline: bool,
    new_no_newline: bool,
}

#[derive(Debug)]
enum PreparedPatchOp {
    Add {
        path: String,
        absolute: PathBuf,
        content: String,
    },
    Delete {
        path: String,
        absolute: PathBuf,
        original: String,
        identity: FileIdentity,
        permissions: Permissions,
    },
    Update {
        path: String,
        absolute: PathBuf,
        original: String,
        identity: FileIdentity,
        updated: String,
    },
    Move {
        path: String,
        target_path: String,
        source: PathBuf,
        target: PathBuf,
        original: String,
        identity: FileIdentity,
        updated: String,
        permissions: Permissions,
    },
}

/// One host-bound target and the revisions captured around sandbox execution.
/// Paths and original permissions must come from the host's fixed staging
/// map, never from a worker-provided destination.
#[derive(Debug)]
pub(crate) struct SandboxFileChange {
    pub path: PathBuf,
    pub original: Option<Vec<u8>>,
    pub identity: Option<FileIdentity>,
    pub updated: Option<Vec<u8>>,
    pub permissions: Option<Permissions>,
}

/// Exercise the production capability broker with captured sandbox revisions.
/// Production callers retain capabilities before the worker starts; this
/// adapter exists only for publication tests that do not run a worker.
#[cfg(test)]
fn commit_sandbox_changes(changes: Vec<SandboxFileChange>) -> Result<(), ToolError> {
    let changes = changes
        .into_iter()
        .map(|change| {
            let capability = crate::fs_broker::FileCapability::open(&change.path, true)?;
            Ok((capability, change))
        })
        .collect::<Result<Vec<_>, ToolError>>()?;
    crate::fs_broker::commit(changes)
}

impl PatchOp {
    pub(crate) fn paths(&self) -> (&str, Option<&str>) {
        match self {
            Self::Add { path, .. } | Self::Delete { path } => (path, None),
            Self::Update { path, move_to, .. } => (path, move_to.as_deref()),
        }
    }

    pub(crate) fn remap_paths(&mut self, map: &BTreeMap<&str, &str>) -> Result<(), ToolError> {
        let resolve = |path: &mut String| -> Result<(), ToolError> {
            *path = map
                .get(path.as_str())
                .ok_or_else(|| ToolError::invalid_patch("patch path was not bound"))?
                .to_string();
            Ok(())
        };
        match self {
            Self::Add { path, .. } | Self::Delete { path } => resolve(path),
            Self::Update { path, move_to, .. } => {
                resolve(path)?;
                if let Some(target) = move_to {
                    resolve(target)?;
                }
                Ok(())
            }
        }
    }
}

pub(crate) struct PatchResult {
    pub execution: ApplyPatchExecution,
    pub additions: usize,
    pub deletions: usize,
    pub diff_truncated: bool,
}

pub(crate) fn execute(
    executor: &ToolExecutor,
    input: &ApplyPatchToolInput,
) -> Result<PatchResult, ToolError> {
    let ops = parse_patch(&input.patch)?;
    let labels = ops
        .iter()
        .flat_map(|op| {
            let (source, target) = op.paths();
            std::iter::once(source).chain(target)
        })
        .map(|label| {
            (
                label.to_owned(),
                executor.resolve_target_path_in_folder(label, input.folder.as_deref()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let capabilities = labels
        .values()
        .map(|path| {
            if path.file_name().is_none() {
                return Err(ToolError::invalid_patch(
                    "mutation target must have a file name",
                ));
            }
            Ok((path.clone(), FileCapability::open(path, true)?))
        })
        .collect::<Result<BTreeMap<_, _>, ToolError>>()?;
    execute_bound(executor, ops, labels, capabilities)
}

pub(crate) fn execute_bound(
    executor: &ToolExecutor,
    ops: Vec<PatchOp>,
    labels: BTreeMap<String, PathBuf>,
    capabilities: BTreeMap<PathBuf, FileCapability>,
) -> Result<PatchResult, ToolError> {
    if ops.is_empty() || ops.len() > MAX_PATCH_OPERATIONS {
        return Err(ToolError::invalid_patch(format!(
            "patch must contain 1–{MAX_PATCH_OPERATIONS} operations"
        )));
    }
    let lock_paths = capabilities.keys().cloned().collect::<Vec<_>>();
    executor.authorize_sandbox_paths(&lock_paths, &lock_paths)?;
    let prepared = prepare_operations(executor, ops, &labels, &capabilities)?;
    let mut files = Vec::with_capacity(prepared.len());
    let mut progress = Vec::with_capacity(prepared.len());
    let mut diff = String::new();
    let mut additions = 0;
    let mut deletions = 0;
    let mut diff_truncated = false;
    let mut changes = Vec::with_capacity(prepared.len());
    for op in prepared {
        executor.ensure_not_cancelled()?;
        progress.push(describe_applied_op(&op));
        let (path, from_path, kind) = match &op {
            PreparedPatchOp::Add { path, .. } => (path, None, PatchOpKind::Add),
            PreparedPatchOp::Delete { path, .. } => (path, None, PatchOpKind::Delete),
            PreparedPatchOp::Update { path, .. } => (path, None, PatchOpKind::Update),
            PreparedPatchOp::Move {
                path, target_path, ..
            } => (target_path, Some(path.clone()), PatchOpKind::Move),
        };
        let source = from_path.as_deref().unwrap_or(path);
        let (before, after, mode_header) = match &op {
            PreparedPatchOp::Add { content, .. } => (
                None,
                Some(content.as_str()),
                "new file mode 100644\n".to_owned(),
            ),
            PreparedPatchOp::Delete { original, .. } => (
                Some(original.as_str()),
                None,
                "deleted file mode 100644\n".to_owned(),
            ),
            PreparedPatchOp::Update {
                original, updated, ..
            } => (
                Some(original.as_str()),
                Some(updated.as_str()),
                String::new(),
            ),
            PreparedPatchOp::Move {
                original, updated, ..
            } => (
                Some(original.as_str()),
                Some(updated.as_str()),
                format!("rename from {source}\nrename to {path}\n"),
            ),
        };
        let header = format!("diff --git a/{source} b/{path}\n{mode_header}");
        let old_path = before.map_or_else(|| "/dev/null".into(), |_| format!("a/{source}"));
        let new_path = after.map_or_else(|| "/dev/null".into(), |_| format!("b/{path}"));
        let remaining = crate::file_diff::MAX_DIFF_BYTES.saturating_sub(diff.len());
        let preview = crate::file_diff::bounded_diff(
            &old_path,
            &new_path,
            before,
            after,
            remaining.saturating_sub(header.len()),
        );
        additions += preview.additions;
        deletions += preview.deletions;
        if header.len() <= remaining {
            diff.push_str(&header);
            diff.push_str(&preview.diff);
        } else {
            diff_truncated = true;
        }
        diff_truncated |= preview.diff_truncated;
        files.push(AppliedFileChange {
            path: path.clone(),
            kind,
            from_path,
        });
        let mut push = |path: PathBuf,
                        original: Option<String>,
                        updated: Option<String>,
                        permissions,
                        identity|
         -> Result<(), ToolError> {
            let capability = patch_capability(&capabilities, &path)?.clone();
            changes.push((
                capability,
                SandboxFileChange {
                    path,
                    original: original.map(String::into_bytes),
                    identity,
                    updated: updated.map(String::into_bytes),
                    permissions,
                },
            ));
            Ok(())
        };
        match op {
            PreparedPatchOp::Add {
                absolute, content, ..
            } => push(absolute, None, Some(content), None, None),
            PreparedPatchOp::Delete {
                absolute,
                original,
                identity,
                permissions,
                ..
            } => push(
                absolute,
                Some(original),
                None,
                Some(permissions),
                Some(identity),
            ),
            PreparedPatchOp::Update {
                absolute,
                original,
                identity,
                updated,
                ..
            } => push(
                absolute,
                Some(original),
                Some(updated),
                None,
                Some(identity),
            ),
            PreparedPatchOp::Move {
                source,
                target,
                original,
                identity,
                updated,
                permissions,
                ..
            } => {
                if source == target {
                    push(source, Some(original), Some(updated), None, Some(identity))
                } else {
                    push(target, None, Some(updated), Some(permissions.clone()), None)?;
                    push(
                        source,
                        Some(original),
                        None,
                        Some(permissions),
                        Some(identity),
                    )
                }
            }
        }?;
    }
    let cancel = executor.cancellation_token();
    crate::atomic_file::with_bound_mutation_locks(&lock_paths, cancel, || {
        crate::fs_broker::commit_cancellable(changes, cancel)
    })?;
    Ok(PatchResult {
        execution: ApplyPatchExecution {
            operation_id: Uuid::new_v4().to_string(),
            files,
            diff,
            progress,
        },
        additions,
        deletions,
        diff_truncated,
    })
}

fn prepare_operations(
    executor: &ToolExecutor,
    ops: Vec<PatchOp>,
    labels: &BTreeMap<String, PathBuf>,
    capabilities: &BTreeMap<PathBuf, FileCapability>,
) -> Result<Vec<PreparedPatchOp>, ToolError> {
    let mut prepared = Vec::with_capacity(ops.len());
    let mut claimed_paths = BTreeMap::<PathBuf, String>::new();
    let mut transaction_bytes = 0_usize;

    let resolve = |path: &str| {
        labels
            .get(path)
            .cloned()
            .ok_or_else(|| ToolError::invalid_patch("patch path was not bound"))
    };
    let mut budget = MatchBudget::new(executor.cancellation_token());
    for op in ops {
        executor.ensure_not_cancelled()?;
        match op {
            PatchOp::Add { path, content } => {
                let absolute = resolve(path.as_str())?;
                claim_path(&mut claimed_paths, &absolute, path.as_str())?;
                if patch_capability(capabilities, &absolute)?
                    .open_regular()?
                    .is_some()
                {
                    return Err(ToolError::invalid_patch(format!(
                        "add file target already exists: {path}"
                    )));
                }
                add_transaction_bytes(&mut transaction_bytes, content.len())?;
                prepared.push(PreparedPatchOp::Add {
                    path,
                    absolute,
                    content,
                });
            }
            PatchOp::Delete { path } => {
                let absolute = resolve(path.as_str())?;
                claim_path(&mut claimed_paths, &absolute, path.as_str())?;
                let capability = patch_capability(capabilities, &absolute)?;
                let (original, permissions, identity) =
                    read_existing_patch_file(executor, capability, path.as_str())?;
                add_transaction_bytes(&mut transaction_bytes, original.len())?;
                prepared.push(PreparedPatchOp::Delete {
                    path,
                    absolute,
                    original,
                    identity,
                    permissions,
                });
            }
            PatchOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let source = resolve(path.as_str())?;
                claim_path(&mut claimed_paths, &source, path.as_str())?;
                let capability = patch_capability(capabilities, &source)?;
                let (original, permissions, identity) =
                    read_existing_patch_file(executor, capability, path.as_str())?;
                let updated = apply_hunks(path.as_str(), &original, &hunks, &mut budget)?;
                add_transaction_bytes(
                    &mut transaction_bytes,
                    original.len().saturating_add(updated.len()),
                )?;

                if let Some(target_path) = move_to {
                    let target = resolve(target_path.as_str())?;
                    if source != target {
                        claim_path(&mut claimed_paths, &target, target_path.as_str())?;
                        if patch_capability(capabilities, &target)?
                            .open_regular()?
                            .is_some()
                        {
                            return Err(ToolError::invalid_patch(format!(
                                "move target already exists: {target_path}"
                            )));
                        }
                    }
                    prepared.push(PreparedPatchOp::Move {
                        path,
                        target_path,
                        source,
                        target,
                        original,
                        identity,
                        updated,
                        permissions,
                    });
                } else {
                    prepared.push(PreparedPatchOp::Update {
                        path,
                        absolute: source,
                        original,
                        identity,
                        updated,
                    });
                }
            }
        }
    }
    Ok(prepared)
}

fn patch_capability<'a>(
    capabilities: &'a BTreeMap<PathBuf, FileCapability>,
    path: &Path,
) -> Result<&'a FileCapability, ToolError> {
    capabilities
        .get(path)
        .ok_or_else(|| ToolError::invalid_patch("patch target has no bound file capability"))
}

fn claim_path(
    claimed: &mut BTreeMap<PathBuf, String>,
    absolute: &Path,
    display: &str,
) -> Result<(), ToolError> {
    if let Some(previous) = claimed.insert(absolute.to_path_buf(), display.to_string()) {
        return Err(ToolError::invalid_patch(format!(
            "patch targets the same file more than once: '{previous}' and '{display}'"
        )));
    }
    Ok(())
}

fn read_existing_patch_file(
    executor: &ToolExecutor,
    capability: &FileCapability,
    display: &str,
) -> Result<(String, Permissions, FileIdentity), ToolError> {
    let snapshot =
        capability.snapshot(MAX_PATCH_FILE_BYTES as usize, executor.cancellation_token());
    executor.ensure_not_cancelled()?;
    let snapshot = snapshot?.ok_or_else(|| {
        ToolError::invalid_patch(format!("patch target does not exist: {display}"))
    })?;
    let text = String::from_utf8(snapshot.bytes).map_err(|_| {
        ToolError::invalid_patch(format!("patch target is not UTF-8 text: {display}"))
    })?;
    Ok((text, snapshot.permissions, snapshot.identity))
}

fn add_transaction_bytes(total: &mut usize, bytes: usize) -> Result<(), ToolError> {
    *total = total
        .checked_add(bytes)
        .ok_or_else(|| ToolError::invalid_patch("patch transaction byte accounting overflowed"))?;
    if *total > MAX_PATCH_TRANSACTION_BYTES {
        return Err(ToolError::invalid_patch(format!(
            "patch transaction exceeds the {} MiB aggregate text limit",
            MAX_PATCH_TRANSACTION_BYTES / 1024 / 1024
        )));
    }
    Ok(())
}

fn describe_applied_op(op: &PreparedPatchOp) -> String {
    match op {
        PreparedPatchOp::Add { path, .. } => format!("applied add {path}"),
        PreparedPatchOp::Delete { path, .. } => format!("applied delete {path}"),
        PreparedPatchOp::Update { path, .. } => format!("applied update {path}"),
        PreparedPatchOp::Move {
            path, target_path, ..
        } => format!("applied move {path} -> {target_path}"),
    }
}

#[cfg(test)]
mod patch_receipt_tests {
    use super::*;

    #[test]
    fn patch_counts_code_lines_with_double_signs_and_emits_one_receipt_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("content");
        fs::write(&target, "--old\n").unwrap();
        let executor = ToolExecutor::new(
            &root,
            crate::authorization::ExecutionPrincipal::new(
                crate::permission::PermissionPolicy::allow_all(),
                crate::permission::ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        );
        let patch = ApplyPatchToolInput {
            patch: "*** Begin Patch\n*** Update File: content\n@@\n---old\n+++new\n*** End Patch\n"
                .into(),
            folder: None,
        };
        let result = execute(&executor, &patch).unwrap();
        assert_eq!(result.additions, 1);
        assert_eq!(result.deletions, 1);
        assert!(result.execution.diff.contains("\n---old\n+++new\n"));
        assert_eq!(result.execution.progress, ["applied update content"]);
        assert_eq!(fs::read_to_string(target).unwrap(), "++new\n");
    }
}
