//! Git checkout ownership for delegated agents. Use libgit2 so provisioning
//! cannot run a repository's shell hooks or configured Git executables.
use super::*;
use agena_domain::{
    AccessKind, AgentWorktree, PathAccessModes, PathPermissionConfig, PathPermissionMode,
    PermissionConfig, PermissionDecision,
};
use agena_runtime_contracts::permission::{SandboxPathPattern, SandboxPermissionSnapshot};
use git2::{Repository, TreeWalkMode, TreeWalkResult, WorktreeAddOptions};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn config_error(error: impl std::fmt::Display) -> AppError {
    AppError::Config(format!("Agent worktree: {error}"))
}

pub(super) fn revision(value: Option<String>) -> Result<String, AppError> {
    let value = value.unwrap_or_else(|| "HEAD".into());
    if value.is_empty() || value.len() > 256 || value.contains(['\0', '\r', '\n']) {
        return Err(config_error("worktree_base must be a local Git revision"));
    }
    Ok(value)
}

fn open_checkout(path: &Path) -> Result<Repository, AppError> {
    let repository = Repository::open(path).map_err(config_error)?;
    if repository
        .workdir()
        .and_then(|root| root.canonicalize().ok())
        .as_deref()
        != Some(path)
    {
        return Err(config_error(
            "select the root of a Git checkout for worktree isolation",
        ));
    }
    Ok(repository)
}

fn permitted(snapshot: &SandboxPermissionSnapshot, kind: AccessKind, path: &Path) -> bool {
    matches!(
        snapshot.authorize_path_access(kind, path),
        PermissionDecision::Allow
    )
}

fn require_repository_access(
    repository: &Repository,
    snapshot: &SandboxPermissionSnapshot,
) -> Result<(), AppError> {
    let common = repository
        .commondir()
        .canonicalize()
        .map_err(config_error)?;
    for path in [common.join("worktrees"), common.join("refs/heads")] {
        if !permitted(snapshot, AccessKind::Write, &path) {
            return Err(config_error(format!(
                "creating a checkout requires Git metadata write access at {}",
                path.display()
            )));
        }
    }
    for path in [
        repository.path().join("HEAD"),
        common.join("objects"),
        common.join("refs"),
        common.join("packed-refs"),
    ] {
        if !permitted(snapshot, AccessKind::Read, &path) {
            return Err(config_error(format!(
                "creating a checkout requires Git metadata read access at {}",
                path.display()
            )));
        }
    }
    Ok(())
}

pub(super) fn prepare(
    source: &Path,
    revision: &str,
    snapshot: &SandboxPermissionSnapshot,
) -> Result<(AgentWorktree, PermissionConfig), AppError> {
    let source_path = source.canonicalize().map_err(config_error)?;
    if snapshot
        .workspace_root
        .canonicalize()
        .map_err(config_error)?
        != source_path
    {
        return Err(config_error(
            "the requested repository is outside the parent workspace",
        ));
    }
    let repository = open_checkout(&source_path)?;
    require_repository_access(&repository, snapshot)?;
    let commit = repository
        .revparse_single(revision)
        .and_then(|object| object.peel_to_commit())
        .map_err(config_error)?;
    // Object-database access alone cannot grant a copy of a forbidden tracked file.
    let mut denied = None;
    commit
        .tree()
        .map_err(config_error)?
        .walk(TreeWalkMode::PreOrder, |prefix, entry| {
            let Ok(name) = std::str::from_utf8(entry.name_bytes()) else {
                denied = Some("a tracked path has no UTF-8 permission identity".to_owned());
                return TreeWalkResult::Abort;
            };
            let path = source_path.join(prefix).join(name);
            if permitted(snapshot, AccessKind::Read, &path) {
                TreeWalkResult::Ok
            } else {
                denied = Some(format!(
                    "read permission is required for {}",
                    path.display()
                ));
                TreeWalkResult::Abort
            }
        })
        .map_err(|error| config_error(denied.clone().unwrap_or_else(|| error.to_string())))?;
    if let Some(denied) = denied {
        return Err(config_error(denied));
    }
    let policy = checkout_policy(snapshot, &source_path)?;
    let branch = format!("agena-agent-{}", uuid::Uuid::new_v4().simple());
    let path = managed_root(&source_path).join(&branch);
    Ok((
        AgentWorktree {
            path,
            source_path,
            branch,
            base_commit: commit.id().to_string(),
        },
        policy,
    ))
}

