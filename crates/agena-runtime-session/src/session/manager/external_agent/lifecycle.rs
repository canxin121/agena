use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Weak},
};

use agena_domain::{
    AccessKind, ExternalAgentArchiveFilter, ExternalAgentForkPoint, ExternalAgentSessionAction,
    ExternalAgentSessionInfo, ExternalAgentSessionResult, ExternalAgentWorkspaceAction,
    ExternalAgentWorkspaceResult, PermissionDecision,
};
use agena_storage::kernel::{ExternalAgentFork, ExternalAgentImport, ExternalAgentLink};

use super::*;

mod index;

static NATIVE_REPLAYS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
const NATIVE_REPLAY_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
type NativeReplayKey = (PathBuf, String, String);
type NativeReplayLocks = StdMutex<HashMap<NativeReplayKey, Weak<tokio::sync::Mutex<()>>>>;
static NATIVE_REPLAY_LOCKS: LazyLock<NativeReplayLocks> = LazyLock::new(Default::default);

fn native_replay_lock(
    cwd: &Path,
    agent: &ExternalAgent,
    native_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    let key = (cwd.to_owned(), agent.id().to_owned(), native_id.to_owned());
    let mut locks = NATIVE_REPLAY_LOCKS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryAccess {
    Import,
    Open,
    Preview(Option<u64>),
}

fn active_history_view(
    access: HistoryAccess,
    session: SessionId,
) -> Result<ExternalAgentWorkspaceResult, AppError> {
    match access {
        HistoryAccess::Open => Ok(ExternalAgentWorkspaceResult::Opened {
            session_id: session.get(),
        }),
        _ => Err(AppError::Config(
            "Finish or stop the active turn before previewing native history.".into(),
        )),
    }
}

fn reconcile_reopened_state(
    agent: &ExternalAgent,
    previous: &ExternalAgentState,
    next: &mut ExternalAgentState,
) {
    let replayed_had_model = super::options::has_model_option(&next.options);
    if !replayed_had_model && next.commands.is_empty() && !previous.commands.is_empty() {
        next.commands = previous.commands.clone();
    }
    next.options = super::options::preserve_missing_model_options(
        &previous.options,
        std::mem::take(&mut next.options),
    );
    // `agy acp` resets configOptions to its built-in defaults (`high`, `default`)
    // on cross-process `session/load`. When refreshing an already-open view,
    // preserve the view's last known values if they are still offered.
    if *agent == ExternalAgent::Antigravity && replayed_had_model {
        let prev_value = |kind: &agena_domain::ExternalAgentOptionKind| {
            previous
                .options
                .iter()
                .find(|option| &option.kind == kind)
                .map(|option| option.current_value.as_str())
        };
        let prev_model = prev_value(&agena_domain::ExternalAgentOptionKind::Model);
        if let Some(model) = prev_model
            && let Some(option) = next
                .options
                .iter_mut()
                .find(|option| option.kind == agena_domain::ExternalAgentOptionKind::Model)
            && option.choices.iter().any(|choice| choice.value == model)
        {
            option.current_value = model.to_owned();
        }
        let current_model = next
            .options
            .iter()
            .find(|option| option.kind == agena_domain::ExternalAgentOptionKind::Model)
            .map(|option| option.current_value.clone());
        for option in &mut next.options {
            if option.kind == agena_domain::ExternalAgentOptionKind::Model {
                continue;
            }
            if option.kind == agena_domain::ExternalAgentOptionKind::ThoughtLevel
                && prev_model.is_some()
                && current_model.as_deref() != prev_model
            {
                continue;
            }
            if let Some(value) = prev_value(&option.kind)
                && option.choices.iter().any(|choice| choice.value == value)
            {
                option.current_value = value.to_owned();
            }
        }
    }
}

pub(super) fn apply_info_update(state: &mut ExternalAgentState, update: &Value) -> bool {
    let Some(next) = update.as_object() else {
        return false;
    };
    let mut metadata = state.metadata.clone();
    if let Some(title) = next.get("title") {
        metadata.title = acp::bounded_title(title);
    }
    if let Some(updated) = next.get("updatedAt") {
        metadata.updated_at = acp::bounded_string(updated, 128);
    }
    if state.metadata == metadata {
        return false;
    }
    state.metadata = metadata;
    true
}

pub(super) async fn directories_for_agent(
    executor: &ToolExecutor,
    cwd: &Path,
    directories: &[PathBuf],
) -> Result<Vec<PathBuf>, AppError> {
    if directories.len() > 16 {
        return Err(AppError::Config(
            "Specify at most 16 additional workspace directories.".into(),
        ));
    }
    let mut resolved = Vec::with_capacity(directories.len());
    for directory in directories {
        let path = if directory.is_absolute() {
            directory.clone()
        } else {
            cwd.join(directory)
        };
        let directory = canonical_directory(&path).await?;
        if directory == cwd || resolved.contains(&directory) {
            continue;
        }
        if !matches!(
            executor
                .principal()
                .authorize_path_access(AccessKind::Read, cwd, &directory),
            PermissionDecision::Allow
        ) {
            return Err(AppError::Config(format!(
                "Allow read access to {} before adding it to this agent's workspace.",
                directory.display(),
            )));
        }
        resolved.push(directory);
    }
    Ok(resolved)
}

async fn authorized_reported_directories(
    executor: &ToolExecutor,
    cwd: &Path,
    reported: &[PathBuf],
) -> Vec<PathBuf> {
    let mut resolved = Vec::new();
    for directory in reported {
        if resolved.len() >= 16 || !directory.is_absolute() {
            continue;
        }
        let Ok(canonical) = tokio::fs::canonicalize(directory).await else {
            continue;
        };
        if canonical == cwd || resolved.contains(&canonical) {
            continue;
        }
        if matches!(
            executor
                .principal()
                .authorize_path_access(AccessKind::Read, cwd, &canonical),
            PermissionDecision::Allow
        ) {
            resolved.push(canonical);
        }
    }
    resolved
}

pub(super) async fn canonical_directory(path: &Path) -> Result<PathBuf, AppError> {
    let canonical = tokio::fs::canonicalize(path).await.map_err(|error| {
        AppError::Config(format!(
            "Could not open workspace directory {}: {error}",
            path.display()
        ))
    })?;
    if !tokio::fs::metadata(&canonical)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(AppError::Config(format!(
            "{} is not a directory.",
            canonical.display()
        )));
    }
    Ok(canonical)
}

