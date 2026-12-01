//! Zero-pollution Git shadow workspace checkpoints captured automatically before
//! project user turns, enabling synchronized transcript + file rollback on rewind.

use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

use agena_domain::{
    AccessKind,
    session_checkpoints::{
        MAX_CHECKPOINT_DIFF_BYTES, MAX_SESSION_CHECKPOINTS, SessionCheckpointDiffResponse,
        SessionCheckpointListResponse, SessionCheckpointSummary,
    },
};
use serde::{Deserialize, Serialize};

use super::*;

const CHECKPOINT_STATE_KEY_PREFIX: &str = "session-checkpoints/";
static CHECKPOINT_IO: agena_async::BlockingPool = agena_async::BlockingPool::new(4);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCheckpoint {
    entry_id: i64,
    tree_oid: String,
    created_at_ms: i64,
    workspace_root: String,
    repo_root: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredSessionCheckpoints {
    version: u32,
    #[serde(default)]
    entries: Vec<StoredCheckpoint>,
}

struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl SessionManager {
    fn checkpoint_state_key(session: SessionId) -> String {
        format!("{CHECKPOINT_STATE_KEY_PREFIX}{}", session.get())
    }

    async fn load_session_checkpoints(
        &self,
        session: SessionId,
    ) -> Result<StoredSessionCheckpoints, AppError> {
        let key = Self::checkpoint_state_key(session);
        let raw = self
            .kernel_runtime
            .instance_state
            .get_payload(&key)
            .await
            .map_err(|error| AppError::Internal(format!("could not read checkpoints: {error}")))?;
        let Some(raw) = raw else {
            return Ok(StoredSessionCheckpoints {
                version: 1,
                entries: Vec::new(),
            });
        };
        serde_json::from_str(&raw)
            .map_err(|error| AppError::Internal(format!("corrupt checkpoint state: {error}")))
    }

    async fn save_session_checkpoints(
        &self,
        session: SessionId,
        state: &StoredSessionCheckpoints,
    ) -> Result<(), AppError> {
        let key = Self::checkpoint_state_key(session);
        let payload = serde_json::to_string(state).map_err(|error| {
            AppError::Internal(format!("could not encode checkpoints: {error}"))
        })?;
        self.kernel_runtime
            .instance_state
            .set_payload(&key, payload)
            .await
            .map_err(|error| AppError::Internal(format!("could not persist checkpoints: {error}")))
    }

    async fn resolve_checkpoint_workspace(
        &self,
        session: SessionId,
    ) -> Result<Option<PathBuf>, AppError> {
        let cfg = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        if cfg.relation_kind.is_subagent() || cfg.channel_authority.is_some() {
            return Ok(None);
        }
        if let Some(root) = cfg.effective_workspace_root.clone() {
            return Ok(Some(root));
        }
        let metadata = self
            .kernel()
            .reader
            .metadata(session)
            .await
            .map_err(kernel_error)?;
        let Some(workspace_id) = metadata.workspace_id else {
            return Ok(None);
        };
        let path = self
            .kernel_runtime
            .workspaces
            .path_by_id(workspace_id)
            .await
            .map_err(|error| AppError::Internal(format!("workspace lookup failed: {error}")))?;
        Ok(path.map(PathBuf::from))
    }

    async fn lock_checkpoint(&self, session: SessionId) -> tokio::sync::OwnedMutexGuard<()> {
        let mutex = {
            let mut guard = self
                .checkpoint_locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .entry(session)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        mutex.lock_owned().await
    }

    /// Best-effort shadow workspace capture immediately before a project user turn executes.
    pub(super) async fn capture_turn_checkpoint(&self, session: SessionId, entry_id: EntryId) {
        let workspace = match self.resolve_checkpoint_workspace(session).await {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(session = session.get(), %error, "skipping checkpoint workspace lookup");
                return;
            }
        };
        let workspace_str = workspace.to_string_lossy().into_owned();
        let captured = checkpoint_io(move || {
            let Some(repo_root) = discover_git_toplevel(&workspace)? else {
                return Ok(None);
            };
            let tree_oid = capture_shadow_tree(&repo_root)?;
            Ok(Some((repo_root, tree_oid)))
        })
        .await;
        let (repo_root, tree_oid) = match captured {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(session = session.get(), %error, "could not capture workspace checkpoint");
                return;
            }
        };
        let _guard = self.lock_checkpoint(session).await;
        let mut stored = match self.load_session_checkpoints(session).await {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(session = session.get(), %error, "could not load existing checkpoints");
                return;
            }
        };
        stored.version = 1;
        stored
            .entries
            .retain(|item| item.entry_id != entry_id.get());
        stored.entries.push(StoredCheckpoint {
            entry_id: entry_id.get(),
            tree_oid,
            created_at_ms: Utc::now().timestamp_millis(),
            workspace_root: workspace_str,
            repo_root: repo_root.to_string_lossy().into_owned(),
        });
        if stored.entries.len() > MAX_SESSION_CHECKPOINTS {
            let drop_count = stored.entries.len() - MAX_SESSION_CHECKPOINTS;
            stored.entries.drain(0..drop_count);
        }
        if let Err(error) = self.save_session_checkpoints(session, &stored).await {
            tracing::warn!(session = session.get(), %error, "could not save workspace checkpoint");
        }
    }

    pub fn list_session_checkpoints(
        &self,
        session_id_raw: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<SessionCheckpointListResponse, AppError>> {
        Box::pin(self.list_session_checkpoints_boxed(session_id_raw))
    }

    async fn list_session_checkpoints_boxed(
        &self,
        session_id_raw: i64,
    ) -> Result<SessionCheckpointListResponse, AppError> {
        let session = session_id(session_id_raw)?;
        let stored = self.load_session_checkpoints(session).await?;
        let checkpoints = stored
            .entries
            .into_iter()
            .map(|entry| SessionCheckpointSummary {
                entry_id: entry.entry_id,
                tree_oid: entry.tree_oid,
                created_at_ms: entry.created_at_ms,
                workspace_root: entry.workspace_root,
            })
            .collect();
        Ok(SessionCheckpointListResponse { checkpoints })
    }

    pub fn session_checkpoint_diff(
        &self,
        session_id_raw: i64,
        target_entry_id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<SessionCheckpointDiffResponse, AppError>> {
        Box::pin(self.session_checkpoint_diff_boxed(session_id_raw, target_entry_id))
    }

    async fn session_checkpoint_diff_boxed(
        &self,
        session_id_raw: i64,
        target_entry_id: i64,
    ) -> Result<SessionCheckpointDiffResponse, AppError> {
        let session = session_id(session_id_raw)?;
        let stored = self.load_session_checkpoints(session).await?;
        let checkpoint = stored
            .entries
            .into_iter()
            .find(|item| item.entry_id == target_entry_id)
            .ok_or_else(|| {
                AppError::Config(format!(
                    "no workspace checkpoint recorded for message {target_entry_id}"
                ))
            })?;
        let repo_root = PathBuf::from(&checkpoint.repo_root);
        let tree_oid = checkpoint.tree_oid.clone();
        let (files_changed, insertions, deletions, diff, truncated) =
            checkpoint_io(move || compute_checkpoint_diff(&repo_root, &tree_oid)).await?;
        Ok(SessionCheckpointDiffResponse {
            entry_id: checkpoint.entry_id,
            tree_oid: checkpoint.tree_oid,
            files_changed,
            insertions,
            deletions,
            diff,
            truncated,
        })
    }

    /// Synchronize workspace files back to the shadow Git tree recorded before `target_entry_id`.
    pub(super) async fn restore_session_checkpoint(
        &self,
        session: SessionId,
        target_entry_id: i64,
    ) -> Result<(), AppError> {
        let state = self.state_for_session(session).await?;
        let context = self.execution_context_with_state(session, &state).await?;
        let stored = self.load_session_checkpoints(session).await?;
        let checkpoint = stored
            .entries
            .into_iter()
            .find(|item| item.entry_id == target_entry_id)
            .ok_or_else(|| {
                AppError::Config(format!(
                    "no workspace file checkpoint found for message {target_entry_id}"
                ))
            })?;
        let executor = state.executor.for_session_resource_context(&context);
        self.authorize_session_scoped_checks(
            session.get(),
            &executor,
            vec![
                executor.path_permission_check(AccessKind::Write, &checkpoint.workspace_root),
                executor.path_permission_check(AccessKind::Write, &checkpoint.repo_root),
            ],
        )
        .await?;

        let repo_root = PathBuf::from(&checkpoint.repo_root);
        let tree_oid = checkpoint.tree_oid.clone();
        let safety_oid = checkpoint_io(move || restore_shadow_tree(&repo_root, &tree_oid)).await?;
        tracing::info!(
            session = session.get(),
            entry_id = target_entry_id,
            restored_tree = %checkpoint.tree_oid,
            safety_pre_rewind_tree = %safety_oid,
            "restored workspace files from session checkpoint"
        );
        Ok(())
    }
}

async fn checkpoint_io<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, AppError> {
    CHECKPOINT_IO
        .run(work)
        .await
        .map_err(|_| AppError::Internal("checkpoint worker stopped".into()))?
        .map_err(AppError::Config)
}

fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

fn discover_git_toplevel(workspace: &Path) -> Result<Option<PathBuf>, String> {
    if !workspace.is_dir() {
        return Ok(None);
    }
    let output = git_cmd(workspace)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| format!("git rev-parse failed: {error}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(raw)))
}

fn temp_index_path() -> TempIndexGuard {
    TempIndexGuard(
        std::env::temp_dir().join(format!("agena-ckpt-idx-{}", uuid::Uuid::new_v4().simple())),
    )
}

fn capture_shadow_tree(repo_root: &Path) -> Result<String, String> {
    let idx = temp_index_path();
    let add = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &idx.0)
        .args(["add", "-A", "--", "."])
        .output()
        .map_err(|error| format!("git add failed: {error}"))?;
    if !add.status.success() {
        return Err(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let write = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &idx.0)
        .arg("write-tree")
        .output()
        .map_err(|error| format!("git write-tree failed: {error}"))?;
    if !write.status.success() {
        return Err(format!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&write.stderr).trim()
        ));
    }
    let oid = String::from_utf8_lossy(&write.stdout).trim().to_owned();
    if oid.len() < 40 {
        return Err(format!("unexpected git write-tree OID: {oid:?}"));
    }
    Ok(oid)
}