fn managed_root(source: &Path) -> PathBuf {
    agena_storage_layout::StorageLayout::current()
        .root()
        .join("agent-worktrees")
        .join(agena_storage_layout::workspace_key(source))
}

fn checkout_policy(
    snapshot: &SandboxPermissionSnapshot,
    source: &Path,
) -> Result<PermissionConfig, AppError> {
    let modes = |path: &Path| {
        PathAccessModes::from_mode(if !permitted(snapshot, AccessKind::Read, path) {
            PathPermissionMode::Deny
        } else if permitted(snapshot, AccessKind::Write, path) {
            PathPermissionMode::Readwrite
        } else {
            PathPermissionMode::Readonly
        })
    };
    let mut boundaries = BTreeSet::new();
    for pattern in snapshot
        .path_layers
        .iter()
        .flat_map(|policy| &policy.rules)
        .flat_map(|rule| &rule.patterns)
    {
        let (root, pattern) = match pattern {
            SandboxPathPattern::Absolute { pattern } => (Path::new(""), pattern.as_str()),
            SandboxPathPattern::Relative { root, pattern } => (root.as_path(), pattern.as_str()),
        };
        let literal = pattern.strip_suffix("/**").unwrap_or(pattern);
        let path = root.join(if literal == "**" { "." } else { literal });
        if let Ok(suffix) = path.strip_prefix(source)
            && !suffix.as_os_str().is_empty()
            && suffix != Path::new(".")
        {
            if suffix.to_string_lossy().contains(['*', '?']) {
                return Err(config_error(
                    "this path rule cannot be projected onto a separate checkout",
                ));
            }
            boundaries.insert(path);
        }
    }
    for rule in &snapshot.persisted_rules {
        if let agena_domain::PermissionAction::PathAccess { target_path, .. } = &rule.action {
            let path = PathBuf::from(target_path);
            if path != source && path.starts_with(source) {
                boundaries.insert(path);
            }
        }
    }
    let rules = boundaries
        .into_iter()
        .map(|path| {
            let suffix = path.strip_prefix(source).expect("workspace path");
            (
                format!(
                    "<workspace>/{}",
                    suffix.to_string_lossy().replace('\\', "/")
                ),
                modes(&path),
            )
        })
        .collect();
    Ok(PermissionConfig {
        path: Some(PathPermissionConfig {
            workspace: Some(modes(source)),
            external: Some(PathAccessModes::from_mode(PathPermissionMode::Readonly)),
            rules,
        }),
        ..Default::default()
    })
}

fn validate_owned(info: &AgentWorktree) -> Result<(), AppError> {
    if info.path != managed_root(&info.source_path).join(&info.branch)
        || info.path.file_name().and_then(|name| name.to_str()) != Some(&info.branch)
        || !info
            .branch
            .strip_prefix("agena-agent-")
            .is_some_and(|value| {
                value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
    {
        return Err(config_error("invalid managed checkout identity"));
    }
    Ok(())
}

pub(super) fn create(
    info: &AgentWorktree,
    snapshot: &SandboxPermissionSnapshot,
) -> Result<(), AppError> {
    validate_owned(info)?;
    let repository = open_checkout(&info.source_path)?;
    require_repository_access(&repository, snapshot)?;
    agena_storage_layout::secure_directory(&managed_root(&info.source_path))
        .map_err(config_error)?;
    let commit = repository
        .find_commit(git2::Oid::from_str(&info.base_commit).map_err(config_error)?)
        .map_err(config_error)?;
    let mut branch = repository
        .branch(&info.branch, &commit, false)
        .map_err(config_error)?;
    let mut options = WorktreeAddOptions::new();
    options.reference(Some(branch.get()));
    if let Err(error) = repository.worktree(&info.branch, &info.path, Some(&options)) {
        // Keep any checkout Git managed to publish. Otherwise retire the ref
        // reserved by this call without removing user files.
        if repository.find_worktree(&info.branch).is_err()
            && let Err(cleanup) = branch.delete()
        {
            tracing::warn!(%cleanup, branch = %info.branch, "worktree reservation could not be retired");
        }
        return Err(config_error(error));
    }
    verify(info)
}

fn verify(info: &AgentWorktree) -> Result<(), AppError> {
    validate_owned(info)?;
    let source = open_checkout(&info.source_path)?;
    let checkout = source.find_worktree(&info.branch).map_err(config_error)?;
    if checkout.path().canonicalize().ok().as_deref() != Some(info.path.as_path()) {
        return Err(config_error(format!(
            "the checkout moved or was removed: {}",
            info.path.display()
        )));
    }
    checkout.validate().map_err(config_error)?;
    let repository = open_checkout(&info.path)?;
    if repository.path().canonicalize().map_err(config_error)?
        != source
            .commondir()
            .join("worktrees")
            .join(&info.branch)
            .canonicalize()
            .map_err(config_error)?
    {
        return Err(config_error(
            "the managed checkout belongs to a different Git repository",
        ));
    }
    Ok(())
}

pub(super) async fn verify_async(info: AgentWorktree) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || verify(&info))
        .await
        .map_err(|error| AppError::internal_error(&error))?
}

