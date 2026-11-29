//! Isolated checkouts owned by a session, independent of the package format.
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use agena_domain::{AccessKind, SessionWorktreeCleanupPolicy, SessionWorktreeRequest};
use agena_plugin_host::sdk::{WorktreeHookInput, WorktreeHookOutput, WorktreeOperation};
use agena_storage_layout::{StorageLayout, secure_directory};

use super::*;

mod includes;

static WORKTREE_IO: agena_async::BlockingPool = agena_async::BlockingPool::new(4);

impl SessionManager {
    pub(super) async fn provision_worktree(
        &self,
        child: SessionId,
        state: &ExecutionState,
        request: SessionWorktreeRequest,
    ) -> Result<(), AppError> {
        let context = self.execution_context_with_state(child, state).await?;
        // The channel authority determines its workspace independently. Do
        // not rebase one of those grants onto another directory.
        let source = context
            .effective_workspace_root
            .as_ref()
            .filter(|_| context.channel_authority.is_none())
            .cloned()
            .ok_or_else(|| {
                AppError::Config("worktree isolation requires a project session".into())
            })?;
        let source = worktree_io(move || canonical_directory(&source)).await?;
        let executor = state.executor.for_session_resource_context(&context);
        self.authorize_session_scoped_checks(
            child.get(),
            &executor,
            vec![executor.path_permission_check(AccessKind::Read, &source.to_string_lossy())],
        )
        .await?;

        let name = resolve_worktree_name(request.name.as_deref())?;
        let cleanup_policy = request.cleanup_policy;
        let refresh_remote = request.refresh_remote;
        let reply = state
            .executor
            .plugin_manager()
            .dispatch_worktree_hook(
                WorktreeHookInput {
                    session_id: child.get(),
                    cwd: source.clone(),
                    operation: WorktreeOperation::Create { name: name.clone() },
                },
                |plugin| executor.plugin_is_enabled(plugin),
            )
            .await
            .map_err(worktree_error)?;
        let worktree = match reply {
            Some(WorktreeHookOutput::Created { path }) => {
                let hook_source = source.clone();
                let path = worktree_io(move || resolve_hook_checkout(&hook_source, &path)).await?;
                let raw = path.to_string_lossy();
                self.authorize_session_scoped_checks(
                    child.get(),
                    &executor,
                    vec![
                        executor.path_permission_check(AccessKind::Read, &raw),
                        executor.path_permission_check(AccessKind::Write, &raw),
                    ],
                )
                .await?;
                SessionWorktree {
                    source,
                    path,
                    provider: SessionWorktreeProvider::Hook,
                    cleanup_policy,
                }
            }
            None => {
                let discovery = source.clone();
                let repository = worktree_io(move || discover_git_root(&discovery)).await?;
                if repository != source {
                    self.authorize_session_scoped_checks(
                        child.get(),
                        &executor,
                        vec![executor.path_permission_check(
                            AccessKind::Read,
                            &repository.to_string_lossy(),
                        )],
                    )
                    .await?;
                }
                let included = self
                    .select_worktree_files(child, &executor, &repository)
                    .await?;
                worktree_io(move || {
                    create_git_worktree(
                        source,
                        repository,
                        name,
                        included,
                        refresh_remote,
                        cleanup_policy,
                    )
                })
                .await?
            }
            Some(WorktreeHookOutput::Removed) => unreachable!("validated hook operation"),
        };

        let command = RequestId::new();
        let change = SessionConfigurationChange {
            effective_workspace_root: Some(Some(worktree.path.clone())),
            worktree: Some(SessionWorktreeChange::Attach(worktree.clone())),
            ..Default::default()
        };
        if let Err(error) = persist(|| {
            self.kernel()
                .sessions
                .configure(command, child, change.clone())
        })
        .await
        {
            // A hook can return a directory already owned by another session.
            // Only a native checkout with our own new Git ref can be cleaned
            // here. Hook-owned checkouts are removed once ownership commits.
            let path = worktree.path.clone();
            if matches!(worktree.provider, SessionWorktreeProvider::Git { .. })
                && let Err(cleanup) = worktree_io(move || remove_git_worktree(&worktree)).await
            {
                tracing::warn!(%cleanup, "could not remove an unattached worktree");
            }
            return Err(AppError::Config(format!(
                "Could not attach worktree {} to session {}: {}",
                path.display(),
                child.get(),
                kernel_error(error),
            )));
        }
        Ok(())
    }