fn compute_checkpoint_diff(
    repo_root: &Path,
    checkpoint_tree: &str,
) -> Result<(usize, usize, usize, String, bool), String> {
    let current_tree = capture_shadow_tree(repo_root)?;
    let numstat = git_cmd(repo_root)
        .args([
            "diff-tree",
            "-r",
            "--numstat",
            "--no-renames",
            checkpoint_tree,
            &current_tree,
        ])
        .output()
        .map_err(|error| format!("git diff-tree --numstat failed: {error}"))?;
    if !numstat.status.success() {
        return Err(format!(
            "git diff-tree failed: {}",
            String::from_utf8_lossy(&numstat.stderr).trim()
        ));
    }
    let mut files_changed = 0usize;
    let mut insertions = 0usize;
    let mut deletions = 0usize;
    for line in String::from_utf8_lossy(&numstat.stdout).lines() {
        let mut parts = line.split('\t');
        let (Some(add), Some(del), Some(_path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        files_changed += 1;
        if let Ok(n) = add.parse::<usize>() {
            insertions += n;
        }
        if let Ok(n) = del.parse::<usize>() {
            deletions += n;
        }
    }

    let diff_out = git_cmd(repo_root)
        .args([
            "diff-tree",
            "-p",
            "--no-ext-diff",
            "--no-color",
            checkpoint_tree,
            &current_tree,
        ])
        .output()
        .map_err(|error| format!("git diff-tree -p failed: {error}"))?;
    if !diff_out.status.success() {
        return Err(format!(
            "git diff-tree -p failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        ));
    }
    let (diff, truncated) = truncate_utf8_bytes(&diff_out.stdout, MAX_CHECKPOINT_DIFF_BYTES);
    Ok((files_changed, insertions, deletions, diff, truncated))
}

fn restore_shadow_tree(repo_root: &Path, checkpoint_tree: &str) -> Result<String, String> {
    // Capture a safety snapshot before mutating any workspace file.
    let safety_tree = capture_shadow_tree(repo_root)?;
    if safety_tree == checkpoint_tree {
        return Ok(safety_tree);
    }

    // Remove files introduced after the checkpoint (present in safety_tree, absent in checkpoint_tree).
    let added_out = git_cmd(repo_root)
        .args([
            "diff-tree",
            "-r",
            "--name-only",
            "--diff-filter=A",
            "-z",
            checkpoint_tree,
            &safety_tree,
        ])
        .output()
        .map_err(|error| format!("git diff-tree added files failed: {error}"))?;
    if !added_out.status.success() {
        return Err(format!(
            "git diff-tree added files failed: {}",
            String::from_utf8_lossy(&added_out.stderr).trim()
        ));
    }
    let mut parent_dirs = BTreeSet::new();
    for raw_rel in added_out.stdout.split(|b| *b == 0) {
        if raw_rel.is_empty() {
            continue;
        }
        let rel_str = String::from_utf8_lossy(raw_rel);
        let rel = Path::new(rel_str.as_ref());
        if !is_safe_relative_repo_path(rel) {
            continue;
        }
        let target = repo_root.join(rel);
        if target.exists() || target.symlink_metadata().is_ok() {
            let _ = fs::remove_file(&target);
            if let Some(parent) = target.parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
    }
    // Prune empty directories created solely for removed post-checkpoint files.
    for dir in parent_dirs.into_iter().rev() {
        let mut cursor = dir.as_path();
        while cursor != repo_root && cursor.starts_with(repo_root) {
            if fs::remove_dir(cursor).is_err() {
                break;
            }
            let Some(next) = cursor.parent() else {
                break;
            };
            cursor = next;
        }
    }

    // Restore every file from checkpoint_tree into the working tree via a temp index,
    // leaving the user's real `.git/index` and `HEAD` completely untouched.
    let idx = temp_index_path();
    let read = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &idx.0)
        .args(["read-tree", checkpoint_tree])
        .output()
        .map_err(|error| format!("git read-tree failed: {error}"))?;
    if !read.status.success() {
        return Err(format!(
            "git read-tree failed: {}",
            String::from_utf8_lossy(&read.stderr).trim()
        ));
    }
    let checkout = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &idx.0)
        .args(["checkout-index", "-a", "-f"])
        .output()
        .map_err(|error| format!("git checkout-index failed: {error}"))?;
    if !checkout.status.success() {
        return Err(format!(
            "git checkout-index failed: {}",
            String::from_utf8_lossy(&checkout.stderr).trim()
        ));
    }
    Ok(safety_tree)
}

fn is_safe_relative_repo_path(path: &Path) -> bool {
    let mut non_empty = false;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part == ".git" {
                    return false;
                }
                non_empty = true;
            }
            _ => return false,
        }
    }
    non_empty
}

fn truncate_utf8_bytes(bytes: &[u8], limit: usize) -> (String, bool) {
    if bytes.len() <= limit {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let mut end = limit;
    while end > 0 && std::str::from_utf8(&bytes[..end]).is_err() {
        end -= 1;
    }
    let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    (text, true)
}