pub(super) async fn followup_policy(
    info: AgentWorktree,
    snapshot: SandboxPermissionSnapshot,
) -> Result<PermissionConfig, AppError> {
    tokio::task::spawn_blocking(move || {
        if snapshot
            .workspace_root
            .canonicalize()
            .map_err(config_error)?
            != info.source_path
        {
            return Err(config_error(
                "the parent's checkout has changed since launch",
            ));
        }
        checkout_policy(&snapshot, &info.source_path)
    })
    .await
    .map_err(|error| AppError::internal_error(&error))?
}

pub(super) fn describe(
    info: &AgentWorktree,
    snapshot: &SandboxPermissionSnapshot,
) -> Result<String, AppError> {
    verify(info)?;
    let repository = open_checkout(&info.path)?;
    let head = repository
        .head()
        .and_then(|head| head.peel_to_commit())
        .map_err(config_error)?
        .id();
    let base = repository
        .find_commit(git2::Oid::from_str(&info.base_commit).map_err(config_error)?)
        .and_then(|commit| commit.tree())
        .map_err(config_error)?;
    let mut options = git2::DiffOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    let diff = repository
        .diff_tree_to_workdir_with_index(Some(&base), Some(&mut options))
        .map_err(config_error)?;
    let mut count = 0;
    let mut paths = Vec::new();
    for delta in diff.deltas() {
        if let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path())
            && permitted(snapshot, AccessKind::Read, &info.path.join(path))
        {
            count += 1;
            if paths.len() < 12 {
                let mut label = path.to_string_lossy().escape_debug().to_string();
                truncate(&mut label, 384);
                paths.push(label);
            }
        }
    }
    let mut summary = format!(
        "Git worktree {} on {}. Base {}, HEAD {}. {} changed paths.",
        info.path.display(),
        info.branch,
        info.base_commit,
        head,
        count
    );
    for path in paths {
        summary.push_str(&format!("\n- {path}"));
    }
    if count > 12 {
        summary.push_str(&format!("\n- {} additional paths", count - 12));
    }
    Ok(summary)
}

impl SessionManager {
    pub(super) async fn agent_worktree_permissions(
        &self,
        session: i64,
        executor: &ToolExecutor,
        context: &agena_runtime_session_core::SessionExecutionContext,
    ) -> Result<SandboxPermissionSnapshot, AppError> {
        let executor = executor.for_session_resource_context(context);
        let mut snapshot = self
            .sandbox_executor_for_session(&executor, session)
            .await
            .map_err(tool_error)?
            .sandbox_permission_snapshot();
        // Interactive grants are scoped to the original invocation or
        // resource. Project only restrictions into a newly allocated copy.
        snapshot
            .persisted_rules
            .retain(|rule| rule.mode == agena_domain::PermissionMode::Deny);
        Ok(snapshot)
    }