impl SessionManager {
    pub(in crate::session::manager) async fn manage_external_agent_workspace(
        &self,
        workspace_id: i64,
        action: ExternalAgentWorkspaceAction,
    ) -> Result<ExternalAgentWorkspaceResult, AppError> {
        if !self.is_acp_scope() {
            return Err(AppError::Config("Open the project in ACP sessions.".into()));
        }
        let (agent, cursor, native) = match action {
            ExternalAgentWorkspaceAction::List { agent, cursor } => (agent, cursor, None),
            ExternalAgentWorkspaceAction::Import { agent, native_id } => {
                (agent, None, Some((native_id, HistoryAccess::Import)))
            }
            ExternalAgentWorkspaceAction::Open { agent, native_id } => {
                (agent, None, Some((native_id, HistoryAccess::Open)))
            }
            ExternalAgentWorkspaceAction::PreviewHistory {
                agent,
                native_id,
                before_turn,
            } => {
                if before_turn.is_some_and(|turn| turn <= 1) {
                    return Err(AppError::Config(
                        "Invalid native history turn boundary.".into(),
                    ));
                }
                (
                    agent,
                    None,
                    Some((native_id, HistoryAccess::Preview(before_turn))),
                )
            }
            action => return self.manage_native_index(workspace_id, action).await,
        };
        if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.len() > acp::MAX_CURSOR_BYTES + 64)
            || native
                .as_ref()
                .is_some_and(|(id, _)| invalid_native_string(id))
        {
            return Err(AppError::Config(
                "Invalid external agent conversation ID or cursor.".into(),
            ));
        }
        let spec = self.resolve_external_agent(&agent)?;
        let cwd = canonical_directory(&self.workspace_root_by_id(workspace_id).await?).await?;
        let _permit = self.reserve_execution()?;
        let cancel = self.shutdown.child_token();
        if native.is_none() {
            return match self
                .external_control_plane
                .list_standard_history(
                    &spec,
                    &cwd,
                    cursor.as_deref(),
                    ExternalAgentArchiveFilter::Unarchived,
                    true,
                    &self.control_tasks,
                    &self.shutdown,
                    &cancel,
                )
                .await?
            {
                control_plane::ControlListOutcome::Page {
                    sessions,
                    next_cursor,
                    ..
                } => Ok(ExternalAgentWorkspaceResult::Page {
                    sessions: sessions.into_iter().map(|row| row.session).collect(),
                    next_cursor,
                }),
                control_plane::ControlListOutcome::NeedsAirIndexFallback => Err(AppError::Config(
                    "The installed agent does not support listing conversations over ACP.".into(),
                )),
            };
        }
        let _native_replay = if let Some((native_id, _)) = native.as_ref() {
            // Serialize even the first replay, before a local session ID
            // exists to coordinate clicks from different clients.
            let lock = native_replay_lock(&cwd, &agent, native_id);
            Some(tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                held = lock.lock_owned() => held,
            })
        } else {
            None
        };
        let current_view = if let Some((native_id, access)) = native.as_ref() {
            let link = ExternalAgentLink {
                native_id: native_id.clone(),
                cwd: cwd.clone(),
                incarnation: None,
                resume_at: None,
            };
            let existing = self
                .kernel_runtime
                .acp_view(workspace_id, agent.clone(), &link)
                .await
                .map_err(kernel_error)?;
            if let Some(id) = existing
                && *access == HistoryAccess::Import
            {
                return Ok(ExternalAgentWorkspaceResult::Imported {
                    session_id: id.get(),
                });
            }
            existing.map(|id| (id, self.session_dispatch(id), *access))
        } else {
            None
        };
        // Attach to live work without opening a second peer on its native
        // history. Recheck idleness under the same locks as submit and run.
        let held = if let Some((id, dispatch, access)) = current_view.as_ref() {
            let Ok(submission) = dispatch.submission.try_lock() else {
                return active_history_view(*access, *id);
            };
            let Ok(execution) = dispatch.execution.try_lock() else {
                return active_history_view(*access, *id);
            };
            match self.kernel().reader.control_snapshot(*id, 0).await {
                Ok(snapshot)
                    if snapshot.summary.running_executions != 0
                        || snapshot.summary.queued_executions != 0
                        || snapshot.configuration.external_agent_inputs.is_some() =>
                {
                    return active_history_view(*access, *id);
                }
                Ok(snapshot) => Some((
                    *id,
                    submission,
                    execution,
                    snapshot.configuration.external_agent_directories.clone(),
                    snapshot.configuration.external_agent_state.clone(),
                )),
                Err(KernelError::NotFound(_)) => None,
                Err(error) => return Err(kernel_error(error)),
            }
        } else {
            None
        };
        let _replay_slot = if native.is_some() {
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                acquired = tokio::time::timeout(NATIVE_REPLAY_WAIT_TIMEOUT, NATIVE_REPLAYS.acquire()) => {
                    match acquired {
                        Ok(Ok(permit)) => permit,
                        Ok(Err(_)) | Err(_) => return Err(AppError::PersistenceBusy),
                    }
                }
            };
            Some(permit)
        } else {
            None
        };
        let replay_context = if let Some((id, _, _, directories, _)) = &held {
            let state = self.state_for_session(*id).await?;
            let context = self
                .execution_context_for_execution(*id, &state, None)
                .await?;
            let executor = state.executor.for_session_context_async(&context).await;
            let directories = directories_for_agent(&executor, &cwd, directories).await?;
            self.external_agent_session_context(
                &agent,
                *id,
                &executor,
                &state,
                &context,
                directories,
            )
            .await
        } else {
            acp::SessionContext::default()
        };
        let (native_id, access) = native.expect("list handled above");
        if replay_context.additional_directories.is_empty() {
            if let Some((id, _, _, _, _)) = &held
                && !(control_plane::supports_concurrent_control_plane(&spec)
                    && matches!(access, HistoryAccess::Preview(_)))
            {
                // Browsing needs the connection slot. A session/close would
                // also stop the native session's independent background work.
                self.close_idle_external_agent(*id).await;
            }
            let mode = match access {
                HistoryAccess::Preview(before_turn) => {
                    control_plane::ControlReplayMode::Preview(before_turn)
                }
                HistoryAccess::Open | HistoryAccess::Import => {
                    control_plane::ControlReplayMode::Replay
                }
            };
            let first = self
                .external_control_plane
                .replay_or_preview_native(
                    &spec,
                    &cwd,
                    &native_id,
                    None,
                    &replay_context,
                    mode,
                    &self.control_tasks,
                    &self.shutdown,
                    &cancel,
                )
                .await?;
            let resolved = match first {
                control_plane::ControlReplayOutcome::NeedsIndexFallback(prior_error) => {
                    let record = match self
                        .index_import_record(&spec, &cwd, &native_id, &cancel)
                        .await
                    {
                        Ok(row) => row,
                        Err(index_error) => return Err(prior_error.unwrap_or(index_error)),
                    };
                    self.external_control_plane
                        .replay_or_preview_native(
                            &spec,
                            &cwd,
                            &native_id,
                            Some(&record),
                            &replay_context,
                            mode,
                            &self.control_tasks,
                            &self.shutdown,
                            &cancel,
                        )
                        .await?
                }
                other => other,
            };
            return match resolved {
                control_plane::ControlReplayOutcome::Previewed { preview } => {
                    Ok(ExternalAgentWorkspaceResult::HistoryPreview { preview })
                }
                control_plane::ControlReplayOutcome::Replayed {
                    record,
                    turns,
                    mut state,
                } => {
                    let title = state
                        .metadata
                        .title
                        .clone()
                        .or_else(|| record.title.clone())
                        .unwrap_or_else(|| format!("{} conversation", spec.name));
                    state.metadata.title = state.metadata.title.or(record.title);
                    state.metadata.updated_at = state.metadata.updated_at.or(record.updated_at);
                    if let Some((old_id, _, _, _, previous_state)) = held.as_ref() {
                        reconcile_reopened_state(&agent, previous_state, &mut state);
                        self.sync_persisted_acp_session_permissions_preserving_existing(*old_id)
                            .await;
                    }
                    let link = ExternalAgentLink {
                        native_id: native_id.clone(),
                        cwd: cwd.clone(),
                        incarnation: None,
                        resume_at: None,
                    };
                    let request = RequestId::new();
                    let import = ExternalAgentImport {
                        workspace_id,
                        agent: agent.clone(),
                        title,
                        link,
                        turns: turns.into(),
                        state,
                        replace_view: held.as_ref().map(|(id, _, _, _, _)| *id),
                    };
                    let created = persist(|| {
                        self.kernel()
                            .sessions
                            .import_external_agent(request, import.clone())
                    })
                    .await
                    .map_err(kernel_error)?;
                    self.hydrate_persisted_acp_session_permissions(
                        created.value.id,
                        workspace_id,
                        &agent,
                        &native_id,
                    )
                    .await?;
                    if held.is_none() && !record.additional_directories.is_empty() {
                        self.hydrate_reported_acp_directories(
                            created.value.id,
                            &cwd,
                            &record.additional_directories,
                        )
                        .await;
                    }
                    let session_id = created.value.id.get();
                    Ok(if access == HistoryAccess::Open {
                        ExternalAgentWorkspaceResult::Opened { session_id }
                    } else {
                        ExternalAgentWorkspaceResult::Imported { session_id }
                    })
                }
                control_plane::ControlReplayOutcome::NeedsIndexFallback(_) => {
                    Err(AppError::Config(
                        "That native conversation is not listed in this workspace.".into(),
                    ))
                }
            };
        }
        self.prepare_exclusive_external_agent_spawn(&spec).await;
        let mut client = self.spawn_external_agent_with_directories(
            spec.clone(),
            &cwd,
            &replay_context.additional_directories,
        )?;
        let outcome = async {
            let filter = if client.supports_native_archive(&cancel).await? {
                ExternalAgentArchiveFilter::All
            } else {
                ExternalAgentArchiveFilter::Unarchived
            };
            let record = match client
                .find_workspace_native(&cwd, &native_id, filter, &cancel)
                .await
            {
                Ok(Some(row)) => row.session,
                Ok(None) if filter == ExternalAgentArchiveFilter::Unarchived => {
                    self.index_import_record(&spec, &cwd, &native_id, &cancel)
                        .await?
                }
                Err(error)
                    if filter == ExternalAgentArchiveFilter::Unarchived
                        && !matches!(error, AppError::Cancelled) =>
                {
                    match self
                        .index_import_record(&spec, &cwd, &native_id, &cancel)
                        .await
                    {
                        Ok(row) => row,
                        Err(_) => return Err(error),
                    }
                }
                Ok(None) => {
                    return Err(AppError::Config(
                        "That native conversation is not listed in this workspace.".into(),
                    ));
                }
                Err(error) => return Err(error),
            };
            if let Some((id, _, _, _, _)) = &held {
                // Browsing needs the connection slot. A session/close would
                // also stop the native session's independent background work.
                self.close_idle_external_agent(*id).await;
            }
            if let HistoryAccess::Preview(before_turn) = access {
                let preview = client
                    .preview_native_history(&cwd, &native_id, &replay_context, before_turn, &cancel)
                    .await?;
                return Ok(ExternalAgentWorkspaceResult::HistoryPreview { preview });
            }
            let (turns, mut state) = client
                .replay_native(&cwd, &native_id, &replay_context, &cancel)
                .await?;
            let title = state
                .metadata
                .title
                .clone()
                .or_else(|| record.title.clone())
                .unwrap_or_else(|| format!("{} conversation", spec.name));
            state.metadata.title = state.metadata.title.or(record.title);
            state.metadata.updated_at = state.metadata.updated_at.or(record.updated_at);
            if let Some((old_id, _, _, _, previous_state)) = held.as_ref() {
                reconcile_reopened_state(&agent, previous_state, &mut state);
                self.sync_persisted_acp_session_permissions_preserving_existing(*old_id)
                    .await;
            }
            let link = ExternalAgentLink {
                native_id: native_id.clone(),
                cwd: cwd.clone(),
                incarnation: None,
                resume_at: None,
            };
            let request = RequestId::new();
            let import = ExternalAgentImport {
                workspace_id,
                agent: agent.clone(),
                title,
                link,
                turns: turns.into(),
                state,
                replace_view: held.as_ref().map(|(id, _, _, _, _)| *id),
            };
            let created = persist(|| {
                self.kernel()
                    .sessions
                    .import_external_agent(request, import.clone())
            })
            .await
            .map_err(kernel_error)?;
            self.hydrate_persisted_acp_session_permissions(
                created.value.id,
                workspace_id,
                &agent,
                &native_id,
            )
            .await?;
            if held.is_none() && !record.additional_directories.is_empty() {
                self.hydrate_reported_acp_directories(
                    created.value.id,
                    &cwd,
                    &record.additional_directories,
                )
                .await;
            }
            let session_id = created.value.id.get();
            Ok(if access == HistoryAccess::Open {
                ExternalAgentWorkspaceResult::Opened { session_id }
            } else {
                ExternalAgentWorkspaceResult::Imported { session_id }
            })
        }
        .await;
        self.record_external_agent_memo(&spec, &client);
        self.retire_external_agent_client(client).await;
        outcome
    }

    async fn hydrate_reported_acp_directories(
        &self,
        session: SessionId,
        cwd: &Path,
        reported: &[PathBuf],
    ) {
        let Ok(state) = self.state_for_session(session).await else {
            return;
        };
        let Ok(context) = self
            .execution_context_for_execution(session, &state, None)
            .await
        else {
            return;
        };
        let executor = state.executor.for_session_context_async(&context).await;
        let directories = authorized_reported_directories(&executor, cwd, reported).await;
        if directories.is_empty() {
            return;
        }
        let request = RequestId::new();
        let change = SessionConfigurationChange {
            external_agent_directories: Some(directories),
            ..Default::default()
        };
        if let Err(error) = persist(|| {
            self.kernel()
                .sessions
                .configure(request, session, change.clone())
        })
        .await
        {
            tracing::debug!(%error, "could not hydrate ACP additionalDirectories on opened view");
        }
    }

    pub(in crate::session::manager) async fn manage_external_agent_session(
        &self,
        id: i64,
        action: ExternalAgentSessionAction,
    ) -> Result<ExternalAgentSessionResult, AppError> {
        if !self.is_acp_scope() {
            return Err(AppError::Config(
                "Open the native conversation in ACP sessions.".into(),
            ));
        }
        let session = session_id(id)?;
        self.require_writable_bot_history(id).await?;
        if matches!(action, ExternalAgentSessionAction::Fork { .. }) {
            self.require_bot_branch_allowed(id).await?;
        }
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session, 0)
            .await
            .map_err(kernel_error)?;
        let configuration = &snapshot.configuration;
        let agent = configuration
            .external_agent
            .clone()
            .ok_or_else(|| AppError::Config("This session has no external agent.".into()))?;
        if super::is_mirrored_acp_subagent(configuration) {
            if matches!(action, ExternalAgentSessionAction::Status) {
                let native_status =
                    configuration
                        .agent
                        .as_ref()
                        .and_then(|agent_cfg| match agent_cfg.status {
                            agena_domain::AgentStatus::Running => Some("running".to_owned()),
                            agena_domain::AgentStatus::Failed => Some("failed".to_owned()),
                            _ => None,
                        });
                return Ok(ExternalAgentSessionResult::Status {
                    session: None,
                    native_status,
                    additional_directories: configuration.external_agent_directories.clone(),
                    capabilities: acp::AcpClient::read_only_mirror_capabilities(),
                    fork_points: Vec::new(),
                    rewind_points: Vec::new(),
                });
            }
            return Err(super::mirrored_subagent_read_only_error());
        }
        let spec = self.resolve_external_agent(&agent)?;
        let running = snapshot.summary.running_executions != 0;
        let mutation = !matches!(action, ExternalAgentSessionAction::Status);
        if mutation && (running || snapshot.summary.queued_executions != 0) {
            return Err(AppError::Config("Finish or stop the active turn and clear its queue before changing the native session.".into()));
        }
        // The execution row can become terminal before its driver has parked
        // the peer. Wait for that handoff before taking or closing the peer.
        let _execution = if mutation {
            Some(dispatch.execution.lock().await)
        } else {
            None
        };
        let state = self.state_for_session(session).await?;
        let context = self
            .execution_context_for_execution(session, &state, None)
            .await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = canonical_directory(executor.workspace_root()).await?;
        let link = configuration.native_session_link();
        if matches!(action, ExternalAgentSessionAction::Delete) && link.is_none() {
            return Ok(ExternalAgentSessionResult::Deleted);
        }
        if matches!(action, ExternalAgentSessionAction::Close) && link.is_none() {
            return Ok(ExternalAgentSessionResult::Closed);
        }
        let _permit = self.reserve_execution()?;
        let cancel = self.shutdown.child_token();
        if matches!(action, ExternalAgentSessionAction::Status) {
            let status = self
                .external_control_plane
                .query_status(
                    &spec,
                    &cwd,
                    link.as_ref()
                        .filter(|link| link.cwd == cwd)
                        .map(|link| link.native_id.as_str()),
                    running,
                    &self.control_tasks,
                    &self.shutdown,
                    &cancel,
                )
                .await?;
            let capabilities = status.capabilities;
            let mut fork_points = Vec::new();
            let mut rewind_points = Vec::new();
            if let Some(link) = link.as_ref().filter(|link| link.cwd == cwd)
                && (capabilities.fork_before_message || capabilities.rewind_before_message)
            {
                for (cursor, label) in self
                    .kernel()
                    .reader
                    .external_agent_fork_points(session, link, None)
                    .await
                    .map_err(kernel_error)?
                {
                    let point = ExternalAgentForkPoint {
                        message_id: cursor.message_id.get(),
                        label,
                    };
                    if cursor.fork && capabilities.fork_before_message {
                        fork_points.push(point.clone());
                    }
                    if cursor.rewind && capabilities.rewind_before_message {
                        rewind_points.push(point);
                    }
                }
            }
            return Ok(ExternalAgentSessionResult::Status {
                session: link.map(|link| ExternalAgentSessionInfo {
                    native_id: link.native_id,
                    cwd: link.cwd,
                    title: configuration.external_agent_state.metadata.title.clone(),
                    updated_at: configuration
                        .external_agent_state
                        .metadata
                        .updated_at
                        .clone(),
                    additional_directories: configuration.external_agent_directories.clone(),
                }),
                native_status: status.native_status,
                additional_directories: configuration.external_agent_directories.clone(),
                capabilities,
                fork_points,
                rewind_points,
            });
        }
        let native_directories = if matches!(
            action,
            ExternalAgentSessionAction::Fork { .. } | ExternalAgentSessionAction::Rewind { .. }
        ) {
            directories_for_agent(&executor, &cwd, &configuration.external_agent_directories)
                .await?
        } else {
            Vec::new()
        };
        if let ExternalAgentSessionAction::SetDirectories { directories } = &action {
            let resolved = directories_for_agent(&executor, &cwd, directories).await?;
            let can_skip_spawn = if resolved.is_empty() {
                true
            } else if let Some(capabilities) =
                self.external_control_plane.cached_capabilities(&spec)
            {
                if !capabilities.additional_directories {
                    return Err(AppError::Config(
                        "The installed agent does not support additional workspace directories over ACP."
                            .into(),
                    ));
                }
                true
            } else {
                false
            };
            if can_skip_spawn {
                self.close_idle_external_agent(session).await;
                let request = RequestId::new();
                persist(|| {
                    self.kernel().sessions.configure(
                        request,
                        session,
                        SessionConfigurationChange {
                            external_agent_directories: Some(resolved.clone()),
                            ..Default::default()
                        },
                    )
                })
                .await
                .map_err(kernel_error)?;
                self.sync_persisted_acp_session_permissions(session).await;
                return Ok(ExternalAgentSessionResult::Directories {
                    directories: resolved,
                });
            }
        }
        if matches!(
            &action,
            ExternalAgentSessionAction::Close
                | ExternalAgentSessionAction::SetTitle { .. }
                | ExternalAgentSessionAction::Delete
                | ExternalAgentSessionAction::Fork { .. }
        ) && native_directories.is_empty()
        {
            let link = link.filter(|link| link.cwd == cwd).ok_or_else(|| {
                AppError::Config(
                    "This session has no native conversation in its current workspace.".into(),
                )
            })?;
            match action {
                ExternalAgentSessionAction::Close => {
                    self.close_idle_external_agent_for_management(session).await;
                    self.external_control_plane
                        .release_native(
                            &spec,
                            &cwd,
                            &link.native_id,
                            false,
                            &self.control_tasks,
                            &self.shutdown,
                            &cancel,
                        )
                        .await?;
                    return Ok(ExternalAgentSessionResult::Closed);
                }
                ExternalAgentSessionAction::Delete => {
                    self.close_idle_external_agent(session).await;
                    self.external_control_plane
                        .release_native(
                            &spec,
                            &cwd,
                            &link.native_id,
                            true,
                            &self.control_tasks,
                            &self.shutdown,
                            &cancel,
                        )
                        .await?;
                    let request = RequestId::new();
                    persist(|| {
                        self.kernel()
                            .sessions
                            .detach_external_agent(request, session, link.clone())
                    })
                    .await
                    .map_err(kernel_error)?;
                    if let Some(workspace_id) = snapshot.metadata.workspace_id {
                        self.delete_persisted_acp_session_permissions(
                            workspace_id,
                            &agent,
                            &link.native_id,
                        )
                        .await;
                    }
                    return Ok(ExternalAgentSessionResult::Deleted);
                }
                ExternalAgentSessionAction::SetTitle { title } => {
                    let title = validated_title(title)?;
                    if !control_plane::supports_concurrent_control_plane(&spec) {
                        self.close_idle_external_agent(session).await;
                    }
                    let saved = self
                        .external_control_plane
                        .set_native_title(
                            &spec,
                            &cwd,
                            &link.native_id,
                            &title,
                            &self.control_tasks,
                            &self.shutdown,
                            &cancel,
                        )
                        .await?;
                    let request = RequestId::new();
                    persist(|| {
                        self.kernel().sessions.update_metadata(
                            request,
                            session,
                            MetadataChange {
                                title: Some(saved.clone()),
                                sync_external_agent_title: true,
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                    return Ok(ExternalAgentSessionResult::Title { title: saved });
                }
                ExternalAgentSessionAction::Fork {
                    title,
                    before_message_id,
                } => {
                    let title = title.map(validated_title).transpose()?;
                    let history = self
                        .kernel()
                        .reader
                        .history(session, None, 1)
                        .await
                        .map_err(kernel_error)?;
                    let head = history
                        .entries
                        .first()
                        .map(|entry| entry.id)
                        .ok_or_else(|| {
                            AppError::Config("Cannot fork a session without history.".into())
                        })?;
                    let before = if let Some(message_id) = before_message_id {
                        let status = self
                            .external_control_plane
                            .query_status(
                                &spec,
                                &cwd,
                                None,
                                false,
                                &self.control_tasks,
                                &self.shutdown,
                                &cancel,
                            )
                            .await?;
                        if !status.capabilities.fork_before_message {
                            return Err(AppError::Config(
                                "The installed agent does not support forking before a message over ACP."
                                    .into(),
                            ));
                        }
                        let message = entry_id(message_id)?;
                        let (cursor, _) = self
                            .kernel()
                            .reader
                            .external_agent_fork_points(session, &link, Some(message))
                            .await
                            .map_err(kernel_error)?
                            .into_iter()
                            .find(|(cursor, _)| cursor.fork)
                            .ok_or_else(|| {
                                AppError::Config(
                                    "That message has no native fork point in this conversation. See native session status for available messages."
                                        .into(),
                                )
                            })?;
                        Some(cursor)
                    } else {
                        if configuration.external_agent_resume.is_none()
                            && link
                                .resume_at
                                .as_ref()
                                .is_none_or(|anchor| anchor.tail != Some(head))
                        {
                            return Err(AppError::Config(
                                "The current transcript is not aligned with a retained native continuation."
                                    .into(),
                            ));
                        }
                        None
                    };
                    let mut fork_ctx = self
                        .external_agent_session_context(
                            &agent,
                            session,
                            &executor,
                            &state,
                            &context,
                            native_directories,
                        )
                        .await;
                    fork_ctx
                        .selected_options
                        .clone_from(&configuration.external_agent_selection);
                    if !control_plane::supports_concurrent_control_plane(&spec) {
                        self.close_idle_external_agent(session).await;
                    }
                    let (new_id, capabilities) = self
                        .external_control_plane
                        .fork_native(
                            &spec,
                            &cwd,
                            &link.native_id,
                            before
                                .as_ref()
                                .and_then(|cursor| cursor.cursor_id.as_deref()),
                            &fork_ctx,
                            &self.control_tasks,
                            &self.shutdown,
                            &cancel,
                        )
                        .await?;
                    let request = RequestId::new();
                    let through = before.as_ref().map_or(head, |cursor| cursor.message_id);
                    let fork = ExternalAgentFork {
                        expected_membership: snapshot.metadata.membership_generation,
                        expected_head: head,
                        expected_agent: agent.clone(),
                        expected_native: link,
                        before,
                        new_native_id: new_id.clone(),
                        title,
                        conversation_mode: None,
                    };
                    let result = persist(|| {
                        self.kernel().sessions.fork_external_agent(
                            request,
                            session,
                            through,
                            fork.clone(),
                        )
                    })
                    .await
                    .map_err(kernel_error);
                    if result.is_err() {
                        if capabilities.delete {
                            let _ = self
                                .external_control_plane
                                .release_native(
                                    &spec,
                                    &cwd,
                                    &new_id,
                                    true,
                                    &self.control_tasks,
                                    &self.shutdown,
                                    &cancel,
                                )
                                .await;
                        } else if capabilities.close {
                            let _ = self
                                .external_control_plane
                                .release_native(
                                    &spec,
                                    &cwd,
                                    &new_id,
                                    false,
                                    &self.control_tasks,
                                    &self.shutdown,
                                    &cancel,
                                )
                                .await;
                        }
                    } else if capabilities.close {
                        let _ = self
                            .external_control_plane
                            .release_native(
                                &spec,
                                &cwd,
                                &new_id,
                                false,
                                &self.control_tasks,
                                &self.shutdown,
                                &cancel,
                            )
                            .await;
                    }
                    let forked = result?;
                    self.sync_persisted_acp_session_permissions(forked.value.id)
                        .await;
                    return Ok(ExternalAgentSessionResult::Forked {
                        session_id: forked.value.id.get(),
                    });
                }
                _ => unreachable!(),
            }
        }
        let invalidates_control_plane =
            !matches!(action, ExternalAgentSessionAction::SetDirectories { .. });
        self.prepare_exclusive_external_agent_spawn(&spec).await;
        let mut client =
            self.spawn_external_agent_with_directories(spec.clone(), &cwd, &native_directories)?;
        if matches!(action, ExternalAgentSessionAction::Delete) {
            // Claude v1 maps Delete to Archive on legacy AIR connections.
            client.use_plain_delete();
        }
        let outcome = async {
            let capabilities = client.lifecycle_capabilities(&cancel).await?;
            if let ExternalAgentSessionAction::SetDirectories { directories } = action {
                let directories = directories_for_agent(&executor, &cwd, &directories).await?;
                if !directories.is_empty() && !capabilities.additional_directories {
                    return Err(AppError::Config("The installed agent does not support additional workspace directories over ACP.".into()));
                }
                self.close_idle_external_agent(session).await;
                let request = RequestId::new();
                persist(|| {
                    self.kernel().sessions.configure(request, session, SessionConfigurationChange {
                        external_agent_directories: Some(directories.clone()),
                        ..Default::default()
                    })
                }).await.map_err(kernel_error)?;
                self.sync_persisted_acp_session_permissions(session).await;
                return Ok(ExternalAgentSessionResult::Directories { directories });
            }
            let link = link.filter(|link| link.cwd == cwd).ok_or_else(|| {
                AppError::Config("This session has no native conversation in its current workspace.".into())
            })?;
            match action {
                ExternalAgentSessionAction::Close => {
                    if capabilities.close {
                        self.close_idle_external_agent_for_management(session).await;
                    }
                    client.release_native(&link.native_id, false, &cancel).await?;
                    Ok(ExternalAgentSessionResult::Closed)
                }
                ExternalAgentSessionAction::Delete => {
                    if capabilities.delete {
                        self.close_idle_external_agent(session).await;
                    }
                    client.release_native(&link.native_id, true, &cancel).await?;
                    let request = RequestId::new();
                    persist(|| self.kernel().sessions.detach_external_agent(request, session, link.clone()))
                        .await.map_err(kernel_error)?;
                    if let Some(workspace_id) = snapshot.metadata.workspace_id {
                        self.delete_persisted_acp_session_permissions(
                            workspace_id,
                            &agent,
                            &link.native_id,
                        )
                        .await;
                    }
                    Ok(ExternalAgentSessionResult::Deleted)
                }
                ExternalAgentSessionAction::SetTitle { title } => {
                    let title = validated_title(title)?;
                    if capabilities.title {
                        self.close_idle_external_agent(session).await;
                    }
                    let title = client.set_native_title(&link.native_id, &title, &cancel).await?;
                    let request = RequestId::new();
                    persist(|| self.kernel().sessions.update_metadata(request, session, MetadataChange {
                        title: Some(title.clone()),
                        sync_external_agent_title: true,
                        ..Default::default()
                    })).await.map_err(kernel_error)?;
                    Ok(ExternalAgentSessionResult::Title { title })
                }
                ExternalAgentSessionAction::Rewind { before_message_id } => {
                    if !capabilities.rewind_before_message {
                        return Err(AppError::Config("The installed agent does not offer native rewind over this ACP connection.".into()));
                    }
                    let message = entry_id(before_message_id)?;
                    self.close_idle_external_agent(session).await;
                    let (before, _) = self.kernel().reader.external_agent_fork_points(session, &link, Some(message))
                        .await.map_err(kernel_error)?.into_iter().find(|(cursor, _)| cursor.rewind).ok_or_else(|| {
                            AppError::Config("That message has no native rewind point. Reopen the native history to refresh available positions.".into())
                        })?;
                    let cursor = before.cursor_id.as_deref().ok_or_else(|| AppError::Internal("Missing native rewind cursor.".into()))?;
                    let context = self.external_agent_session_context(&agent, session, &executor, &state, &context, native_directories).await;
                    client.rewind_native(&cwd, &link.native_id, cursor, &context, &cancel).await?;
                    let rewind = agena_storage::kernel::ExternalAgentRewind {
                        expected_membership: snapshot.metadata.membership_generation,
                        expected_native: link,
                        before,
                        replacement_native_id: None,
                    };
                    let request = RequestId::new();
                    persist(|| self.kernel().sessions.rewind_external_agent(request, session, rewind.clone()))
                        .await.map_err(kernel_error)?;
                    Ok(ExternalAgentSessionResult::Rewound { session_id: id })
                }
                ExternalAgentSessionAction::Fork { title, before_message_id } => {
                    let title = title.map(validated_title).transpose()?;
                    let history = self.kernel().reader.history(session, None, 1).await.map_err(kernel_error)?;
                    let head = history.entries.first().map(|entry| entry.id).ok_or_else(|| {
                        AppError::Config("Cannot fork a session without history.".into())
                    })?;
                    let before = if let Some(message_id) = before_message_id {
                        if !capabilities.fork_before_message {
                            return Err(AppError::Config("The installed agent does not support forking before a message over ACP.".into()));
                        }
                        let message = entry_id(message_id)?;
                        let (cursor, _) = self.kernel().reader.external_agent_fork_points(session, &link, Some(message))
                            .await.map_err(kernel_error)?.into_iter().find(|(cursor, _)| cursor.fork).ok_or_else(|| {
                                AppError::Config("That message has no native fork point in this conversation. See native session status for available messages.".into())
                            })?;
                        Some(cursor)
                    } else {
                        if configuration.external_agent_resume.is_none()
                            && link.resume_at.as_ref().is_none_or(|anchor| anchor.tail != Some(head))
                        {
                            return Err(AppError::Config("The current transcript is not aligned with a retained native continuation.".into()));
                        }
                        None
                    };
                    let mut context = self.external_agent_session_context(&agent, session, &executor, &state, &context, native_directories).await;
                    context.selected_options.clone_from(&configuration.external_agent_selection);
                    if capabilities.fork {
                        self.close_idle_external_agent(session).await;
                    }
                    let new_id = client.fork_native(
                        &cwd, &link.native_id, before.as_ref().and_then(|cursor| cursor.cursor_id.as_deref()), &context, &cancel,
                    ).await?;
                    let request = RequestId::new();
                    let through = before.as_ref().map_or(head, |cursor| cursor.message_id);
                    let fork = ExternalAgentFork {
                        expected_membership: snapshot.metadata.membership_generation,
                        expected_head: head,
                        expected_agent: agent.clone(),
                        expected_native: link,
                        before,
                        new_native_id: new_id.clone(),
                        title,
                        conversation_mode: None,
                    };
                    let result = persist(|| self.kernel().sessions.fork_external_agent(request, session, through, fork.clone()))
                        .await.map_err(kernel_error);
                    if result.is_err() {
                        if capabilities.delete {
                            let _ = client.release_native(&new_id, true, &cancel).await;
                        } else if capabilities.close {
                            let _ = client.release_native(&new_id, false, &cancel).await;
                        }
                    } else if capabilities.close {
                        let _ = client.release_native(&new_id, false, &cancel).await;
                    }
                    let forked = result?;
                    self.sync_persisted_acp_session_permissions(forked.value.id)
                        .await;
                    Ok(ExternalAgentSessionResult::Forked { session_id: forked.value.id.get() })
                }
                ExternalAgentSessionAction::Status | ExternalAgentSessionAction::SetDirectories { .. } => unreachable!(),
            }
        }.await;
        self.record_external_agent_memo(&spec, &client);
        self.retire_external_agent_client(client).await;
        if invalidates_control_plane && outcome.is_ok() {
            let evict_process = !control_plane::supports_concurrent_control_plane(&spec);
            self.invalidate_external_agent_control_plane(&agent, evict_process)
                .await;
        }
        outcome
    }

    /// Best-effort native fork-before-message for in-place rewinds on ACP agents
    /// (such as Antigravity) that support per-turn `session/fork` but do not
    /// advertise an in-place `_session/rewind` RPC.
    ///
    /// Returns `Some(ExternalAgentRewind)` carrying the newly forked native
    /// session ID so the rewound Agena session seamlessly switches to a clean
    /// native conversation without the withdrawn turn(s). Returns `None` when no
    /// native fork cursor exists (e.g. rewinding the first turn) or when native
    /// forking is unavailable, allowing the caller to fall back to local
    /// truncation + unlink.
    /// Forks a linked external-agent conversation into a `ConversationMode::Btw`
    /// or `ConversationMode::Side` child session via ACP `session/fork` so
    /// secondary conversations can run independently without disturbing the parent turn.
    pub(in crate::session::manager) async fn fork_external_agent_conversation(
        &self,
        session: SessionId,
        title: Option<String>,
        conversation_mode: agena_domain::ConversationMode,
    ) -> Result<Session, AppError> {
        let command_label = match conversation_mode {
            agena_domain::ConversationMode::Btw => "/btw",
            agena_domain::ConversationMode::Side => "/side",
        };
        let title = title.map(validated_title).transpose()?;
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session, 0)
            .await
            .map_err(kernel_error)?;
        let configuration = &snapshot.configuration;
        let agent = configuration.external_agent.clone().ok_or_else(|| {
            AppError::Config("This session is not linked to an external agent.".into())
        })?;
        let link = configuration.native_session_link().ok_or_else(|| {
            AppError::Config(format!(
                "Send a message in this conversation before starting a {command_label} conversation."
            ))
        })?;
        let history = self
            .kernel()
            .reader
            .history(session, None, 1)
            .await
            .map_err(kernel_error)?;
        let head = history
            .entries
            .first()
            .map(|entry| entry.id)
            .ok_or_else(|| {
                AppError::Config(format!(
                    "Send a message in this conversation before starting a {command_label} conversation."
                ))
            })?;
        let spec = self.resolve_external_agent(&agent)?;
        let state = self.state_for_session(session).await?;
        let context = self
            .execution_context_for_execution(session, &state, None)
            .await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = self.session_external_agent_cwd(&executor).await?;
        if link.cwd != cwd {
            return Err(AppError::Config(format!(
                "This session's workspace directory changed; {command_label} cannot fork the linked native conversation."
            )));
        }
        let native_directories =
            directories_for_agent(&executor, &cwd, &configuration.external_agent_directories)
                .await?;
        let mut fork_ctx = self
            .external_agent_session_context(
                &agent,
                session,
                &executor,
                &state,
                &context,
                native_directories.clone(),
            )
            .await;
        fork_ctx
            .selected_options
            .clone_from(&configuration.external_agent_selection);
        let cancel = self.shutdown.child_token();

        let (new_id, capabilities) = if control_plane::supports_concurrent_control_plane(&spec) {
            self.external_control_plane
                .fork_native(
                    &spec,
                    &cwd,
                    &link.native_id,
                    None,
                    &fork_ctx,
                    &self.control_tasks,
                    &self.shutdown,
                    &cancel,
                )
                .await?
        } else {
            self.prepare_exclusive_external_agent_spawn(&spec).await;
            let mut client = self.spawn_external_agent_with_directories(
                spec.clone(),
                &cwd,
                &native_directories,
            )?;
            let forked = async {
                let capabilities = client.lifecycle_capabilities(&cancel).await?;
                if !capabilities.fork {
                    return Err(AppError::Config(format!(
                        "The installed agent does not support {command_label} over ACP (session/fork unavailable)."
                    )));
                }
                let new_id = client
                    .fork_native(&cwd, &link.native_id, None, &fork_ctx, &cancel)
                    .await?;
                Ok::<_, AppError>((new_id, capabilities))
            }
            .await;
            self.record_external_agent_memo(&spec, &client);
            self.retire_external_agent_client(client).await;
            forked?
        };

        let request = RequestId::new();
        let fork = ExternalAgentFork {
            expected_membership: snapshot.metadata.membership_generation,
            expected_head: head,
            expected_agent: agent.clone(),
            expected_native: link,
            before: None,
            new_native_id: new_id.clone(),
            title,
            conversation_mode: Some(conversation_mode),
        };
        let result = persist(|| {
            self.kernel()
                .sessions
                .fork_external_agent(request, session, head, fork.clone())
        })
        .await
        .map_err(kernel_error);

        let release_delete = result.is_err() && capabilities.delete;
        if release_delete || capabilities.close {
            let _ = self
                .external_control_plane
                .release_native(
                    &spec,
                    &cwd,
                    &new_id,
                    release_delete,
                    &self.control_tasks,
                    &self.shutdown,
                    &cancel,
                )
                .await;
        }
        let forked = result?;
        self.sync_persisted_acp_session_permissions(forked.value.id)
            .await;
        self.get_session(forked.value.id.get()).await
    }

    pub(in crate::session::manager) async fn try_fork_external_agent_for_rewind(
        &self,
        session: SessionId,
        message: EntryId,
    ) -> Option<agena_storage::kernel::ExternalAgentRewind> {
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session, 0)
            .await
            .ok()?;
        let expected_membership = snapshot.metadata.membership_generation;
        let configuration = &snapshot.configuration;
        let agent = configuration.external_agent.clone()?;
        let link = configuration.native_session_link()?;
        let spec = self.resolve_external_agent(&agent).ok()?;
        let state = self.state_for_session(session).await.ok()?;
        let context = self
            .execution_context_for_execution(session, &state, None)
            .await
            .ok()?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = self.session_external_agent_cwd(&executor).await.ok()?;
        if link.cwd != cwd {
            return None;
        }
        let (cursor, _) = self
            .kernel()
            .reader
            .external_agent_fork_points(session, &link, Some(message))
            .await
            .ok()?
            .into_iter()
            .find(|(cursor, _)| cursor.fork && cursor.cursor_id.is_some())?;
        let native_directories =
            directories_for_agent(&executor, &cwd, &configuration.external_agent_directories)
                .await
                .ok()?;
        let cancel = self.shutdown.child_token();
        self.prepare_exclusive_external_agent_spawn(&spec).await;
        let mut client = self
            .spawn_external_agent_with_directories(spec.clone(), &cwd, &native_directories)
            .ok()?;
        let outcome = async {
            let capabilities = client.lifecycle_capabilities(&cancel).await?;
            if !capabilities.fork_before_message {
                return Ok::<_, AppError>(None);
            }
            if capabilities.fork {
                self.close_idle_external_agent(session).await;
            }
            let mut session_context = self
                .external_agent_session_context(
                    &agent,
                    session,
                    &executor,
                    &state,
                    &context,
                    native_directories,
                )
                .await;
            session_context
                .selected_options
                .clone_from(&configuration.external_agent_selection);
            let new_id = client
                .fork_native(
                    &cwd,
                    &link.native_id,
                    cursor.cursor_id.as_deref(),
                    &session_context,
                    &cancel,
                )
                .await?;
            if capabilities.close {
                let _ = client.release_native(&new_id, false, &cancel).await;
            }
            Ok(Some(agena_storage::kernel::ExternalAgentRewind {
                expected_membership,
                expected_native: link,
                before: cursor,
                replacement_native_id: Some(new_id),
            }))
        }
        .await;
        self.record_external_agent_memo(&spec, &client);
        self.retire_external_agent_client(client).await;
        match outcome {
            Ok(Some(rewind)) => {
                let evict_process = !control_plane::supports_concurrent_control_plane(&spec);
                self.invalidate_external_agent_control_plane(&agent, evict_process)
                    .await;
                Some(rewind)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(
                    agent = agent.id(),
                    %error,
                    "native fork-backed rewind unavailable; falling back to local truncate"
                );
                None
            }
        }
    }
    pub(super) async fn external_agent_session_context(
        &self,
        agent: &ExternalAgent,
        session: SessionId,
        executor: &ToolExecutor,
        state: &ExecutionState,
        context: &crate::session::model::SessionExecutionContext,
        additional_directories: Vec<PathBuf>,
    ) -> acp::SessionContext {
        let system_prompt = self
            .external_agent_system_prompt(executor, state, context, agent, session, None)
            .await
            .text;
        acp::SessionContext {
            system_prompt,
            additional_directories,
            ..Default::default()
        }
    }
}