    async fn select_worktree_files(
        &self,
        session: SessionId,
        executor: &ToolExecutor,
        repository: &Path,
    ) -> Result<Vec<PathBuf>, AppError> {
        let manifest = repository.join(includes::MANIFEST_NAME);
        let candidate = manifest.clone();
        if !worktree_io(move || includes::is_regular_file(&candidate)).await? {
            return Ok(Vec::new());
        }
        self.authorize_session_scoped_checks(
            session.get(),
            executor,
            vec![executor.path_permission_check(AccessKind::Read, &manifest.to_string_lossy())],
        )
        .await?;
        let root = repository.to_owned();
        let paths = worktree_io(move || includes::select_files(&root)).await?;
        let checks = paths
            .iter()
            .map(|path| {
                executor.path_permission_check(
                    AccessKind::Read,
                    &repository.join(path).to_string_lossy(),
                )
            })
            .collect();
        self.authorize_session_scoped_checks(session.get(), executor, checks)
            .await?;
        Ok(paths)
    }

    /// Best-effort cleanup for a completed subagent worktree: removes clean
    /// checkouts automatically under `CleanIfUnmodified` or `Force`, and
    /// preserves modified checkouts (returning their path so the caller knows
    /// where the changes remain).
    pub(super) async fn settle_completed_worktree(
        &self,
        session: SessionId,
    ) -> Option<PathBuf> {
        let configuration = self.kernel().reader.configuration(session).await.ok()?;
        let worktree = configuration.worktree.clone()?;
        match worktree.cleanup_policy {
            SessionWorktreeCleanupPolicy::Keep => Some(worktree.path),
            SessionWorktreeCleanupPolicy::CleanIfUnmodified
            | SessionWorktreeCleanupPolicy::Force => match self.release_worktree(session).await {
                Ok(()) => None,
                Err(error) => {
                    tracing::debug!(
                        session = session.get(),
                        path = %worktree.path.display(),
                        %error,
                        "retaining modified worktree after subagent settlement"
                    );
                    Some(worktree.path)
                }
            },
        }
    }

    pub(super) async fn release_worktree(&self, session: SessionId) -> Result<(), AppError> {
        self.release_worktree_with_force(session, false).await
    }

    pub(super) async fn release_worktree_with_force(
        &self,
        session: SessionId,
        force_override: bool,
    ) -> Result<(), AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        let Some(mut worktree) = configuration.worktree.clone() else {
            if let Some(agent_worktree) = configuration
                .agent
                .as_ref()
                .and_then(|agent| agent.assignment.worktree.clone())
            {
                let path = agent_worktree.path.clone();
                if !worktree_io(move || validate_checkout_if_present(&path)).await? {
                    return Ok(());
                }
                super::agents::worktree::verify_async(agent_worktree.clone()).await?;
                let worktree = agent_worktree_as_session_worktree(
                    &agent_worktree,
                    if force_override {
                        SessionWorktreeCleanupPolicy::Force
                    } else {
                        SessionWorktreeCleanupPolicy::CleanIfUnmodified
                    },
                );
                worktree_io(move || remove_git_worktree(&worktree)).await?;
            }
            return Ok(());
        };
        if force_override {
            worktree.cleanup_policy = SessionWorktreeCleanupPolicy::Force;
        }
        if worktree.cleanup_policy != SessionWorktreeCleanupPolicy::Keep {
            let path = worktree.path.clone();
            let exists = worktree_io(move || validate_checkout_if_present(&path)).await?;
            if exists && worktree.provider == SessionWorktreeProvider::Hook {
                let state = self.state_for_session(session).await?;
                let context = self.execution_context_with_state(session, &state).await?;
                let executor = state.executor.for_session_resource_context(&context);
                let result = state
                    .executor
                    .plugin_manager()
                    .dispatch_worktree_hook(
                        WorktreeHookInput {
                            session_id: session.get(),
                            cwd: worktree.source.clone(),
                            operation: WorktreeOperation::Remove {
                                path: worktree.path.clone(),
                            },
                        },
                        |plugin| executor.plugin_is_enabled(plugin),
                    )
                    .await;
                match result {
                    Ok(Some(WorktreeHookOutput::Removed)) => {}
                    Ok(None) => worktree_io(move || remove_git_worktree(&worktree)).await?,
                    // The handler may delete the checkout and report another
                    // failure afterward. Keep ownership if the directory remains.
                    Err(error) if worktree.path.try_exists().unwrap_or(true) => {
                        return Err(worktree_error(error));
                    }
                    Err(_) => {}
                    Ok(Some(WorktreeHookOutput::Created { .. })) => {
                        unreachable!("validated hook operation")
                    }
                }
            } else if matches!(worktree.provider, SessionWorktreeProvider::Git { .. }) {
                worktree_io(move || remove_git_worktree(&worktree)).await?;
            }
        }