    pub(in crate::session::manager) async fn inspect_child_worktree_diff(
        &self,
        child: SessionId,
        member_name: String,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(child)
            .await
            .map_err(kernel_error)?;
        let worktree = configuration
            .agent
            .as_ref()
            .and_then(|agent| agent.assignment.worktree.clone())
            .ok_or_else(|| {
                AppError::Config(format!(
                    "teammate `{member_name}` does not have an active or retained worktree"
                ))
            })?;
        let worktree_path = worktree.path.to_string_lossy().into_owned();
        let diff = worktree_review_io(move || build_agent_worktree_diff(&worktree)).await?;
        Ok(agena_domain::agent_teams::AgentTeamWorktreeDiff {
            member_name,
            agent_id: child.get(),
            worktree_path,
            base_commit: diff.base_commit,
            files_changed: diff.files_changed,
            insertions: diff.insertions,
            deletions: diff.deletions,
            entries: diff.entries,
            diff: diff.diff,
            truncated: diff.truncated,
        })
    }

    pub(in crate::session::manager) async fn integrate_child_worktree(
        &self,
        lead: SessionId,
        child: SessionId,
        member_name: String,
        check_only: bool,
        cleanup_after: bool,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult, AppError> {
        let state = self.state_for_session(lead).await?;
        let context = self.execution_context_with_state(lead, &state).await?;
        let configuration = self
            .kernel()
            .reader
            .configuration(child)
            .await
            .map_err(kernel_error)?;
        let worktree = configuration
            .agent
            .as_ref()
            .and_then(|agent| agent.assignment.worktree.clone())
            .ok_or_else(|| {
                AppError::Config(format!(
                    "teammate `{member_name}` does not have an active or retained worktree"
                ))
            })?;
        let target_repo = worktree.source_path.clone();
        if !check_only {
            let executor = state.executor.for_session_resource_context(&context);
            self.authorize_session_scoped_checks(
                lead.get(),
                &executor,
                vec![
                    executor
                        .path_permission_check(AccessKind::Write, &target_repo.to_string_lossy()),
                ],
            )
            .await?;
        }
        let outcome =
            worktree_review_io(move || apply_agent_worktree_to_source(&worktree, check_only))
                .await?;
        let cleaned_up = if !check_only && cleanup_after {
            self.discard_child_worktree(child, true).await?;
            true
        } else {
            false
        };
        let message = if check_only {
            format!(
                "Conflict check passed for `{member_name}` ({} tracked, {} untracked).",
                outcome.tracked_files, outcome.untracked_files
            )
        } else if outcome.tracked_files == 0 && outcome.untracked_files == 0 {
            format!("No changes to integrate from `{member_name}`.")
        } else {
            format!(
                "Integrated changes from `{member_name}` ({} tracked, {} untracked){}.",
                outcome.tracked_files,
                outcome.untracked_files,
                if cleaned_up {
                    " and cleaned up worktree"
                } else {
                    ""
                }
            )
        };
        Ok(
            agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult {
                member_name,
                agent_id: child.get(),
                applied: !check_only && (outcome.tracked_files > 0 || outcome.untracked_files > 0),
                check_only,
                cleaned_up,
                tracked_files: outcome.tracked_files,
                untracked_files: outcome.untracked_files,
                message,
            },
        )
    }

    pub(in crate::session::manager) async fn discard_child_worktree(
        &self,
        child: SessionId,
        force: bool,
    ) -> Result<(), AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(child)
            .await
            .map_err(kernel_error)?;
        let Some(worktree) = configuration
            .agent
            .as_ref()
            .and_then(|agent| agent.assignment.worktree.clone())
        else {
            return Ok(());
        };
        worktree_review_io(move || remove_agent_worktree(&worktree, force)).await?;
        Ok(())
    }
}

pub(in crate::session::manager) async fn active_agent_worktree_path(
    cfg: &SessionConfiguration,
) -> Option<String> {
    let worktree = cfg.agent.as_ref()?.assignment.worktree.as_ref()?;
    let path = worktree.path.clone();
    let exists = tokio::task::spawn_blocking(move || path.is_dir())
        .await
        .unwrap_or(false);
    exists.then(|| worktree.path.to_string_lossy().into_owned())
}

const MAX_WORKTREE_DIFF_BYTES: usize = 256 * 1024;

struct RawWorktreeDiff {
    base_commit: Option<String>,
    files_changed: usize,
    insertions: usize,
    deletions: usize,
    entries: Vec<agena_domain::agent_teams::AgentTeamWorktreeStatusEntry>,
    diff: String,
    truncated: bool,
}

struct RawWorktreeApplyOutcome {
    tracked_files: usize,
    untracked_files: usize,
}