fn invalid_native_string(value: &str) -> bool {
    value.trim().is_empty() || value.len() > 4096 || value.chars().any(char::is_control)
}

fn validated_title(title: String) -> Result<String, AppError> {
    let title = title.trim();
    if invalid_native_string(title) {
        return Err(AppError::Config(
            "Enter a non-empty conversation title.".into(),
        ));
    }
    Ok(title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::{ExternalAgentCommand, ExternalAgentOptionKind};

    fn sample_options(
        model: &str,
        thought: &str,
        mode: &str,
    ) -> Vec<agena_domain::ExternalAgentOption> {
        super::super::options::config_options(&json!({
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": model,
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"}
                    ]
                },
                {
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": thought,
                    "options": [
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                },
                {
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": mode,
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": "plan", "name": "Plan"}
                    ]
                }
            ]
        }))
    }

    #[test]
    fn reconcile_reopened_state_preserves_antigravity_values_and_survives_degraded_replay() {
        let previous = ExternalAgentState {
            options: sample_options("gemini-4-neon", "xhigh", "plan"),
            commands: vec![ExternalAgentCommand {
                name: "compact".into(),
                description: "Compact".into(),
                argument_hint: None,
                skill: false,
                skill_inline: false,
                skill_path: None,
            }],
            ..Default::default()
        };

        // Healthy Antigravity replay resets to built-in `high` / `default`; reopen preserves `xhigh` / `plan`.
        let mut healthy_replayed = ExternalAgentState {
            options: sample_options("gemini-4-neon", "high", "default"),
            commands: previous.commands.clone(),
            ..Default::default()
        };
        reconcile_reopened_state(
            &ExternalAgent::Antigravity,
            &previous,
            &mut healthy_replayed,
        );
        fn value(state: &ExternalAgentState, kind: ExternalAgentOptionKind) -> Option<&str> {
            state
                .options
                .iter()
                .find(|option| option.kind == kind)
                .map(|option| option.current_value.as_str())
        }
        assert_eq!(
            value(&healthy_replayed, ExternalAgentOptionKind::Model),
            Some("gemini-4-neon")
        );
        assert_eq!(
            value(&healthy_replayed, ExternalAgentOptionKind::ThoughtLevel),
            Some("xhigh")
        );
        assert_eq!(
            value(&healthy_replayed, ExternalAgentOptionKind::Mode),
            Some("plan")
        );

        // Degraded Antigravity replay (only `mode`, no `model`, no commands) preserves prior model/thought & commands.
        let mut degraded_replayed = ExternalAgentState {
            options: super::super::options::config_options(&json!({
                "configOptions": [{
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "default",
                    "options": [{"value": "default", "name": "Default"}]
                }]
            })),
            ..Default::default()
        };
        reconcile_reopened_state(
            &ExternalAgent::Antigravity,
            &previous,
            &mut degraded_replayed,
        );
        assert_eq!(
            value(&degraded_replayed, ExternalAgentOptionKind::Model),
            Some("gemini-4-neon")
        );
        assert_eq!(
            value(&degraded_replayed, ExternalAgentOptionKind::ThoughtLevel),
            Some("xhigh")
        );
        assert_eq!(degraded_replayed.commands.len(), 1);
    }
}