        let command = RequestId::new();
        persist(|| {
            self.kernel().sessions.configure(
                command,
                session,
                SessionConfigurationChange {
                    worktree: Some(SessionWorktreeChange::Release),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(kernel_error)?;
        Ok(())
    }

    async fn resolve_child_worktree(
        &self,
        configuration: &SessionConfiguration,
        member_name: &str,
    ) -> Result<SessionWorktree, AppError> {
        if let Some(worktree) = configuration.worktree.clone() {
            return Ok(worktree);
        }
        if let Some(agent_worktree) = configuration
            .agent
            .as_ref()
            .and_then(|agent| agent.assignment.worktree.clone())
        {
            super::agents::worktree::verify_async(agent_worktree.clone()).await?;
            return Ok(agent_worktree_as_session_worktree(
                &agent_worktree,
                SessionWorktreeCleanupPolicy::Keep,
            ));
        }
        Err(AppError::Config(format!(
            "teammate `{member_name}` does not have an active or retained worktree"
        )))
    }

    pub(super) async fn inspect_child_worktree_diff(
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
        let worktree = self
            .resolve_child_worktree(&configuration, &member_name)
            .await?;
        let worktree_path = worktree.path.to_string_lossy().into_owned();
        let diff = worktree_io(move || build_worktree_diff(&worktree)).await?;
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

    pub(super) async fn integrate_child_worktree(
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
        let worktree = self
            .resolve_child_worktree(&configuration, &member_name)
            .await?;
        let target_repo = match &worktree.provider {
            SessionWorktreeProvider::Git {
                repository_paths: Some(paths),
                ..
            } => paths.source_root.clone(),
            _ => worktree.source.clone(),
        };
        if !check_only {
            let executor = state.executor.for_session_resource_context(&context);
            self.authorize_session_scoped_checks(
                lead.get(),
                &executor,
                vec![
                    executor.path_permission_check(
                        AccessKind::Write,
                        &worktree.source.to_string_lossy(),
                    ),
                    executor
                        .path_permission_check(AccessKind::Write, &target_repo.to_string_lossy()),
                ],
            )
            .await?;
        }

        let outcome =
            worktree_io(move || apply_worktree_to_source(&worktree, &target_repo, check_only))
                .await?;
        let cleaned_up = if !check_only && cleanup_after {
            self.release_worktree_with_force(child, true).await?;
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
        Ok(agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult {
            member_name,
            agent_id: child.get(),
            applied: !check_only && (outcome.tracked_files > 0 || outcome.untracked_files > 0),
            check_only,
            cleaned_up,
            tracked_files: outcome.tracked_files,
            untracked_files: outcome.untracked_files,
            message,
        })
    }
}

fn agent_worktree_as_session_worktree(
    info: &agena_domain::AgentWorktree,
    cleanup_policy: SessionWorktreeCleanupPolicy,
) -> SessionWorktree {
    SessionWorktree {
        source: info.source_path.clone(),
        path: info.path.clone(),
        provider: SessionWorktreeProvider::Git {
            name: info.branch.clone(),
            start_commit: info.base_commit.clone(),
            repository_paths: None,
            included_files: std::collections::BTreeMap::new(),
        },
        cleanup_policy,
    }
}

pub(super) async fn active_session_worktree_path(
    configuration: &SessionConfiguration,
) -> Option<String> {
    if let Some(worktree) = configuration.worktree.as_ref() {
        return Some(worktree.path.to_string_lossy().into_owned());
    }
    let agent_worktree = configuration
        .agent
        .as_ref()
        .and_then(|agent| agent.assignment.worktree.as_ref())?;
    let path = agent_worktree.path.clone();
    let present = worktree_io(move || validate_checkout_if_present(&path))
        .await
        .unwrap_or(false);
    present.then(|| agent_worktree.path.to_string_lossy().into_owned())
}

fn resolve_worktree_name(requested: Option<&str>) -> Result<String, AppError> {
    let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(format!("agena-{}", uuid::Uuid::new_v4().simple()));
    };
    if raw.len() > 64
        || raw.starts_with('-')
        || raw.starts_with('.')
        || raw.ends_with('.')
        || raw.ends_with(".lock")
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(AppError::Config(format!(
            "Invalid worktree name {raw:?}: use 1..=64 ASCII letters, digits, '-', '_', or '.'"
        )));
    }
    Ok(raw.to_owned())
}

fn worktree_error(error: agena_plugin_host::sdk::PluginError) -> AppError {
    AppError::Config(error.diagnostic_message().to_owned())
}

async fn worktree_io<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, AppError> {
    WORKTREE_IO
        .run(work)
        .await
        .map_err(|_| AppError::Internal("worktree worker stopped".into()))?
        .map_err(AppError::Config)
}

pub(super) async fn validate_existing_worktree(path: PathBuf) -> Result<(), AppError> {
    worktree_io(move || {
        if validate_checkout_if_present(&path)? {
            Ok(())
        } else {
            Err(format!("Session worktree {} is missing", path.display()))
        }
    })
    .await
}

fn canonical_directory(path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(path).map_err(|error| {
        format!(
            "Cannot resolve worktree directory {}: {error}",
            path.display()
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!(
            "Worktree path {} is not a directory",
            path.display()
        ));
    }
    Ok(canonical)
}

fn validate_checkout_if_present(path: &Path) -> Result<bool, String> {
    // Check from the root down even if the final entry disappeared: a
    // replaced ancestor can redirect a cleanup to an unrelated checkout.
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    while let Some(ancestor) = ancestors.pop() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(format!(
                    "Worktree directory crosses a symlink or non-directory at {}",
                    ancestor.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(format!(
                    "Cannot inspect worktree path {}: {error}",
                    ancestor.display()
                ));
            }
        }
    }
    Ok(true)
}

fn resolve_hook_checkout(source: &Path, output: &Path) -> Result<PathBuf, String> {
    let raw = output
        .to_str()
        .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
        .ok_or("Invalid worktree path from hook")?;
    let candidate = if output.is_absolute() {
        if raw
            .split(|ch| ch == '/' || (cfg!(windows) && ch == '\\'))
            .any(|part| matches!(part, "." | ".."))
        {
            return Err("An absolute worktree path must omit . and .. components".into());
        }
        output.to_path_buf()
    } else {
        let mut path = source.to_path_buf();
        for component in output.components() {
            match component {
                Component::Normal(name) => path.push(name),
                Component::CurDir => {}
                Component::ParentDir if path.pop() => {}
                _ => return Err("Invalid relative worktree path from hook".into()),
            }
        }
        path
    };
    if !validate_checkout_if_present(&candidate)? {
        return Err(format!(
            "Hook returned missing worktree directory {}",
            candidate.display()
        ));
    }
    let path = canonical_directory(&candidate)?;
    if source.starts_with(&path) {
        return Err("The hook returned the original workspace or one of its ancestors".into());
    }
    Ok(path)
}

fn discover_git_root(source: &Path) -> Result<PathBuf, String> {
    let repo = git2::Repository::discover(source).map_err(|error| {
        format!("Worktree isolation needs a Git repository or a WorktreeCreate hook: {error}")
    })?;
    canonical_directory(
        repo.workdir()
            .ok_or("Worktree isolation needs a Git working directory")?,
    )
}

fn refresh_origin_remote(repo: &git2::Repository) -> Result<(), String> {
    let mut remote = repo
        .find_remote("origin")
        .map_err(|error| format!("Cannot refresh worktree remote 'origin': {error}"))?;
    let mut proxy = git2::ProxyOptions::new();
    proxy.auto();
    let mut options = git2::FetchOptions::new();
    options.proxy_options(proxy);
    remote
        .fetch(&[] as &[&str], Some(&mut options), None)
        .map_err(|error| format!("Cannot fetch 'origin' before creating worktree: {error}"))?;
    // Update refs/remotes/origin/HEAD if origin advertises a default branch symref.
    if let Ok(default_branch) = remote.default_branch()
        && let Ok(branch_ref) = default_branch.as_str()
        && let Some(short) = branch_ref.strip_prefix("refs/heads/")
    {
        let target = format!("refs/remotes/origin/{short}");
        if repo.find_reference(&target).is_ok() {
            let _ = repo.reference_symbolic(
                "refs/remotes/origin/HEAD",
                &target,
                true,
                "agena worktree remote refresh",
            );
        }
    }
    Ok(())
}

fn create_git_worktree(
    source: PathBuf,
    repository: PathBuf,
    name: String,
    included: Vec<PathBuf>,
    refresh_remote: bool,
    cleanup_policy: SessionWorktreeCleanupPolicy,
) -> Result<SessionWorktree, String> {
    let relative = source
        .strip_prefix(&repository)
        .map_err(|_| "The Git working directory does not contain the project")?;
    let repo = git2::Repository::open(&repository).map_err(|error| error.to_string())?;
    let root = repo
        .workdir()
        .ok_or("Worktree isolation needs a Git working directory")?;
    if canonical_directory(root)? != repository {
        return Err("The Git working directory changed before worktree creation".into());
    }
    if refresh_remote {
        refresh_origin_remote(&repo)?;
    }
    let directory = StorageLayout::current().root().join("worktrees");
    secure_directory(&directory)
        .map_err(|error| format!("Cannot prepare the Agena worktree directory: {error}"))?;
    let directory = canonical_directory(&directory)?;
    let path = directory.join(&name);
    if path.exists() || repo.find_worktree(&name).is_ok() {
        return Err(format!("Worktree {name:?} already exists"));
    }
    let start = repo
        .find_reference("refs/remotes/origin/HEAD")
        .and_then(|reference| reference.peel_to_commit())
        .or_else(|_| repo.head().and_then(|reference| reference.peel_to_commit()))
        .map_err(|error| format!("Cannot determine a starting commit for the worktree: {error}"))?;
    let branch = repo
        .branch(&name, &start, false)
        .map_err(|error| format!("Cannot reserve a worktree branch: {error}"))?;
    let workspace = if relative.as_os_str().is_empty() {
        path.clone()
    } else {
        path.join(relative)
    };
    let result = repo
        .worktree(
            &name,
            &path,
            Some(git2::WorktreeAddOptions::new().reference(Some(branch.get()))),
        )
        .map_err(|error| error.to_string())
        .and_then(|_| {
            if !validate_checkout_if_present(&workspace)? {
                // The current branch may contain a project directory absent from
                // the default branch. Provide the same cwd in the new checkout.
                fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
            }
            includes::copy_files(&repo, &start, &repository, &path, &included)
        });
    let included_files = match result {
        Ok(files) => files,
        Err(error) => {
            // Clean only the entries reserved for this unique name.
            let cleanup = || -> Result<(), String> {
                if let Ok(tree) = repo.find_worktree(&name) {
                    if tree.path() != path {
                        return Err("Git returned a different worktree path".into());
                    }
                    tree.prune(Some(
                        git2::WorktreePruneOptions::new()
                            .valid(true)
                            .working_tree(true),
                    ))
                    .map_err(|error| error.to_string())?;
                } else if validate_checkout_if_present(&path)? {
                    fs::remove_dir_all(&path).map_err(|error| error.to_string())?;
                }
                repo.find_branch(&name, git2::BranchType::Local)
                    .and_then(|mut branch| branch.delete())
                    .map_err(|error| error.to_string())
            };
            if let Err(cleanup) = cleanup() {
                tracing::warn!(%cleanup, "could not roll back a failed Git worktree checkout");
            }
            return Err(format!(
                "Cannot create Git worktree {}: {error}",
                path.display()
            ));
        }
    };

    let repository_paths = (repository != source).then_some(SessionGitWorktreePaths {
        source_root: repository,
        checkout_root: path,
    });
    Ok(SessionWorktree {
        source,
        path: workspace,
        provider: SessionWorktreeProvider::Git {
            name,
            start_commit: start.id().to_string(),
            repository_paths,
            included_files,
        },
        cleanup_policy,
    })
}

fn remove_git_worktree(worktree: &SessionWorktree) -> Result<(), String> {
    let force = worktree.cleanup_policy == SessionWorktreeCleanupPolicy::Force;
    let (repository, path) = match &worktree.provider {
        SessionWorktreeProvider::Git {
            repository_paths: Some(paths),
            ..
        } => (&paths.source_root, &paths.checkout_root),
        SessionWorktreeProvider::Git { .. } => (&worktree.source, &worktree.path),
        SessionWorktreeProvider::Hook => (&worktree.path, &worktree.path),
    };
    let present = validate_checkout_if_present(path)?;
    let repo = git2::Repository::open(repository).map_err(|error| {
        format!(
            "Cannot open worktree repository for {}: {error}",
            path.display()
        )
    })?;
    let tree = match &worktree.provider {
        SessionWorktreeProvider::Git { name, .. } => match repo.find_worktree(name) {
            Ok(tree) => tree,
            Err(error) if !present && error.code() == git2::ErrorCode::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "Cannot find Git worktree {}: {error}",
                    path.display()
                ));
            }
        },
        SessionWorktreeProvider::Hook => git2::Worktree::open_from_repository(&repo)
            .map_err(|_| format!("Worktree {} needs a WorktreeRemove hook", path.display()))?,
    };
    if tree.path() != path
        && (!present
            || tree.path().canonicalize().ok().as_deref() != path.canonicalize().ok().as_deref())
    {
        return Err(format!(
            "Git worktree {} moved before removal",
            path.display()
        ));
    }
    if present && !force {
        let checkout = git2::Repository::open(path).map_err(|error| error.to_string())?;
        let included_files = match &worktree.provider {
            SessionWorktreeProvider::Git { included_files, .. } => Some(included_files),
            SessionWorktreeProvider::Hook => None,
        };
        let mut options = git2::StatusOptions::new();
        options
            .include_untracked(true)
            .include_ignored(true)
            .recurse_untracked_dirs(true)
            .recurse_ignored_dirs(included_files.is_some_and(|files| !files.is_empty()))
            .exclude_submodules(false);
        let statuses = checkout
            .statuses(Some(&mut options))
            .map_err(|error| error.to_string())?;
        if statuses.iter().any(|status| {
            !included_files.is_some_and(|files| includes::is_unchanged(path, files, &status))
        }) {
            return Err(format!(
                "Worktree {} contains local files or changes",
                path.display()
            ));
        }
        if let SessionWorktreeProvider::Git { start_commit, .. } = &worktree.provider
            && checkout
                .head()
                .and_then(|head| head.peel_to_commit())
                .map_err(|error| error.to_string())?
                .id()
                .to_string()
                != *start_commit
        {
            return Err(format!(
                "Worktree {} has a different HEAD from its starting commit",
                path.display()
            ));
        }
    }
    tree.prune(Some(
        git2::WorktreePruneOptions::new()
            .valid(present)
            .working_tree(present),
    ))
    .map_err(|error| format!("Cannot remove Git worktree {}: {error}", path.display()))?;
    if let SessionWorktreeProvider::Git {
        name, start_commit, ..
    } = &worktree.provider
        && let Ok(mut branch) = repo.find_branch(name, git2::BranchType::Local)
        && (force
            || branch
                .get()
                .target()
                .is_some_and(|tip| tip.to_string() == *start_commit))
    {
        branch
            .delete()
            .map_err(|error| format!("Cannot remove the worktree branch {name}: {error}"))?;
    }
    Ok(())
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

fn worktree_git_cmd(dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn worktree_checkout_and_base(
    worktree: &SessionWorktree,
) -> (
    &Path,
    Option<&str>,
    Option<&std::collections::BTreeMap<PathBuf, String>>,
) {
    match &worktree.provider {
        SessionWorktreeProvider::Git {
            start_commit,
            repository_paths,
            included_files,
            ..
        } => {
            let root = repository_paths
                .as_ref()
                .map(|paths| paths.checkout_root.as_path())
                .unwrap_or(worktree.path.as_path());
            (root, Some(start_commit.as_str()), Some(included_files))
        }
        SessionWorktreeProvider::Hook => (worktree.path.as_path(), None, None),
    }
}

fn is_safe_worktree_rel_path(path: &Path) -> bool {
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

fn collect_untracked_worktree_files(
    checkout: &Path,
    included: Option<&std::collections::BTreeMap<PathBuf, String>>,
) -> Result<Vec<PathBuf>, String> {
    let output = worktree_git_cmd(checkout)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("git ls-files failed: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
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
        if included.is_some_and(|map| map.contains_key(&rel)) {
            continue;
        }
        files.push(rel);
    }
    Ok(files)
}

fn build_worktree_diff(worktree: &SessionWorktree) -> Result<RawWorktreeDiff, String> {
    let (checkout, base_commit, included) = worktree_checkout_and_base(worktree);
    if !validate_checkout_if_present(checkout)? {
        return Err(format!("Worktree directory {} is missing", checkout.display()));
    }
    let base_ref = base_commit.unwrap_or("HEAD");

    let name_status = worktree_git_cmd(checkout)
        .args(["diff", "--name-status", "--no-renames", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("git diff --name-status failed: {error}"))?;
    if !name_status.status.success() {
        return Err(format!(
            "git diff --name-status failed: {}",
            String::from_utf8_lossy(&name_status.stderr).trim()
        ));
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
        .map_err(|error| format!("git diff --numstat failed: {error}"))?;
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
        .map_err(|error| format!("git diff failed: {error}"))?;
    if !tracked_diff.status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&tracked_diff.stderr).trim()
        ));
    }
    let mut combined = String::from_utf8_lossy(&tracked_diff.stdout).into_owned();

    let untracked = collect_untracked_worktree_files(checkout, included)?;
    for rel in &untracked {
        let rel_display = rel.to_string_lossy().into_owned();
        entries.push(agena_domain::agent_teams::AgentTeamWorktreeStatusEntry {
            path: rel_display.clone(),
            status: "untracked".into(),
        });
        let full = checkout.join(rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if let Ok(bytes) = fs::read(&full) {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                let line_count = text.lines().count();
                insertions += line_count;
                if combined.len() < MAX_WORKTREE_DIFF_BYTES {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(&format!(
                        "diff --git a/{rel_display} b/{rel_display}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_display}\n@@ -0,0 +1,{} @@\n",
                        line_count
                    ));
                    for line in text.lines() {
                        combined.push('+');
                        combined.push_str(line);
                        combined.push('\n');
                    }
                }
            }
        }
    }

    let files_changed = entries.len();
    let (diff, truncated) = if combined.len() > MAX_WORKTREE_DIFF_BYTES {
        let mut end = MAX_WORKTREE_DIFF_BYTES;
        while end > 0 && !combined.is_char_boundary(end) {
            end -= 1;
        }
        (combined[..end].to_owned(), true)
    } else {
        (combined, false)
    };

    Ok(RawWorktreeDiff {
        base_commit: base_commit.map(ToOwned::to_owned),
        files_changed,
        insertions,
        deletions,
        entries,
        diff,
        truncated,
    })
}

fn apply_worktree_to_source(
    worktree: &SessionWorktree,
    target_repo: &Path,
    check_only: bool,
) -> Result<RawWorktreeApplyOutcome, String> {
    use std::io::Write as _;

    let (checkout, base_commit, included) = worktree_checkout_and_base(worktree);
    if !validate_checkout_if_present(checkout)? {
        return Err(format!("Worktree directory {} is missing", checkout.display()));
    }
    if !target_repo.is_dir() {
        return Err(format!(
            "Target repository {} is unavailable",
            target_repo.display()
        ));
    }
    let base_ref = base_commit.unwrap_or("HEAD");

    let tracked_names = worktree_git_cmd(checkout)
        .args(["diff", "--name-only", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("git diff --name-only failed: {error}"))?;
    if !tracked_names.status.success() {
        return Err(format!(
            "git diff --name-only failed: {}",
            String::from_utf8_lossy(&tracked_names.stderr).trim()
        ));
    }
    let tracked_files = String::from_utf8_lossy(&tracked_names.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();

    let patch_out = worktree_git_cmd(checkout)
        .args(["diff", "--no-ext-diff", "--binary", base_ref])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("git diff --binary failed: {error}"))?;
    if !patch_out.status.success() {
        return Err(format!(
            "git diff --binary failed: {}",
            String::from_utf8_lossy(&patch_out.stderr).trim()
        ));
    }
    let patch_bytes = patch_out.stdout;

    let untracked = collect_untracked_worktree_files(checkout, included)?;
    let mut untracked_payloads: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(untracked.len());
    for rel in &untracked {
        let src = checkout.join(rel);
        let meta = fs::symlink_metadata(&src)
            .map_err(|error| format!("cannot stat untracked file {}: {error}", rel.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to integrate symlink `{}` from worktree",
                rel.display()
            ));
        }
        if !meta.file_type().is_file() {
            continue;
        }
        let bytes = fs::read(&src)
            .map_err(|error| format!("cannot read untracked file {}: {error}", rel.display()))?;
        let dst = target_repo.join(rel);
        if let Ok(dst_meta) = fs::symlink_metadata(&dst) {
            if dst_meta.file_type().is_symlink() {
                return Err(format!(
                    "target path `{}` in workspace is a symlink; refusing overwrite",
                    rel.display()
                ));
            }
            if dst_meta.is_dir() {
                return Err(format!(
                    "target path `{}` already exists as a directory in workspace",
                    rel.display()
                ));
            }
            if let Ok(existing) = fs::read(&dst)
                && existing != bytes
            {
                return Err(format!(
                    "untracked file `{}` already exists in workspace with different contents",
                    rel.display()
                ));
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
            .map_err(|error| format!("git apply --check failed to spawn: {error}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&patch_bytes)
                .map_err(|error| format!("writing patch to git apply --check failed: {error}"))?;
        }
        let check = child
            .wait_with_output()
            .map_err(|error| format!("git apply --check failed: {error}"))?;
        if !check.status.success() {
            return Err(format!(
                "patch conflict while checking worktree integration: {}",
                String::from_utf8_lossy(&check.stderr).trim()
            ));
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
                .map_err(|error| format!("git apply failed to spawn: {error}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(&patch_bytes)
                    .map_err(|error| format!("writing patch to git apply failed: {error}"))?;
            }
            let apply = child
                .wait_with_output()
                .map_err(|error| format!("git apply failed: {error}"))?;
            if !apply.status.success() {
                return Err(format!(
                    "git apply failed: {}",
                    String::from_utf8_lossy(&apply.stderr).trim()
                ));
            }
        }
        for (rel, bytes) in &untracked_payloads {
            let dst = target_repo.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    format!("cannot create parent dir for {}: {error}", rel.display())
                })?;
            }
            fs::write(&dst, bytes)
                .map_err(|error| format!("cannot write {}: {error}", rel.display()))?;
        }
    }

    Ok(RawWorktreeApplyOutcome {
        tracked_files,
        untracked_files: untracked_payloads.len(),
    })
}