async fn worktree_review_io<T, F>(task: F) -> Result<T, AppError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| AppError::internal_error(&error))?
}

fn worktree_git_cmd(dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn is_safe_worktree_rel_path(path: &Path) -> bool {
    let mut non_empty = false;
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => {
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

fn collect_untracked_worktree_files(checkout: &Path) -> Result<Vec<PathBuf>, AppError> {
    let output = worktree_git_cmd(checkout)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git ls-files failed: {error}")))?;
    if !output.status.success() {
        return Err(config_error(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let mut files = Vec::new();
    for raw in output.stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel_str = String::from_utf8_lossy(raw);
        let rel = PathBuf::from(rel_str.as_ref());
        if !is_safe_worktree_rel_path(&rel) {
            continue;
        }
        files.push(rel);
    }
    Ok(files)
}

fn build_agent_worktree_diff(worktree: &AgentWorktree) -> Result<RawWorktreeDiff, AppError> {
    verify(worktree)?;
    let checkout = worktree.path.as_path();
    let base_ref = worktree.base_commit.as_str();

    let name_status = worktree_git_cmd(checkout)
        .args(["diff", "--name-status", "--no-renames", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git diff --name-status failed: {error}")))?;
    if !name_status.status.success() {
        return Err(config_error(format!(
            "git diff --name-status failed: {}",
            String::from_utf8_lossy(&name_status.stderr).trim()
        )));
    }
    let mut entries = Vec::new();
    for line in String::from_utf8_lossy(&name_status.stdout).lines() {
        let mut parts = line.split('\t');
        let (Some(code), Some(path)) = (parts.next(), parts.next()) else {
            continue;
        };
        let status = match code.chars().next() {
            Some('A') => "added",
            Some('D') => "deleted",
            Some('R') => "renamed",
            _ => "modified",
        };
        entries.push(agena_domain::agent_teams::AgentTeamWorktreeStatusEntry {
            path: path.to_owned(),
            status: status.to_owned(),
        });
    }

    let numstat = worktree_git_cmd(checkout)
        .args(["diff", "--numstat", "--no-renames", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git diff --numstat failed: {error}")))?;
    let mut insertions = 0usize;
    let mut deletions = 0usize;
    if numstat.status.success() {
        for line in String::from_utf8_lossy(&numstat.stdout).lines() {
            let mut parts = line.split('\t');
            let (Some(add), Some(del), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if let Ok(n) = add.parse::<usize>() {
                insertions += n;
            }
            if let Ok(n) = del.parse::<usize>() {
                deletions += n;
            }
        }
    }

    let tracked_diff = worktree_git_cmd(checkout)
        .args(["diff", "--no-ext-diff", "--no-color", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git diff failed: {error}")))?;
    if !tracked_diff.status.success() {
        return Err(config_error(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&tracked_diff.stderr).trim()
        )));
    }
    let tracked_diff = String::from_utf8_lossy(&tracked_diff.stdout);
    let prefix = agena_domain::text::truncate_utf8_prefix(&tracked_diff, MAX_WORKTREE_DIFF_BYTES);
    let mut combined = prefix.text.to_owned();
    let mut truncated = prefix.truncated;

    let untracked = collect_untracked_worktree_files(checkout)?;
    for rel in &untracked {
        let rel_display = rel.to_string_lossy().into_owned();
        entries.push(agena_domain::agent_teams::AgentTeamWorktreeStatusEntry {
            path: rel_display.clone(),
            status: "untracked".into(),
        });
        let full = checkout.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&full)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            let line_count = text.lines().count();
            insertions += line_count;
            if !truncated {
                truncated = !append_untracked_patch(&mut combined, &rel_display, text, line_count);
            }
        }
    }

    let files_changed = entries.len();
    Ok(RawWorktreeDiff {
        base_commit: Some(worktree.base_commit.clone()),
        files_changed,
        insertions,
        deletions,
        entries,
        diff: combined,
        truncated,
    })
}

fn append_untracked_patch(diff: &mut String, path: &str, text: &str, line_count: usize) -> bool {
    let separator = if diff.is_empty() || diff.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let header = format!(
        "{separator}diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{line_count} @@\n"
    );
    let chunks =
        std::iter::once(header.as_str()).chain(text.lines().flat_map(|line| ["+", line, "\n"]));
    for chunk in chunks {
        let prefix =
            agena_domain::text::truncate_utf8_prefix(chunk, MAX_WORKTREE_DIFF_BYTES - diff.len());
        diff.push_str(prefix.text);
        if prefix.truncated {
            return false;
        }
    }
    true
}

fn apply_agent_worktree_to_source(
    worktree: &AgentWorktree,
    check_only: bool,
) -> Result<RawWorktreeApplyOutcome, AppError> {
    use std::io::Write as _;

    verify(worktree)?;
    let checkout = worktree.path.as_path();
    let target_repo = worktree.source_path.as_path();
    let base_ref = worktree.base_commit.as_str();
    if !target_repo.is_dir() {
        return Err(config_error(format!(
            "target repository {} is unavailable",
            target_repo.display()
        )));
    }

    let tracked_names = worktree_git_cmd(checkout)
        .args(["diff", "--name-only", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git diff --name-only failed: {error}")))?;
    if !tracked_names.status.success() {
        return Err(config_error(format!(
            "git diff --name-only failed: {}",
            String::from_utf8_lossy(&tracked_names.stderr).trim()
        )));
    }
    let tracked_files = String::from_utf8_lossy(&tracked_names.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();

    let patch_out = worktree_git_cmd(checkout)
        .args(["diff", "--no-ext-diff", "--binary", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| config_error(format!("git diff --binary failed: {error}")))?;
    if !patch_out.status.success() {
        return Err(config_error(format!(
            "git diff --binary failed: {}",
            String::from_utf8_lossy(&patch_out.stderr).trim()
        )));
    }
    let patch_bytes = patch_out.stdout;

    let untracked = collect_untracked_worktree_files(checkout)?;
    let mut untracked_payloads: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(untracked.len());
    for rel in &untracked {
        let src = checkout.join(rel);
        let meta = std::fs::symlink_metadata(&src).map_err(|error| {
            config_error(format!(
                "cannot stat untracked file {}: {error}",
                rel.display()
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(config_error(format!(
                "refusing to integrate symlink `{}` from worktree",
                rel.display()
            )));
        }
        if !meta.file_type().is_file() {
            continue;
        }
        let bytes = std::fs::read(&src).map_err(|error| {
            config_error(format!(
                "cannot read untracked file {}: {error}",
                rel.display()
            ))
        })?;
        let dst = target_repo.join(rel);
        if let Ok(dst_meta) = std::fs::symlink_metadata(&dst) {
            if dst_meta.file_type().is_symlink() {
                return Err(config_error(format!(
                    "target path `{}` in workspace is a symlink; refusing overwrite",
                    rel.display()
                )));
            }
            if dst_meta.is_dir() {
                return Err(config_error(format!(
                    "target path `{}` already exists as a directory in workspace",
                    rel.display()
                )));
            }
            if let Ok(existing) = std::fs::read(&dst)
                && existing != bytes
            {
                return Err(config_error(format!(
                    "untracked file `{}` already exists in workspace with different contents",
                    rel.display()
                )));
            }
        }
        untracked_payloads.push((rel.clone(), bytes));
    }

    // Dry-run patch check first so conflicts never leave half-applied state.
    if !patch_bytes.is_empty() {
        let mut child = worktree_git_cmd(target_repo)
            .args(["apply", "--check", "--whitespace=nowarn"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| config_error(format!("git apply --check failed to spawn: {error}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&patch_bytes).map_err(|error| {
                config_error(format!(
                    "writing patch to git apply --check failed: {error}"
                ))
            })?;
        }
        let check = child
            .wait_with_output()
            .map_err(|error| config_error(format!("git apply --check failed: {error}")))?;
        if !check.status.success() {
            return Err(config_error(format!(
                "patch conflict while checking worktree integration: {}",
                String::from_utf8_lossy(&check.stderr).trim()
            )));
        }
    }

    if !check_only {
        if !patch_bytes.is_empty() {
            let mut child = worktree_git_cmd(target_repo)
                .args(["apply", "--whitespace=nowarn"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| config_error(format!("git apply failed to spawn: {error}")))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&patch_bytes).map_err(|error| {
                    config_error(format!("writing patch to git apply failed: {error}"))
                })?;
            }
            let apply = child
                .wait_with_output()
                .map_err(|error| config_error(format!("git apply failed: {error}")))?;
            if !apply.status.success() {
                return Err(config_error(format!(
                    "git apply failed: {}",
                    String::from_utf8_lossy(&apply.stderr).trim()
                )));
            }
        }
        for (rel, bytes) in &untracked_payloads {
            let dst = target_repo.join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    config_error(format!(
                        "cannot create parent dir for {}: {error}",
                        rel.display()
                    ))
                })?;
            }
            std::fs::write(&dst, bytes).map_err(|error| {
                config_error(format!("cannot write {}: {error}", rel.display()))
            })?;
        }
    }

    Ok(RawWorktreeApplyOutcome {
        tracked_files,
        untracked_files: untracked_payloads.len(),
    })
}

fn remove_agent_worktree(worktree: &AgentWorktree, force: bool) -> Result<(), AppError> {
    validate_owned(worktree)?;
    if worktree.path.exists() {
        if !force && verify(worktree).is_ok() {
            let diff = build_agent_worktree_diff(worktree)?;
            let repository = open_checkout(&worktree.path)?;
            let head_oid = repository
                .head()
                .and_then(|head| head.peel_to_commit())
                .map(|commit| commit.id().to_string())
                .ok();
            let has_commits = head_oid
                .as_deref()
                .is_some_and(|oid| oid != worktree.base_commit);
            if diff.files_changed > 0 || has_commits {
                return Err(config_error(
                    "worktree has uncommitted changes or commits; pass force=true to discard",
                ));
            }
        }
        std::fs::remove_dir_all(&worktree.path).map_err(config_error)?;
    }
    if let Ok(source) = open_checkout(&worktree.source_path) {
        if let Ok(wt) = source.find_worktree(&worktree.branch) {
            let mut opts = git2::WorktreePruneOptions::new();
            opts.valid(true).working_tree(true);
            let _ = wt.prune(Some(&mut opts));
        }
        if let Ok(mut branch) = source.find_branch(&worktree.branch, git2::BranchType::Local) {
            let _ = branch.delete();
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use agena_runtime_contracts::{
        authorization::ExecutionPrincipal,
        permission::{PermissionPolicy, ToolPermissionPolicy},
    };

    #[test]
    fn an_untracked_patch_after_an_exact_fit_is_reported_as_omitted() {
        let mut first_patch = String::new();
        assert!(append_untracked_patch(
            &mut first_patch,
            "first",
            "test\n",
            1
        ));
        let mut diff = format!(
            "{}\n",
            "x".repeat(MAX_WORKTREE_DIFF_BYTES - first_patch.len() - 1)
        );
        assert!(append_untracked_patch(&mut diff, "first", "test\n", 1));
        assert_eq!(diff.len(), MAX_WORKTREE_DIFF_BYTES);
        assert!(diff.ends_with(&first_patch));
        assert!(!append_untracked_patch(
            &mut diff,
            "second",
            "remaining\n",
            1
        ));
        assert_eq!(diff.len(), MAX_WORKTREE_DIFF_BYTES);
        assert!(diff.ends_with(&first_patch));
    }

    #[test]
    fn worktree_permissions_keep_source_restrictions_at_the_new_root() {
        let source = Path::new("/source-project");
        let checkout = Path::new("/agent-checkout");
        let permissions = serde_json::from_value(serde_json::json!({
            "path": {"rules": {
                "/source-project/restricted.txt": "readonly",
                "<workspace>/private": "deny"
            }}
        }))
        .unwrap();
        let base = ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        );
        let snapshot = base
            .clone()
            .try_apply_permission_config(&permissions)
            .unwrap()
            .sandbox_permission_snapshot(source);
        let projection = checkout_policy(&snapshot, source).unwrap();
        let scoped = base
            .try_apply_permission_ceiling(&projection)
            .unwrap()
            .sandbox_permission_snapshot(checkout);
        assert!(permitted(
            &scoped,
            AccessKind::Write,
            &checkout.join("ordinary.txt")
        ));
        assert!(!permitted(
            &scoped,
            AccessKind::Write,
            &checkout.join("restricted.txt")
        ));
        assert!(!permitted(
            &scoped,
            AccessKind::Read,
            &checkout.join("private/child.txt")
        ));
        assert!(!permitted(
            &scoped,
            AccessKind::Write,
            &source.join("ordinary.txt")
        ));
    }
}
