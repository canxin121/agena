//! Business operations on immutable membership and bounded configuration.
use super::*;
use agena_domain::SessionRelationKind;

/// Keep the storage boundary safe for programmatic callers and archive imports,
/// which do not necessarily pass through a transport's configuration decoder.
pub(super) fn normalize_configuration_permissions(
    configuration: &mut SessionConfiguration,
) -> Result<()> {
    for (field, permission) in [
        ("session.permission", &mut configuration.permission),
        (
            "session.permission_ceiling",
            &mut configuration.permission_ceiling,
        ),
    ] {
        if let Some(path) = permission.path.as_mut() {
            path.normalize_rules()
                .map_err(|reason| invalid(format!("{field}: {reason}")))?;
        }
        if let Some(tools) = permission.tools.take() {
            tools
                .validate_aliases()
                .map_err(|reason| invalid(format!("{field}: {reason}")))?;
            permission.tools = Some(tools.normalized());
        }
    }
    for (index, permission) in configuration
        .permission_ceiling_layers
        .iter_mut()
        .enumerate()
    {
        if let Some(path) = permission.path.as_mut() {
            path.normalize_rules().map_err(|reason| {
                invalid(format!(
                    "session.permission_ceiling_layers[{index}]: {reason}"
                ))
            })?;
        }
    }
    Ok(())
}

pub(super) async fn configuration(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<SessionConfiguration> {
    let row=sqlx::query("SELECT configuration_json,parent_session_id,relation_kind FROM agena_sessions WHERE id=? AND deleted_at_ms IS NULL").bind(session.get()).fetch_optional(connection).await.map_err(sql_error)?.ok_or_else(||KernelError::NotFound("session".into()))?;
    let mut config: SessionConfiguration =
        decode(row.try_get("configuration_json").map_err(storage)?)?;
    config.parent_session_id = row
        .try_get::<Option<i64>, _>("parent_session_id")
        .map_err(storage)?
        .map(SessionId::try_from)
        .transpose()
        .map_err(storage)?;
    config.relation_kind =
        SessionRelationKind::parse(row.try_get("relation_kind").map_err(storage)?)
            .ok_or_else(|| storage("invalid session relation"))?;
    Ok(config)
}
/// Changing identity and policy waits until the current run and its queued
/// requests finish. Checking in the transaction closes the validation/write race.
pub(super) async fn validate_profile_change(
    connection: &mut SqliteConnection,
    session: SessionId,
    old: &Option<String>,
    new: &Option<String>,
) -> Result<()> {
    if old == new {
        return Ok(());
    }
    if let Some(name) = new {
        agena_prompt_layers::FragmentId::parse(name)
            .map_err(|error| invalid(format!("invalid agent profile: {error}")))?;
    }
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running')) OR EXISTS(SELECT 1 FROM agena_interactions WHERE session_id=? AND decision_json IS NULL)")
        .bind(session.get()).bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
    if busy {
        return Err(KernelError::Conflict("finish or stop the current run and clear its queued requests before changing the agent profile".into()));
    }
    Ok(())
}

async fn configure(
    connection: &mut SqliteConnection,
    session: SessionId,
    change: &SessionConfigurationChange,
) -> Result<Mutation> {
    let original = configuration(connection, session).await?;
    let mut next = original.clone();
    if let Some(title_state) = &change.title_state {
        next.title_state = title_state.clone();
    }
    if let Some(paused) = change.message_queue_paused {
        next.message_queue_paused = paused;
    }
    if let Some(parent) = change.parent_session_id
        && original.parent_session_id != Some(parent)
    {
        let entries: i64 = sqlx::query_scalar(
            "SELECT entry_count FROM agena_session_statistics WHERE session_id=?",
        )
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        let has_children: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agena_sessions WHERE parent_session_id=?)",
        )
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        if entries != 0 || has_children || original.parent_session_id.is_some() || parent == session
        {
            return Err(KernelError::Conflict(
                "parent is immutable after creation".into(),
            ));
        }
        let own = reads::metadata(connection, session).await?;
        let parent_meta = reads::metadata(connection, parent).await?;
        if own.workspace_id != parent_meta.workspace_id {
            return Err(KernelError::Ownership);
        }
        let row = sqlx::query(
            "SELECT COALESCE(root_session_id,id) AS root,depth FROM agena_sessions WHERE id=?",
        )
        .bind(parent.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        sqlx::query(
            "UPDATE agena_sessions SET parent_session_id=?,root_session_id=?,depth=? WHERE id=?",
        )
        .bind(parent.get())
        .bind(row.try_get::<i64, _>("root").map_err(storage)?)
        .bind(row.try_get::<i64, _>("depth").map_err(storage)? + 1)
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
        next.parent_session_id = Some(parent);
    }
    if let Some(relation) = change.relation_kind
        && original.relation_kind != relation
    {
        let entries: i64 = sqlx::query_scalar(
            "SELECT entry_count FROM agena_session_statistics WHERE session_id=?",
        )
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        if entries != 0
            || (relation == SessionRelationKind::Root && next.parent_session_id.is_some())
            || (relation != SessionRelationKind::Root && next.parent_session_id.is_none())
        {
            return Err(KernelError::Conflict(
                "invalid or immutable relation".into(),
            ));
        }
        next.relation_kind = relation;
    }
    if let Some(agent) = change.external_agent.as_ref()
        && original.external_agent.as_ref() != Some(agent)
    {
        let metadata = reads::metadata(connection, session).await?;
        let has_history: bool = sqlx::query_scalar(
            "SELECT entry_count>0 FROM agena_session_statistics WHERE session_id=?",
        )
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        if metadata.workspace_id.is_none() || has_history || original.external_agent.is_some() {
            return Err(invalid(
                "the external agent is fixed when a project session is created",
            ));
        }
        next.external_agent = Some(agent.clone());
    }
    if let Some(link) = &change.external_agent_link {
        let agent = next
            .external_agent
            .clone()
            .ok_or_else(|| invalid("this session has no external agent"))?;
        super::external_agent::validate_link(link)?;
        super::external_agent::require_idle(connection, session).await?;
        let metadata = reads::metadata(connection, session).await?;
        let workspace = metadata.workspace_id.ok_or(KernelError::Ownership)?;
        if original.native_session_link().is_some() {
            return Err(KernelError::Conflict(
                "session is already linked to a native conversation".into(),
            ));
        }
        if super::external_agent::existing_link(connection, workspace, agent, link)
            .await?
            .is_some_and(|owner| owner != session)
        {
            return Err(KernelError::Conflict(
                "this native conversation is already linked".into(),
            ));
        }
        next.external_agent_link = Some(link.clone());
    }
    if let Some(selection) = &change.external_agent_selection {
        if next.external_agent.is_none() {
            return Err(invalid("this session has no external agent"));
        }
        if original.external_agent_selection != selection.expected {
            return Err(KernelError::Conflict(
                "external agent options changed while they were being checked".into(),
            ));
        }
        next.external_agent_selection = selection.selection.clone();
    }
    if let Some(options) = &change.external_agent_options {
        if next.external_agent.is_none() {
            return Err(invalid("this session has no external agent"));
        }
        next.external_agent_state.options = options.clone();
        super::external_agent::bound_configuration_state(&mut next)?;
    }
    if let Some(directories) = &change.external_agent_directories {
        if next.external_agent.is_none()
            || directories.len() > 16
            || directories.iter().any(|path| !path.is_absolute())
        {
            return Err(invalid("invalid external agent workspace directories"));
        }
        super::external_agent::require_idle(connection, session).await?;
        next.external_agent_directories.clone_from(directories);
    }
    if let Some(value) = &change.conversation {
        next.conversation = value.clone();
    }
    if let Some(value) = &change.prompts {
        next.prompts = value.clone();
    }
    if let Some(value) = &change.profile {
        validate_profile_change(connection, session, &original.profile, value).await?;
        next.profile = value.clone();
    }
    if let Some(value) = &change.selection_defaults
        && original.selection_defaults != *value
    {
        let entries: i64 = sqlx::query_scalar(
            "SELECT entry_count FROM agena_session_statistics WHERE session_id=?",
        )
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        if entries != 0 || !original.selection_defaults.is_empty() {
            return Err(KernelError::Conflict(
                "inherited selection defaults are immutable after creation".into(),
            ));
        }
        next.selection_defaults = value.clone();
    }
    if let Some(owner) = &change.owner {
        if original.owner.is_some() || owner.is_none() {
            // Ownership is assigned once, when the conversation is created.
            // Letting it change hands would silently move a Bot's history.
            if original.owner != *owner {
                return Err(KernelError::Conflict(
                    "conversation ownership is immutable after creation".into(),
                ));
            }
        } else {
            let count: i64 = sqlx::query_scalar(
                "SELECT entry_count FROM agena_session_statistics WHERE session_id=?",
            )
            .bind(session.get())
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
            if count > 0 {
                return Err(KernelError::Conflict(
                    "conversation ownership cannot be assigned to a conversation with history"
                        .into(),
                ));
            }
            next.owner = owner.clone();
        }
    }
    if let Some(value) = &change.permission {
        next.permission = value.clone();
    }
    if let Some(value) = &change.permission_profile {
        next.permission_profile = value.clone();
    }
    if let Some(value) = &change.permission_ceiling {
        if !original.permission_ceiling.is_empty() && &original.permission_ceiling != value {
            return Err(KernelError::Conflict(
                "delegated permission ceiling is immutable".into(),
            ));
        }
        next.permission_ceiling = value.clone();
    }
    if let Some(value) = &change.permission_ceiling_layers {
        if value.len() < original.permission_ceiling_layers.len() {
            return Err(KernelError::Conflict(
                "delegated permission ceiling layers cannot be removed".into(),
            ));
        }
        for (existing, replacement) in original.permission_ceiling_layers.iter().zip(value) {
            // Serialize to preserve ordered permission rule precedence.
            if encode(existing)? != encode(replacement)? {
                return Err(KernelError::Conflict(
                    "delegated permission ceiling layers are immutable".into(),
                ));
            }
        }
        next.permission_ceiling_layers = value.clone();
    }
    if let Some(authority) = &change.channel_authority {
        if original
            .channel_authority
            .as_ref()
            .is_some_and(|old| old != authority)
        {
            return Err(KernelError::Conflict(
                "channel authority is immutable; role changes require a fresh scoped session"
                    .into(),
            ));
        }
        if original.channel_authority.is_none() {
            let count: i64 = sqlx::query_scalar(
                "SELECT entry_count FROM agena_session_statistics WHERE session_id=?",
            )
            .bind(session.get())
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
            if count > 0 {
                return Err(KernelError::Conflict(
                    "channel authority cannot be retrofitted onto an existing conversation".into(),
                ));
            }
        }
        next.channel_authority = Some(authority.clone());
    }
    if let Some(value) = &change.capability_denied_tool_names {
        if !original.capability_denied_tool_names.is_subset(value) {
            return Err(KernelError::Conflict(
                "capability denials cannot be removed".into(),
            ));
        }
        next.capability_denied_tool_names = value.clone();
    }
    if let Some(value) = &change.effective_workspace_root {
        next.effective_workspace_root = value.clone();
    }
    if let Some(value) = &change.working_directory {
        if value.as_ref().is_some_and(|path| {
            path.as_os_str().is_empty()
                || path.to_str().is_none_or(|path| path.len() > 4096)
                || !path.components().all(|part| matches!(part, std::path::Component::Normal(_)))
        }) {
            return Err(invalid("working directory must be a path relative to the project workspace"));
        }
        next.working_directory = value.clone();
    }
    match &change.worktree {
        Some(SessionWorktreeChange::Attach(worktree)) => {
            if original.worktree.is_some()
                || !worktree.path.is_absolute()
                || !worktree.source.is_absolute()
                || worktree.source.starts_with(&worktree.path)
                || next.effective_workspace_root.as_ref() != Some(&worktree.path)
                || next.owner.is_some()
                || next.channel_authority.is_some()
            {
                return Err(invalid("invalid session worktree ownership"));
            }
            let path = worktree.path.to_str().ok_or_else(|| invalid("worktree path is not UTF-8"))?;
            let checkout_root = match &worktree.provider {
                SessionWorktreeProvider::Git { repository_paths: Some(paths), .. } => {
                    let source = worktree.source.strip_prefix(&paths.source_root)
                        .ok().filter(|relative| !relative.as_os_str().is_empty());
                    if !paths.source_root.is_absolute()
                        || !paths.checkout_root.is_absolute()
                        || source.is_none()
                        || source != worktree.path.strip_prefix(&paths.checkout_root).ok()
                    {
                        return Err(invalid("invalid session worktree repository roots"));
                    }
                    paths.checkout_root.to_str().ok_or_else(|| invalid("worktree path is not UTF-8"))?
                }
                _ => path,
            };
            let occupied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agena_sessions WHERE deleted_at_ms IS NULL AND (json_extract(configuration_json,'$.worktree.path') IN (?,?) OR json_extract(configuration_json,'$.worktree.provider.repository_paths.checkout_root') IN (?,?)))",
            )
            .bind(path)
            .bind(checkout_root)
            .bind(path)
            .bind(checkout_root)
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
            if occupied {
                return Err(KernelError::Conflict("the worktree already belongs to another session".into()));
            }
            next.worktree = Some(worktree.clone());
        }
        Some(SessionWorktreeChange::Release) => {
            if let Some(worktree) = next.worktree.take() {
                next.effective_workspace_root = Some(worktree.source);
            }
        }
        None => {
            if let Some(worktree) = &next.worktree
                && next.effective_workspace_root.as_ref() != Some(&worktree.path)
            {
                return Err(invalid("release the session's worktree before moving its workspace"));
            }
        }
    }
    if let Some(value) = &change.team_name {
        if let Some(name) = value {
            let trimmed = name.trim();
            if trimmed.is_empty()
                || trimmed.len() > 128
                || trimmed
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
            {
                return Err(invalid(
                    "team_name must be 1..=128 non-control characters without path separators",
                ));
            }
            next.team_name = Some(trimmed.to_owned());
        } else {
            next.team_name = None;
        }
    }
    if let Some(value) = &change.task_list_id {
        if let Some(id) = value {
            let trimmed = id.trim();
            if trimmed.is_empty()
                || trimmed.len() > 128
                || trimmed
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
            {
                return Err(invalid(
                    "task_list_id must be 1..=128 non-control characters without path separators",
                ));
            }
            next.task_list_id = Some(trimmed.to_owned());
        } else {
            next.task_list_id = None;
        }
    }
    if let Some(value) = &change.pending_model_switch_context {
        if let Some(context) = value
            && (context.text.trim().is_empty() || context.text.len() > 16 * 1024)
        {
            return Err(invalid(
                "pending model switch context must contain 1..=16384 bytes",
            ));
        }
        next.pending_model_switch_context = value.clone();
    }
    if let Some(value) = &change.agent {
        if original.agent.is_some() && value.is_none() {
            return Err(KernelError::Conflict(
                "agent identity cannot be removed".into(),
            ));
        }
        if let Some(agent) = value
            && (next.relation_kind != SessionRelationKind::Subagent
                || next.parent_session_id.is_none()
                || !agent.valid_identity())
        {
            return Err(invalid("invalid agent identity"));
        }
        if let (Some(old), Some(new)) = (&original.agent, value)
            && (old.name != new.name
                || old.cordis.as_ref().map(|identity| {
                    (&identity.provider, &identity.label, &identity.reserved_id)
                }) != new.cordis.as_ref().map(|identity| {
                    (&identity.provider, &identity.label, &identity.reserved_id)
                })
                || old.assignment != new.assignment
                || (old.started_at_ms == new.started_at_ms
                    && old.origin_message_id != new.origin_message_id)
                || (old.status.is_terminal()
                    && old != new
                    && !(new.status == agena_domain::AgentStatus::Running
                        && new.started_at_ms > old.started_at_ms
                        && new.finished_at_ms.is_none())))
        {
            return Err(KernelError::Conflict(
                "agent identity and terminal outcome are immutable".into(),
            ));
        }
        next.agent = value.clone();
    }
    if next.effective_workspace_root != original.effective_workspace_root {
        next.additional_working_directories.clear();
    }
    if let Some(worktree) = next
        .agent
        .as_ref()
        .and_then(|agent| agent.assignment.worktree.as_ref())
        && (next.effective_workspace_root.as_ref() != Some(&worktree.path)
            || next.channel_authority.is_some())
    {
        return Err(invalid(
            "the agent's worktree must remain its effective project workspace",
        ));
    }
    normalize_configuration_permissions(&mut next)?;
    super::external_agent::bound_configuration_state(&mut next)?;
    if next != original {
        write_configuration(connection, session, &next).await?;
    }
    if original.message_queue_paused != next.message_queue_paused {
        // Re-run the existing compact-state projection when resuming; no
        // execution transition is needed to wake a retained queue.
        sqlx::query("UPDATE agena_session_statistics SET queued_executions=queued_executions WHERE session_id=?")
            .bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    }
    Ok(Mutation::Configuration(Box::new(next)))
}

async fn write_configuration(
    connection: &mut SqliteConnection,
    session: SessionId,
    configuration: &SessionConfiguration,
) -> Result<()> {
    let body = encode(configuration)?;
    if body.len() > 65536 {
        return Err(invalid("session configuration exceeds 64 KiB"));
    }
    sqlx::query("UPDATE agena_sessions SET configuration_json=?,relation_kind=?,metadata_version=metadata_version+1,updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?").bind(body).bind(configuration.relation_kind.as_str()).bind(now_ms()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    Ok(())
}

async fn register_working_directory(
    connection: &mut SqliteConnection,
    session: SessionId,
    expected: MetadataVersion,
    workspace_root: &std::path::Path,
    directory: &std::path::Path,
    access: agena_domain::SessionWorkingDirectoryAccess,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    if metadata.metadata_version != expected {
        return Err(KernelError::Conflict(
            "session configuration changed during directory registration".into(),
        ));
    }
    let mut configuration = configuration(connection, session).await?;
    if metadata.workspace_id.is_none()
        || configuration.owner.is_some()
        || configuration.channel_authority.is_some()
        || configuration.relation_kind.is_subagent()
        || configuration
            .conversation
            .as_ref()
            .is_some_and(|view| view.is_read_only())
    {
        return Err(invalid(
            "working directories can only be registered in a writable project session",
        ));
    }
    if !workspace_root.is_absolute()
        || !directory.is_absolute()
        || directory.to_str().is_none()
        || directory
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "working directory registration requires canonical absolute paths",
        ));
    }
    let mut added = false;
    let mut updated = false;
    if let Some(existing) = configuration
        .additional_working_directories
        .iter_mut()
        .find(|entry| entry.path == directory)
    {
        if existing.access != access {
            existing.access = access;
            updated = true;
            write_configuration(connection, session, &configuration).await?;
        }
    } else {
        let covered = directory == workspace_root
            || (access == agena_domain::SessionWorkingDirectoryAccess::Inherit
                && directory.starts_with(workspace_root))
            || configuration
                .additional_working_directories
                .iter()
                .filter(|entry| directory.starts_with(&entry.path))
                .max_by_key(|entry| entry.path.components().count())
                .is_some_and(|parent| parent.access == access);
        if !covered {
            configuration
                .additional_working_directories
                .push(agena_domain::SessionWorkingDirectory::new(
                    directory.to_owned(),
                    access,
                ));
            added = true;
            write_configuration(connection, session, &configuration).await?;
        }
    }
    let directories = configuration
        .additional_working_directories
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    Ok(Mutation::WorkingDirectoryRegistration(
        agena_domain::SessionWorkingDirectoryRegistration {
            added,
            updated,
            directory: directory.to_owned(),
            access,
            directories,
            entries: configuration.additional_working_directories,
        },
    ))
}

async fn remove_working_directory(
    connection: &mut SqliteConnection,
    session: SessionId,
    expected: MetadataVersion,
    directory: &std::path::Path,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    if metadata.metadata_version != expected {
        return Err(KernelError::Conflict(
            "session configuration changed during directory removal".into(),
        ));
    }
    let mut configuration = configuration(connection, session).await?;
    if metadata.workspace_id.is_none()
        || configuration.owner.is_some()
        || configuration.channel_authority.is_some()
        || configuration.relation_kind.is_subagent()
        || configuration
            .conversation
            .as_ref()
            .is_some_and(|view| view.is_read_only())
    {
        return Err(invalid(
            "working directories can only be removed in a writable project session",
        ));
    }
    if !directory.is_absolute()
        || directory.to_str().is_none()
        || directory
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "working directory removal requires canonical absolute paths",
        ));
    }
    let before = configuration.additional_working_directories.len();
    configuration
        .additional_working_directories
        .retain(|entry| entry.path != directory);
    let removed = configuration.additional_working_directories.len() != before;
    if removed {
        write_configuration(connection, session, &configuration).await?;
    }
    let directories = configuration
        .additional_working_directories
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    Ok(Mutation::WorkingDirectoryRemoval(
        agena_domain::SessionWorkingDirectoryRemoval {
            removed,
            directory: directory.to_owned(),
            directories,
            entries: configuration.additional_working_directories,
        },
    ))
}

async fn recover_channel_authority(
    connection: &mut SqliteConnection,
    session: SessionId,
    recovery: &ChannelAuthorityRecovery,
) -> Result<Mutation> {
    recovery.validate(now_ms())?;
    let mut configuration = configuration(connection, session).await?;
    let metadata = reads::metadata(connection, session).await?;
    let control: i64 = sqlx::query_scalar("SELECT control_version FROM agena_sessions WHERE id=?")
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
    if configuration.channel_authority.as_ref() != Some(&recovery.expected)
        || metadata.metadata_version.get() != recovery.metadata_version
        || control != recovery.control_version
    {
        return Err(KernelError::Conflict(
            "channel session changed during recovery; inspect its current authority".into(),
        ));
    }
    if configuration.parent_session_id.is_some()
        || configuration.relation_kind != SessionRelationKind::Root
        || !configuration.message_queue_paused
        || configuration.owner.as_ref().is_some_and(|owner| {
            owner.surface != agena_domain::SessionSurface::from(recovery.current.kind)
        })
    {
        return Err(KernelError::Conflict(
            "channel recovery requires a paused channel root with unchanged ownership".into(),
        ));
    }
    let busy: bool = sqlx::query_scalar(
        "WITH RECURSIVE tree(id) AS (SELECT ? UNION ALL SELECT child.id FROM agena_sessions child JOIN tree ON child.parent_session_id=tree.id WHERE child.relation_kind='subagent' AND child.deleted_at_ms IS NULL) SELECT EXISTS(SELECT 1 FROM agena_attempts WHERE session_id IN (SELECT id FROM tree) AND phase IN ('queued','running')) OR EXISTS(SELECT 1 FROM agena_interactions WHERE session_id IN (SELECT id FROM tree) AND decision_json IS NULL) OR EXISTS(SELECT 1 FROM agena_background_activities WHERE session_id IN (SELECT id FROM tree) AND phase='running')",
    )
    .bind(session.get())
    .fetch_one(&mut *connection)
    .await
    .map_err(sql_error)?;
    if busy {
        return Err(KernelError::Conflict(
            "old channel executions, interactions and background work must stop before recovery"
                .into(),
        ));
    }
    configuration.channel_authority = Some(recovery.current.clone());
    configuration.message_queue_paused = false;
    if let Some(owner) = configuration.owner.as_mut() {
        owner.scope_key = Some(recovery.scope_key.clone());
    }
    let body = encode(&configuration)?;
    if body.len() > 65536 {
        return Err(invalid("session configuration exceeds 64 KiB"));
    }
    sqlx::query("UPDATE agena_sessions SET configuration_json=?,metadata_version=metadata_version+1,control_version=control_version+1,updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?")
        .bind(body)
        .bind(now_ms())
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    sqlx::query("UPDATE agena_session_statistics SET queued_executions=queued_executions WHERE session_id=?")
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    Ok(Mutation::Configuration(Box::new(configuration)))
}

pub(super) async fn boundary(
    connection: &mut SqliteConnection,
    session: SessionId,
    entry: EntryId,
) -> Result<(i64, i64)> {
    let row = sqlx::query(
        "SELECT s.sequence,m.ordinal
         FROM agena_segment_entries m INDEXED BY idx_agena_segment_entry_reverse
         CROSS JOIN agena_session_segments s INDEXED BY idx_agena_session_segment_reverse ON s.segment_id=m.segment_id
         WHERE s.session_id=? AND m.entry_id=? AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
         LIMIT 1",
    )
    .bind(session.get())
    .bind(entry.get())
    .fetch_optional(connection)
    .await
    .map_err(sql_error)?
    .ok_or(KernelError::Ownership)?;
    Ok((
        row.try_get("sequence").map_err(storage)?,
        row.try_get("ordinal").map_err(storage)?,
    ))
}
pub(super) async fn recount(connection: &mut SqliteConnection, session: SessionId) -> Result<()> {
    sqlx::query(
        "UPDATE agena_session_statistics SET
           (entry_count,user_message_count,last_message_at_ms)=(
               SELECT COALESCE(SUM(end_ordinal-first_ordinal),0),
                      COALESCE(SUM(user_message_count),0),MAX(max_entry_created_at_ms)
               FROM agena_session_segments WHERE session_id=?1
           )
         WHERE session_id=?1",
    )
    .bind(session.get())
    .execute(connection)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// Recompute only the boundary edge when a prefix keeps part of its segment.
/// The caller handles empty edges and any snapshots of the old range first.
async fn clip_history_edge(
    connection: &mut SqliteConnection,
    session: SessionId,
    sequence: i64,
    end: i64,
    generation: MembershipGeneration,
) -> Result<()> {
    sqlx::query(
        "UPDATE agena_session_segments AS s
         SET end_ordinal=?3,since_generation=?4,(user_message_count,max_entry_created_at_ms)=(
             SELECT COUNT(*) FILTER (WHERE e.kind='user'),MAX(e.created_at_ms)
             FROM agena_segment_entries m CROSS JOIN agena_entries e ON e.id=m.entry_id
             WHERE m.segment_id=s.segment_id AND m.ordinal>=s.first_ordinal AND m.ordinal<?3
         ) WHERE session_id=?1 AND sequence=?2 AND end_ordinal>?3",
    )
    .bind(session.get())
    .bind(sequence)
    .bind(end)
    .bind(generation.get())
    .execute(connection)
    .await
    .map_err(sql_error)?;
    Ok(())
}

async fn start_control_execution(
    connection: &mut SqliteConnection,
    session: SessionId,
    purpose: ControlExecutionPurpose,
) -> Result<ExecutionView> {
    start_control_execution_with_system_origin(connection, session, purpose, false).await
}

async fn start_control_execution_with_system_origin(
    connection: &mut SqliteConnection,
    session: SessionId,
    purpose: ControlExecutionPurpose,
    system_origin: bool,
) -> Result<ExecutionView> {
    reads::metadata(connection, session).await?;
    let source = reads::latest_user_entry(connection, session)
        .await?
        .map(|(id, _)| id);
    if source.is_none() && !system_origin {
        return Err(invalid("the session has no user context to continue"));
    }
    let active: i64 = sqlx::query_scalar(
        "SELECT queued_executions+running_executions FROM agena_session_statistics WHERE session_id=?",
    )
    .bind(session.get())
    .fetch_one(&mut *connection)
    .await
    .map_err(sql_error)?;
    if active >= 128 {
        return Err(KernelError::Busy);
    }
    let (kind, text) = match purpose {
        ControlExecutionPurpose::Continuation => (
            "continuation",
            "Continue the conversation using the current context.",
        ),
        ControlExecutionPurpose::Compaction => ("compaction", "Context compaction requested."),
    };
    let now = now_ms();
    let execution = ExecutionId::new();
    // A local notice is the FIFO anchor. It does not alter the inherited user
    // input or increase user_message_count, and its own ID orders later input.
    // Allocate the AUTOINCREMENT successor under the existing write
    // transaction and self-anchor the notice in the same INSERT. A system-only
    // session has no user row to use as a temporary foreign key; inserting a
    // fake user would incorrectly grant authority and inflate user history.
    let anchor = commands::next_entry_id(connection).await?;
    sqlx::query("INSERT INTO agena_entries (id,origin_session_id,execution_id,generation,message_id,kind,body_json,created_at_ms) VALUES (?,?,?,1,?,'notice',?,?)")
        .bind(anchor).bind(session.get()).bind(execution.to_string()).bind(anchor).bind(encode(text)?).bind(now)
        .execute(&mut *connection).await.map_err(sql_error)?;
    sqlx::query("INSERT INTO agena_executions (id,session_id,message_id,current_generation,created_at_ms) VALUES (?,?,?,1,?)")
        .bind(execution.to_string()).bind(session.get()).bind(anchor).bind(now)
        .execute(&mut *connection).await.map_err(sql_error)?;
    sqlx::query("INSERT INTO agena_execution_purposes (execution_id,purpose) VALUES (?,?)")
        .bind(execution.to_string())
        .bind(kind)
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    sqlx::query("INSERT INTO agena_attempts (execution_id,generation,session_id,phase) VALUES (?,1,?,'queued')")
        .bind(execution.to_string()).bind(session.get())
        .execute(&mut *connection).await.map_err(sql_error)?;
    commands::append_history(connection, session, anchor).await?;
    sqlx::query("UPDATE agena_session_statistics SET queued_executions=queued_executions+1 WHERE session_id=?")
        .bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    sqlx::query("UPDATE agena_sessions SET updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?")
        .bind(now)
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    Ok(reads::execution(connection, session, execution).await?.0)
}

async fn fork(
    connection: &mut SqliteConnection,
    session: SessionId,
    through: EntryId,
    rewind: bool,
    conversation_mode: Option<agena_domain::ConversationMode>,
    management: Option<&ForkGuard>,
    external_agent: Option<&ExternalAgentFork>,
) -> Result<Mutation> {
    if rewind && conversation_mode.is_some() {
        return Err(invalid("rewind cannot create a conversation branch"));
    }
    let metadata = reads::metadata(connection, session).await?;
    if let Some(guard) = management {
        require_management_ancestry(connection, session).await?;
        if metadata.metadata_version.get() != guard.metadata_version
            || reads::summary(connection, session).await?.entry_count != guard.entry_count
        {
            return Err(KernelError::Conflict(
                "fork source changed; inspect it and choose a new boundary and request key".into(),
            ));
        }
    }

    let row =
        sqlx::query("SELECT kind,body_json,execution_id,generation FROM agena_entries WHERE id=?")
            .bind(through.get())
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
    let kind: &str = row.try_get("kind").map_err(storage)?;
    let restored = if rewind {
        Some(decode_user_body(row.try_get("body_json").map_err(storage)?)?.document)
    } else {
        None
    };
    if rewind {
        if kind != "user" {
            return Err(invalid("rewind requires a user message"));
        }
        let execution = row
            .try_get::<&str, _>("execution_id")
            .map_err(storage)?
            .parse()
            .map_err(storage)?;
        let visible = reads::execution_visible(connection, session, execution).await?;
        let phase = Some(commands::enum_text(&visible.phase)?);
        if phase
            .as_deref()
            .is_none_or(|phase| matches!(phase, "queued" | "running"))
        {
            return Err(KernelError::Conflict(
                "rewind requires a completed user message".into(),
            ));
        }
    }
    boundary(connection, session, through).await?;
    let before = external_agent.and_then(|native| native.before.as_ref());
    // A message boundary is the first actual assistant entry, while its
    // immutable facts may span many segments. Freeze the complete visible
    // response at this transaction's cut, including tool and interaction facts.
    let cut = if !rewind && before.is_none() && kind != "user" {
        sqlx::query_scalar::<_,i64>("SELECT e.id FROM agena_entries e JOIN agena_segment_entries m ON m.entry_id=e.id JOIN agena_session_segments s ON s.segment_id=m.segment_id WHERE s.session_id=? AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal AND e.execution_id=? AND e.generation=? AND e.kind!='user' ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1")
            .bind(session.get()).bind(row.try_get::<&str,_>("execution_id").map_err(storage)?).bind(row.try_get::<i64,_>("generation").map_err(storage)?)
            .fetch_optional(&mut *connection).await.map_err(sql_error)?.map(EntryId::try_from).transpose().map_err(storage)?.unwrap_or(through)
    } else {
        through
    };
    let (sequence, ordinal) = boundary(connection, session, cut).await?;
    let end = ordinal + i64::from(!rewind && before.is_none());
    let mut config = configuration(connection, session).await?;
    let mut native_link = None;
    if let Some(native) = external_agent {
        super::external_agent::require_idle(connection, session).await?;
        let latest: Option<i64> = sqlx::query_scalar(
            "SELECT m.entry_id FROM agena_session_segments s
             JOIN agena_segment_entries m ON m.segment_id=s.segment_id
             WHERE s.session_id=? AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
             ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1",
        )
        .bind(session.get())
        .fetch_optional(&mut *connection)
        .await
        .map_err(sql_error)?;
        if rewind
            || management.is_some()
            || conversation_mode.is_some()
            || metadata.membership_generation != native.expected_membership
            || latest != Some(native.expected_head.get())
            || config.external_agent.as_ref() != Some(&native.expected_agent)
            || config.native_session_link().as_ref() != Some(&native.expected_native)
        {
            return Err(KernelError::Conflict("native fork source changed".into()));
        }
        let tail = if let Some(before) = before {
            if kind != "user"
                || before.message_id != through
                || !before.fork
                || !super::external_agent::fork_points(
                    connection,
                    session,
                    &native.expected_native,
                    Some(through),
                )
                .await?
                .first()
                .is_some_and(|(current, _)| current == before)
            {
                return Err(KernelError::Conflict("native fork point changed".into()));
            }
            let previous: Option<i64> = sqlx::query_scalar(
                "SELECT m.entry_id FROM agena_session_segments s
                 JOIN agena_segment_entries m ON m.segment_id=s.segment_id
                 WHERE s.session_id=?1 AND s.sequence<=?2
                   AND m.ordinal>=s.first_ordinal
                   AND m.ordinal < CASE WHEN s.sequence=?2 THEN ?3 ELSE s.end_ordinal END
                 ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1",
            )
            .bind(session.get())
            .bind(sequence)
            .bind(ordinal)
            .fetch_optional(&mut *connection)
            .await
            .map_err(sql_error)?;
            previous
                .map(EntryId::try_from)
                .transpose()
                .map_err(storage)?
        } else {
            if native.expected_head != through || cut != through {
                return Err(KernelError::Conflict("native fork source changed".into()));
            }
            Some(through)
        };
        let link = ExternalAgentLink {
            native_id: native.new_native_id.clone(),
            cwd: native.expected_native.cwd.clone(),
            incarnation: None,
            resume_at: Some(ExternalAgentHistoryAnchor { tail }),
        };
        super::external_agent::validate_link(&link)?;
        let agent = config
            .external_agent
            .clone()
            .ok_or(KernelError::Ownership)?;
        let workspace = metadata.workspace_id.ok_or(KernelError::Ownership)?;
        if super::external_agent::existing_link(connection, workspace, agent, &link)
            .await?
            .is_some()
        {
            return Err(KernelError::Conflict(
                "the fork is already linked to a session".into(),
            ));
        }
        native_link = Some(link);
    }
    let previous_antigravity_history =
        external_agent.is_some() && config.external_agent_state.antigravity_legacy_history;
    config.external_agent_resume = None;
    config.external_agent_link = native_link;
    config.external_agent_pending_turn = None;
    config.external_agent_state = Default::default();
    config.external_agent_state.antigravity_legacy_history = previous_antigravity_history;
    config.external_agent_inputs = None;
    config.parent_session_id = Some(session);
    config.relation_kind = if rewind {
        SessionRelationKind::Rewind
    } else {
        SessionRelationKind::Fork
    };
    config.agent = None;
    config.additional_working_directories.clear();
    if let Some(worktree) = config.worktree.take() {
        // A conversation fork owns its own lifecycle. It returns to the source
        // project instead of sharing a checkout that the agent can release.
        config.effective_workspace_root = Some(worktree.source);
    }
    let title = external_agent
        .and_then(|fork| fork.title.as_ref())
        .or_else(|| management.and_then(|guard| guard.title.as_ref()));
    if title.is_some() {
        config.title_state = SessionTitleState::default();
    }
    // Stop/pause belongs to the source queue, never to a new branch.
    config.message_queue_paused = false;
    // A branch starts a new topic-check schedule. User-assigned names remain
    // locked; automatically named branches may acquire their own names.
    if config.title_state.source != SessionTitleSource::Manual {
        config.title_state = SessionTitleState::automatic();
    }
    config.conversation = conversation_mode.map(|mode| agena_domain::SessionConversation {
        mode,
        parent_session_id: session.get(),
    });
    normalize_configuration_permissions(&mut config)?;
    let row = sqlx::query(
        "SELECT COALESCE(root_session_id,id) AS root,depth FROM agena_sessions WHERE id=?",
    )
    .bind(session.get())
    .fetch_one(&mut *connection)
    .await
    .map_err(sql_error)?;
    let now = now_ms();
    let id:i64=sqlx::query_scalar("INSERT INTO agena_sessions (workspace_id,title,selection_json,parent_session_id,root_session_id,depth,relation_kind,configuration_json,created_at_ms,updated_at_ms) VALUES (?,?,?,?,?,?,?,?,?,?) RETURNING id").bind(metadata.workspace_id).bind(title.unwrap_or(&metadata.title)).bind(metadata.selection.as_ref().map(encode).transpose()?).bind(session.get()).bind(row.try_get::<i64,_>("root").map_err(storage)?).bind(row.try_get::<i64,_>("depth").map_err(storage)?+1).bind(config.relation_kind.as_str()).bind(encode(&config)?).bind(now).bind(now).fetch_one(&mut *connection).await.map_err(sql_error)?;
    let target = SessionId::try_from(id).map_err(storage)?;
    sqlx::query("INSERT INTO agena_session_statistics (session_id) VALUES (?)")
        .bind(id)
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    sqlx::query(
        "INSERT INTO agena_session_segments (
             session_id,sequence,segment_id,first_ordinal,end_ordinal,since_generation,
             user_message_count,max_entry_created_at_ms
         )
         SELECT ?1,sequence,segment_id,first_ordinal,end_ordinal,1,
                user_message_count,max_entry_created_at_ms
         FROM agena_session_segments
         WHERE session_id=?2 AND sequence<=?3 AND (sequence<?3 OR first_ordinal<?4)",
    )
    .bind(id)
    .bind(session.get())
    .bind(sequence)
    .bind(end)
    .execute(&mut *connection)
    .await
    .map_err(sql_error)?;
    clip_history_edge(
        connection,
        target,
        sequence,
        end,
        MembershipGeneration::INITIAL,
    )
    .await?;
    branches::capture(connection, session, target, false).await?;
    history_runs::copy_visible(connection, session, target, sequence).await?;
    recount(connection, target).await?;
    sqlx::query("INSERT INTO agena_prompt_windows (session_id) VALUES (?)")
        .bind(id)
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    // A branch may reuse the checkpoint only if both its summary and coverage
    // boundary remain in the immutable membership inherited at this cut.
    sqlx::query("UPDATE agena_prompt_windows SET (checkpoint_entry_id,through_entry_id,through_sequence,through_ordinal)=(SELECT checkpoint_entry_id,through_entry_id,through_sequence,through_ordinal FROM agena_prompt_windows WHERE session_id=?) WHERE session_id=? AND EXISTS (SELECT 1 FROM agena_prompt_windows w WHERE w.session_id=? AND w.checkpoint_entry_id IS NOT NULL AND EXISTS(SELECT 1 FROM agena_session_segments s JOIN agena_segment_entries m ON m.segment_id=s.segment_id WHERE s.session_id=? AND m.entry_id=w.checkpoint_entry_id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal) AND EXISTS(SELECT 1 FROM agena_session_segments s JOIN agena_segment_entries m ON m.segment_id=s.segment_id WHERE s.session_id=? AND m.entry_id=w.through_entry_id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal))").bind(session.get()).bind(id).bind(session.get()).bind(id).bind(id).execute(&mut *connection).await.map_err(sql_error)?;
    let metadata = reads::metadata(connection, target).await?;
    Ok(if rewind {
        Mutation::Rewind(Box::new(RewindResult {
            session: metadata,
            document: restored.expect("rewind document was validated"),
        }))
    } else {
        Mutation::Session(Box::new(metadata))
    })
}
/// Hard-truncate this session's own history before a user message.
///
/// Unlike `fork(rewind)`, this keeps one session: the retracted entries stop
/// being members here and the caller restores the picked message to the
/// composer. Any execution still owning a truncated entry is settled first so
/// no queued/running attempt survives without a message.
async fn truncate(
    connection: &mut SqliteConnection,
    session: SessionId,
    message: EntryId,
    external_agent: Option<&ExternalAgentRewind>,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    if let Some(native) = external_agent {
        super::external_agent::require_idle(connection, session).await?;
        if metadata.membership_generation != native.expected_membership
            || configuration(connection, session)
                .await?
                .native_session_link()
                .as_ref()
                != Some(&native.expected_native)
            || !native.before.rewind
            || !super::external_agent::fork_points(
                connection,
                session,
                &native.expected_native,
                Some(message),
            )
            .await?
            .iter()
            .any(|(cursor, _)| cursor == &native.before)
        {
            return Err(KernelError::Conflict("native rewind point changed".into()));
        }
    }
    let (sequence, ordinal) = boundary(connection, session, message).await?;
    let row =
        sqlx::query("SELECT origin_session_id,kind,execution_id,generation,body_json FROM agena_entries WHERE id=?")
            .bind(message.get())
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
    if row.try_get::<&str, _>("kind").map_err(storage)? != "user"
        || row
            .try_get::<i64, _>("origin_session_id")
            .map_err(storage)?
            != session.get()
    {
        return Err(KernelError::Ownership);
    }
    let execution = row
        .try_get::<&str, _>("execution_id")
        .map_err(storage)?
        .parse()
        .map_err(storage)?;
    let visible = reads::execution_visible(connection, session, execution).await?;
    if !visible.phase.is_terminal() {
        return Err(KernelError::Conflict(
            "rewind requires a completed user message".into(),
        ));
    }
    let document = decode_user_body(row.try_get("body_json").map_err(storage)?)?.document;
    // Executions that still own a truncated entry would otherwise remain
    // queued/running without a message. Settle them inside this transaction.
    loop {
        let ids: Vec<String> = sqlx::query_scalar("SELECT execution_id FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running') ORDER BY execution_id LIMIT 128").bind(session.get()).fetch_all(&mut *connection).await.map_err(sql_error)?;
        if ids.is_empty() {
            break;
        }
        for id in ids {
            let (view, _) =
                reads::execution(connection, session, id.parse().map_err(storage)?).await?;
            commands::finish(connection, view, ExecutionPhase::Cancelled).await?;
        }
    }
    truncate_history(
        connection,
        session,
        metadata.membership_generation,
        sequence,
        ordinal,
    )
    .await?;
    if let Some(native) = external_agent {
        let tail = sqlx::query_scalar::<_, i64>(
            "SELECT m.entry_id FROM agena_session_segments s
             JOIN agena_segment_entries m ON m.segment_id=s.segment_id
             WHERE s.session_id=? AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
             ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1",
        )
        .bind(session.get())
        .fetch_optional(&mut *connection)
        .await
        .map_err(sql_error)?
        .map(EntryId::try_from)
        .transpose()
        .map_err(storage)?;
        let link = ExternalAgentLink {
            resume_at: Some(ExternalAgentHistoryAnchor { tail }),
            ..native.expected_native.clone()
        };
        sqlx::query("UPDATE agena_sessions SET configuration_json=json_set(json_remove(configuration_json,'$.external_agent_resume','$.external_agent_pending_turn'),'$.external_agent_link',json(?)) WHERE id=?")
            .bind(encode(&link)?)
            .bind(session.get())
            .execute(&mut *connection)
            .await
            .map_err(sql_error)?;
    }
    Ok(Mutation::Rewind(Box::new(RewindResult {
        session: reads::metadata(connection, session).await?,
        document,
    })))
}

async fn truncate_history(
    connection: &mut SqliteConnection,
    session: SessionId,
    generation: MembershipGeneration,
    sequence: i64,
    ordinal: i64,
) -> Result<()> {
    let next = generation.next().map_err(storage)?;
    snapshots::retire_removed_edges(connection, session, next, sequence, ordinal).await?;
    history_runs::remove_suffix(connection, session, sequence, ordinal).await?;
    sqlx::query(
        "DELETE FROM agena_session_segments
         WHERE session_id=?1 AND sequence>=?2 AND (sequence>?2 OR first_ordinal>=?3)",
    )
    .bind(session.get())
    .bind(sequence)
    .bind(ordinal)
    .execute(&mut *connection)
    .await
    .map_err(sql_error)?;
    clip_history_edge(connection, session, sequence, ordinal, next).await?;
    history_runs::rebuild_response_segment(connection, session, sequence).await?;
    sqlx::query("UPDATE agena_sessions SET membership_generation=?,updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?").bind(next.get()).bind(now_ms()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    reset_prompt_window(connection, session).await?;
    reset_external_agent(connection, session).await?;
    recount(connection, session).await
}

/// Start this conversation over and preserve its stored facts.
///
/// `History` retires every segment, exactly as `truncate` retires a suffix, so
/// neither the transcript nor the model sees the old turns and the rows stay
/// addressable through `agena_retired_session_segments` until snapshot GC.
/// `Context` leaves membership untouched and only moves the prompt window to
/// the end, so the transcript still reads and the next prompt starts empty.
async fn clear(
    connection: &mut SqliteConnection,
    session: SessionId,
    mode: ClearMode,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    settle_active_executions(connection, session).await?;
    sqlx::query("UPDATE agena_deliveries SET state='failed' WHERE session_id=? AND state='pending' AND json_extract(payload_json,'$.kind')='plugin_prompt'")
        .bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    reset_external_agent(connection, session).await?;
    match mode {
        ClearMode::History => {
            let next = metadata.membership_generation.next().map_err(storage)?;
            snapshots::retire_removed_edges(connection, session, next, 0, 0).await?;
            sqlx::query("DELETE FROM agena_session_segments WHERE session_id=?")
                .bind(session.get())
                .execute(&mut *connection)
                .await
                .map_err(sql_error)?;
            sqlx::query("UPDATE agena_sessions SET membership_generation=?,updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?").bind(next.get()).bind(now_ms()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
            reset_prompt_window(connection, session).await?;
            history_runs::clear(connection, session).await?;
            recount(connection, session).await?;
        }
        ClearMode::Context => {
            // The window boundary must be a real checkpoint: the schema keeps
            // the four boundary columns all-or-nothing, and a bare position
            // would leave the next prompt scanning the old turns. Install an
            // empty checkpoint at the end of the current membership, which
            // hides the transcript from the model without a provider call.
            let through = sqlx::query_scalar::<_, i64>("SELECT m.entry_id FROM agena_session_segments s JOIN agena_segment_entries m ON m.segment_id=s.segment_id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal WHERE s.session_id=? ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1")
                .bind(session.get())
                .fetch_optional(&mut *connection)
                .await
                .map_err(sql_error)?;
            let has_attempt: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM agena_attempts WHERE session_id=? LIMIT 1")
                    .bind(session.get())
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(sql_error)?;
            match (through, has_attempt) {
                (Some(through), Some(_attempt)) => {
                    let through = EntryId::try_from(through).map_err(storage)?;
                    install_empty_checkpoint(connection, session, through).await?;
                }
                // Nothing has ever run: there is no prompt history to hide.
                _ => reset_prompt_window(connection, session).await?,
            }
            sqlx::query(
                "UPDATE agena_sessions SET updated_at_ms=MAX(?,updated_at_ms+1) WHERE id=?",
            )
            .bind(now_ms())
            .bind(session.get())
            .execute(&mut *connection)
            .await
            .map_err(sql_error)?;
        }
    }
    Ok(Mutation::Session(Box::new(
        reads::metadata(connection, session).await?,
    )))
}

/// Settle queued and running executions in bounded batches, so a clear never
/// leaves an attempt that would append past the new boundary.
async fn settle_active_executions(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<()> {
    loop {
        let ids: Vec<String> = sqlx::query_scalar("SELECT execution_id FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running') ORDER BY execution_id LIMIT 128").bind(session.get()).fetch_all(&mut *connection).await.map_err(sql_error)?;
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            let (view, _) =
                reads::execution(connection, session, id.parse().map_err(storage)?).await?;
            commands::finish(connection, view, ExecutionPhase::Cancelled).await?;
        }
    }
}

async fn reset_external_agent(connection: &mut SqliteConnection, session: SessionId) -> Result<()> {
    sqlx::query(
        "UPDATE agena_sessions SET configuration_json=json_remove(
            configuration_json,'$.external_agent_resume','$.external_agent_link',
            '$.external_agent_state','$.external_agent_inputs','$.external_agent_pending_turn')
         WHERE id=? AND json_extract(configuration_json,'$.external_agent') IS NOT NULL",
    )
    .bind(session.get())
    .execute(connection)
    .await
    .map_err(sql_error)?;
    Ok(())
}

async fn reset_prompt_window(connection: &mut SqliteConnection, session: SessionId) -> Result<()> {
    sqlx::query("UPDATE agena_prompt_windows SET checkpoint_entry_id=NULL,through_entry_id=NULL,through_sequence=NULL,through_ordinal=NULL,rewrite_epoch=rewrite_epoch+1 WHERE session_id=?").bind(session.get()).execute(connection).await.map_err(sql_error)?;
    Ok(())
}

/// Move the prompt window past `through` without a provider summary.
///
/// This is a clear, not a compaction: nothing was summarized, so the boundary
/// is recorded as a `ContextCleared` entry with no content. Earlier turns stop
/// being sent to the model while the transcript keeps them. The entry reuses the
/// session's last attempt because every entry belongs to a real execution.
async fn install_empty_checkpoint(
    connection: &mut SqliteConnection,
    session: SessionId,
    through: EntryId,
) -> Result<()> {
    let identity = sqlx::query("SELECT execution_id,generation,message_id FROM agena_entries WHERE id=? AND origin_session_id=?")
        .bind(through.get())
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
    let execution: String = identity.try_get("execution_id").map_err(storage)?;
    let generation: i64 = identity.try_get("generation").map_err(storage)?;
    let message_id: i64 = identity
        .try_get::<Option<i64>, _>("message_id")
        .map_err(storage)?
        .unwrap_or(through.get());
    let (sequence, ordinal) = boundary(connection, session, through).await?;

    let now = now_ms();
    let entry: i64 = sqlx::query_scalar("INSERT INTO agena_entries (origin_session_id,execution_id,generation,message_id,kind,body_json,created_at_ms) VALUES (?,?,?,?,'compaction',?,?) RETURNING id")
        .bind(session.get())
        .bind(&execution)
        .bind(generation)
        .bind(message_id)
        .bind(encode(&EntryPayload::ContextCleared { through })?)
        .bind(now)
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
    sqlx::query("UPDATE agena_prompt_windows SET checkpoint_entry_id=?,through_entry_id=?,through_sequence=?,through_ordinal=?,rewrite_epoch=rewrite_epoch+1 WHERE session_id=?")
        .bind(entry)
        .bind(through.get())
        .bind(sequence)
        .bind(ordinal)
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    commands::append_history(connection, session, entry).await?;
    Ok(())
}
async fn withdraw(
    connection: &mut SqliteConnection,
    session: SessionId,
    message: EntryId,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    let (sequence, ordinal) = boundary(connection, session, message).await?;
    let row =
        sqlx::query("SELECT origin_session_id,kind,execution_id FROM agena_entries WHERE id=?")
            .bind(message.get())
            .fetch_one(&mut *connection)
            .await
            .map_err(sql_error)?;
    if row.try_get::<&str, _>("kind").map_err(storage)? != "user"
        || row
            .try_get::<i64, _>("origin_session_id")
            .map_err(storage)?
            != session.get()
    {
        return Err(KernelError::Ownership);
    }
    let latest = reads::latest_user_entry(connection, session)
        .await?
        .map(|(id, _)| id);
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running'))").bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
    if latest != Some(message.get()) || active {
        return Err(KernelError::Conflict(
            "withdraw requires the final completed user message".into(),
        ));
    }
    truncate_history(
        connection,
        session,
        metadata.membership_generation,
        sequence,
        ordinal,
    )
    .await?;
    Ok(Mutation::Session(Box::new(
        reads::metadata(connection, session).await?,
    )))
}
/// Shared native reader/writer ancestry snapshot. The target must still exist;
/// retained parent policy remains authoritative after an ordinary soft delete.
async fn management_ancestry_on(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<Vec<ManagementAncestor>> {
    reads::metadata(connection, session).await?;
    let mut current = session;
    let mut ancestors = Vec::new();
    for _ in 0..128 {
        let row = sqlx::query("SELECT workspace_id,configuration_json,parent_session_id,relation_kind FROM agena_sessions WHERE id=?")
            .bind(current.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?
            .ok_or_else(||KernelError::NotFound("retained session ancestor".into()))?;
        let config: SessionConfiguration =
            decode(row.try_get("configuration_json").map_err(storage)?)?;
        let relation = SessionRelationKind::parse(row.try_get("relation_kind").map_err(storage)?)
            .ok_or_else(|| storage("invalid retained ancestor relation"))?;
        ancestors.push(ManagementAncestor {
            session: current,
            workspace_id: row.try_get("workspace_id").map_err(storage)?,
            effective_workspace_root: config.effective_workspace_root,
            owner: config.owner,
            excluded_scope: relation.is_subagent()
                || config.conversation.is_some()
                || config.channel_authority.is_some()
                || config.agent.is_some(),
        });
        match row
            .try_get::<Option<i64>, _>("parent_session_id")
            .map_err(storage)?
        {
            Some(parent) => current = SessionId::try_from(parent).map_err(storage)?,
            None => return Ok(ancestors),
        }
    }
    Err(invalid("management ancestry exceeds supported depth"))
}
pub(super) async fn management_ancestry(
    backend: &Backend,
    session: SessionId,
) -> Result<ReadView<Vec<ManagementAncestor>>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .control_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let value = management_ancestry_on(&mut tx, session).await?;
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}
async fn require_management_ancestry(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<()> {
    if management_ancestry_on(connection, session)
        .await?
        .iter()
        .any(|ancestor| ancestor.excluded_scope)
    {
        return Err(KernelError::Ownership);
    }
    Ok(())
}
async fn check_delete(
    connection: &mut SqliteConnection,
    session: SessionId,
    guard: &DeleteGuard,
) -> Result<()> {
    if session == guard.source_session {
        return Err(KernelError::Ownership);
    }
    require_management_ancestry(connection, session).await?;
    let metadata = reads::metadata(connection, session).await?;
    let control: i64 = sqlx::query_scalar("SELECT control_version FROM agena_sessions WHERE id=?")
        .bind(session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
    if metadata.metadata_version.get() != guard.metadata_version
        || reads::summary(connection, session).await?.entry_count != guard.entry_count
        || control != guard.control_version
    {
        return Err(KernelError::Conflict("delete confirmation is stale: target changed; inspect status and request fresh confirmation".into()));
    }
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running')) OR EXISTS(SELECT 1 FROM agena_interactions WHERE session_id=? AND decision_json IS NULL) OR EXISTS(SELECT 1 FROM agena_background_activities WHERE session_id=? AND phase='running') OR EXISTS(SELECT 1 FROM agena_sessions child WHERE child.parent_session_id=? AND child.relation_kind='subagent' AND child.deleted_at_ms IS NULL AND (child.agent_status IN ('created','running') OR EXISTS(SELECT 1 FROM agena_attempts a WHERE a.session_id=child.id AND a.phase IN ('queued','running')) OR EXISTS(SELECT 1 FROM agena_interactions i WHERE i.session_id=child.id AND i.decision_json IS NULL) OR EXISTS(SELECT 1 FROM agena_background_activities b WHERE b.session_id=child.id AND b.phase='running')))")
        .bind(session.get()).bind(session.get()).bind(session.get()).bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
    if busy {
        return Err(KernelError::Conflict(
            "target or its Subagents have queued, running, background or waiting work; resolve it before deletion".into(),
        ));
    }
    reads::metadata(connection, guard.source_session).await?;
    let latest = reads::latest_user_entry(connection, guard.source_session).await?;
    if latest != Some((guard.source_message.get(), guard.source_revision.get())) {
        return Err(KernelError::Conflict(
            "delete confirmation is stale: the human turn changed; request fresh confirmation"
                .into(),
        ));
    }
    Ok(())
}
pub(super) async fn delete(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<Mutation> {
    let metadata = reads::metadata(connection, session).await?;
    // All owned executions are settled in bounded batches within this one
    // command transaction; shared branch membership remains immutable.
    loop {
        let ids:Vec<String>=sqlx::query_scalar("SELECT execution_id FROM agena_attempts WHERE session_id=? AND phase IN ('queued','running') ORDER BY execution_id LIMIT 128").bind(session.get()).fetch_all(&mut *connection).await.map_err(sql_error)?;
        if ids.is_empty() {
            break;
        }
        for id in ids {
            let (view, _) =
                reads::execution(connection, session, id.parse().map_err(storage)?).await?;
            commands::finish(connection, view, ExecutionPhase::Cancelled).await?;
        }
    }
    sqlx::query("UPDATE agena_background_activities SET phase='interrupted',outcome_json=?,finished_at_ms=MAX(?,created_at_ms) WHERE session_id=? AND phase='running'").bind(encode(&BackgroundActivityOutcome::Interrupted{diagnostic:"origin session deleted".into()})?).bind(now_ms()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    sqlx::query("UPDATE agena_sessions SET deleted_at_ms=?,membership_generation=membership_generation+1,metadata_version=metadata_version+1 WHERE id=?").bind(now_ms()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
    history_runs::clear(connection, session).await?;
    Ok(Mutation::Session(Box::new(SessionMetadata {
        metadata_version: metadata.metadata_version.next().map_err(storage)?,
        membership_generation: metadata.membership_generation.next().map_err(storage)?,
        ..metadata
    })))
}
async fn delivery(
    connection: &mut SqliteConnection,
    session: SessionId,
    id: agena_domain::CommandId,
) -> Result<DeliveryView> {
    let row=sqlx::query("SELECT business_key,target_execution_id,payload_json,result_entry_id,state FROM agena_deliveries WHERE id=? AND session_id=?").bind(id.to_string()).bind(session.get()).fetch_optional(connection).await.map_err(sql_error)?.ok_or(KernelError::Ownership)?;
    Ok(DeliveryView {
        id,
        session,
        target_execution: row
            .try_get::<Option<String>, _>("target_execution_id")
            .map_err(storage)?
            .map(|id| id.parse().map_err(storage))
            .transpose()?,
        business_key: row.try_get("business_key").map_err(storage)?,
        payload: decode(row.try_get("payload_json").map_err(storage)?)?,
        entry: row
            .try_get::<Option<i64>, _>("result_entry_id")
            .map_err(storage)?
            .map(EntryId::try_from)
            .transpose()
            .map_err(storage)?,
        consumed: row.try_get::<&str, _>("state").map_err(storage)? == "consumed",
    })
}

pub(super) async fn publish_delivery(
    connection: &mut SqliteConnection,
    session: SessionId,
    target: Option<ExecutionId>,
    business_key: &str,
    payload: &serde_json::Value,
) -> Result<DeliveryView> {
    reads::metadata(connection, session).await?;
    let encoded = encode(payload)?;
    let plugin_prompt = delivery_plugin_prompt(payload)?;
    let limit = if plugin_prompt.is_some() {
        MAX_COMMAND_BYTES
    } else {
        65536
    };
    if business_key.is_empty() || business_key.len() > 1024 || encoded.len() > limit {
        return Err(invalid("invalid delivery key or payload size"));
    }
    if let Some(prompt) = &plugin_prompt {
        encode_plugin_prompt(prompt)?;
        if target.is_none() {
            return Err(invalid("Plugin prompt delivery requires a running turn"));
        }
    }
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM agena_deliveries WHERE business_key=?")
            .bind(business_key)
            .fetch_optional(&mut *connection)
            .await
            .map_err(sql_error)?;
    if let Some(id) = existing {
        let previous = delivery(connection, session, id.parse().map_err(storage)?).await?;
        if previous.payload != *payload || previous.target_execution != target {
            return Err(KernelError::Conflict(
                "delivery business key payload or execution changed".into(),
            ));
        }
        return Ok(previous);
    }
    if let Some(execution) = target {
        let (view, _) = reads::execution(connection, session, execution).await?;
        let stopping: bool = sqlx::query_scalar(
            "SELECT stop_requested FROM agena_attempts WHERE execution_id=? AND generation=?",
        )
        .bind(execution.to_string())
        .bind(view.generation.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
        if plugin_prompt.is_some()
            && (view.phase != ExecutionPhase::Running
                || view.purpose == ExecutionPurpose::Compaction
                || payload["generation"].as_i64() != Some(view.generation.get())
                || stopping)
        {
            return Err(KernelError::Conflict(
                "The plugin prompt's turn is no longer accepting input".into(),
            ));
        }
        if view.phase.is_terminal() || stopping {
            return Err(KernelError::Conflict(
                "the delegated execution has ended; use agent.followup to resume it".into(),
            ));
        }
    }
    if payload.get("kind").and_then(serde_json::Value::as_str) == Some("agent_message") {
        let (count, bytes):(i64,i64)=sqlx::query_as("SELECT count(*),COALESCE(sum(length(CAST(payload_json AS BLOB))),0) FROM agena_deliveries WHERE session_id=? AND state='pending' AND json_extract(payload_json,'$.kind')='agent_message'")
            .bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
        if count >= 32 || bytes.saturating_add(encoded.len() as i64) > 128 * 1024 {
            return Err(invalid(
                "agent mailbox is full; wait for the recipient to consume accepted messages before sending more",
            ));
        }
    }
    if plugin_prompt.is_some() {
        let (count, bytes): (i64, i64) = sqlx::query_as(
            "SELECT count(*),COALESCE(sum(length(CAST(payload_json AS BLOB))),0) FROM agena_deliveries WHERE session_id=? AND state='pending' AND json_extract(payload_json,'$.kind')='plugin_prompt'",
        ).bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
        if count >= 128 || bytes.saturating_add(encoded.len() as i64) > 8 * 1024 * 1024 {
            return Err(KernelError::Busy);
        }
    }
    let id = agena_domain::CommandId::new();
    sqlx::query("INSERT INTO agena_deliveries (id,session_id,target_execution_id,business_key,payload_json,state) VALUES (?,?,?,?,?,'pending')")
        .bind(id.to_string()).bind(session.get()).bind(target.map(|id| id.to_string())).bind(business_key).bind(encoded)
        .execute(&mut *connection).await.map_err(sql_error)?;
    delivery(connection, session, id).await
}

fn delivery_plugin_prompt(payload: &serde_json::Value) -> Result<Option<PluginPrompt>> {
    if payload["kind"] != "plugin_prompt" {
        return Ok(None);
    }
    serde_json::from_value(payload.clone())
        .map(Some)
        .map_err(invalid)
}

pub(super) async fn notice(
    connection: &mut SqliteConnection,
    session: SessionId,
    message: EntryId,
    text: &str,
) -> Result<EntryId> {
    if text.len() > 256 * 1024 {
        return Err(invalid("notice exceeds 256 KiB"));
    }
    append_notice_body(connection, session, message, encode(text)?).await
}

async fn append_notice_body(
    connection: &mut SqliteConnection,
    session: SessionId,
    message: EntryId,
    body: String,
) -> Result<EntryId> {
    boundary(connection, session, message).await?;
    let row=sqlx::query("SELECT e.origin_session_id,e.execution_id,x.current_generation AS generation FROM agena_entries e JOIN agena_executions x ON x.id=e.execution_id WHERE e.id=? AND x.message_id=e.id AND (e.kind='user' OR (e.kind='notice' AND (json_extract(e.body_json,'$.kind')='plugin_command' OR EXISTS(SELECT 1 FROM agena_execution_purposes p WHERE p.execution_id=x.id))))")
        .bind(message.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?
        .ok_or_else(||invalid("notice requires an execution input anchor"))?;
    if row
        .try_get::<i64, _>("origin_session_id")
        .map_err(storage)?
        != session.get()
    {
        return Err(KernelError::Ownership);
    }
    let id:i64=sqlx::query_scalar("INSERT INTO agena_entries (origin_session_id,execution_id,generation,message_id,kind,body_json,created_at_ms) VALUES (?,?,?,?,'notice',?,?) RETURNING id").bind(session.get()).bind(row.try_get::<&str,_>("execution_id").map_err(storage)?).bind(row.try_get::<i64,_>("generation").map_err(storage)?).bind(message.get()).bind(body).bind(now_ms()).fetch_one(&mut *connection).await.map_err(sql_error)?;
    commands::append_history(connection, session, id).await?;
    EntryId::try_from(id).map_err(storage)
}
/// Read the live root selected by the canonical mapping.
pub(super) async fn local_bot_session(
    connection: &mut SqliteConnection,
    bot: uuid::Uuid,
) -> Result<Option<SessionId>> {
    sqlx::query_scalar::<_, i64>(&format!(
        "SELECT s.id FROM agena_bot_local_sessions m JOIN {} WHERE m.bot_id=?",
        crate::bot_repository::LIVE_LOCAL_SESSION,
    ))
    .bind(bot.to_string())
    .fetch_optional(connection)
    .await
    .map_err(sql_error)?
    .map(SessionId::try_from)
    .transpose()
    .map_err(storage)
}

async fn ensure_local_bot_session(
    connection: &mut SqliteConnection,
    bot: uuid::Uuid,
    title: &str,
) -> Result<Mutation> {
    let archived: Option<bool> = sqlx::query_scalar("SELECT archived FROM agena_bots WHERE id=?")
        .bind(bot.to_string())
        .fetch_optional(&mut *connection)
        .await
        .map_err(sql_error)?;
    match archived {
        None => return Err(KernelError::NotFound("Bot".into())),
        Some(true) => {
            return Err(KernelError::Conflict(
                "archived Bot history is read-only".into(),
            ));
        }
        Some(false) => {}
    }
    if let Some(session) = local_bot_session(connection, bot).await? {
        return Ok(Mutation::Session(Box::new(
            reads::metadata(connection, session).await?,
        )));
    }
    let Mutation::Session(created) =
        commands::create_session(connection, None, title, now_ms()).await?
    else {
        return Err(storage("invalid local Bot session result"));
    };
    let session = created.id;
    configure(
        connection,
        session,
        &SessionConfigurationChange {
            owner: Some(Some(agena_domain::SessionOwner {
                bot,
                surface: agena_domain::SessionSurface::Local,
                scope_key: None,
            })),
            ..Default::default()
        },
    )
    .await?;
    sqlx::query("INSERT INTO agena_bot_local_sessions (bot_id,session_id) VALUES (?,?) ON CONFLICT(bot_id) DO UPDATE SET session_id=excluded.session_id")
        .bind(bot.to_string())
        .bind(session.get())
        .execute(&mut *connection)
        .await
        .map_err(sql_error)?;
    Ok(Mutation::Session(Box::new(
        reads::metadata(connection, session).await?,
    )))
}

pub(super) async fn apply(
    connection: &mut SqliteConnection,
    command: &Command,
) -> Result<Option<Mutation>> {
    let value = match command {
        Command::EnsureLocalBotSession { bot, title } => {
            ensure_local_bot_session(connection, *bot, title).await?
        }
        Command::RecordCompaction {
            scope,
            policy_key,
            outcome,
        } => record_compaction(connection, *scope, policy_key, outcome).await?,
        Command::DeliverAndResume {
            session,
            business_key,
            payload,
            message,
            text,
        } => {
            // One commit owns both the notice and its continuation. An abrupt
            // exit cannot leave a cancelled/muted reminder queued for unrelated
            // session maintenance to rediscover later.
            let delivery =
                publish_delivery(connection, *session, None, business_key, payload).await?;
            Box::pin(commands::apply(
                connection,
                &Command::ResumeDelivery {
                    session: *session,
                    delivery: delivery.id,
                    message: *message,
                    text: text.clone(),
                },
            ))
            .await?
        }
        Command::ResumeDelivery {
            session,
            delivery: id,
            message,
            text,
        } => {
            reads::metadata(connection, *session).await?;
            let previous = delivery(connection, *session, *id).await?;
            let plugin_prompt = delivery_plugin_prompt(&previous.payload)?;
            if previous.target_execution.is_some() {
                return Err(KernelError::Conflict(
                    "execution guidance cannot start another execution".into(),
                ));
            }
            if previous.consumed {
                let row=sqlx::query("SELECT d.resume_execution_id,d.resume_generation,a.phase,x.message_id,COALESCE((SELECT p.purpose FROM agena_execution_purposes p WHERE p.execution_id=x.id),'message') AS purpose FROM agena_deliveries d JOIN agena_executions x ON x.id=d.resume_execution_id JOIN agena_attempts a ON a.execution_id=x.id AND a.generation=d.resume_generation WHERE d.id=? AND d.session_id=?")
                    .bind(id.to_string()).bind(session.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?.ok_or_else(||KernelError::Conflict("delivery was consumed by an existing execution".into()))?;
                let purpose: ExecutionPurpose = decode(&encode(
                    row.try_get::<&str, _>("purpose").map_err(storage)?,
                )?)?;
                if purpose == ExecutionPurpose::Message
                    && plugin_prompt.is_none()
                    && Some(row.try_get::<i64, _>("message_id").map_err(storage)?)
                        != message.map(EntryId::get)
                {
                    return Err(KernelError::Conflict(
                        "delivery continuation message changed".into(),
                    ));
                }
                Mutation::Execution(ExecutionView {
                    id: row
                        .try_get::<&str, _>("resume_execution_id")
                        .map_err(storage)?
                        .parse()
                        .map_err(storage)?,
                    session_id: *session,
                    message_id: EntryId::try_from(
                        row.try_get::<i64, _>("message_id").map_err(storage)?,
                    )
                    .map_err(storage)?,
                    generation: AttemptGeneration::try_from(
                        row.try_get::<i64, _>("resume_generation")
                            .map_err(storage)?,
                    )
                    .map_err(storage)?,
                    phase: decode(&encode(row.try_get::<&str, _>("phase").map_err(storage)?)?)?,
                    purpose,
                })
            } else {
                let pending: bool = sqlx::query_scalar(
                    "SELECT state='pending' FROM agena_deliveries WHERE id=? AND session_id=?",
                )
                .bind(id.to_string())
                .bind(session.get())
                .fetch_one(&mut *connection)
                .await
                .map_err(sql_error)?;
                if !pending {
                    return Err(KernelError::Conflict(
                        "delivery is no longer pending".into(),
                    ));
                }
                // A work report is a system continuation, never a retry of a
                // user request. Otherwise tools could mistake the old user
                // anchor for fresh authorization and recursively start work.
                let plugin_prompt_delivery = plugin_prompt.is_some();
                let continued = if let Some(prompt) = plugin_prompt {
                    Box::pin(commands::apply(
                        connection,
                        &Command::Send {
                            session: *session,
                            document: prompt.document(),
                            blobs: Vec::new(),
                            author: Some(prompt.author),
                            origin: None,
                            model_context: prompt.model_context,
                        },
                    ))
                    .await?
                } else if previous.wakes_agent() || matches!(
                    previous
                        .payload
                        .get("kind")
                        .and_then(serde_json::Value::as_str),
                    Some(
                        "assistant_notice"
                            | "integration_notice"
                            | "integration_instruction"
                            | "bot_instruction"
                    )
                ) {
                    let system_origin = match message {
                        None => true,
                        Some(anchor) => sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM agena_entries e
                             WHERE e.id=? AND e.origin_session_id=? AND e.message_id=e.id
                               AND e.kind='notice' AND json_extract(e.body_json,'$.kind')='plugin_command')",
                        )
                        .bind(anchor.get())
                        .bind(session.get())
                        .fetch_one(&mut *connection)
                        .await
                        .map_err(sql_error)?,
                    };
                    if system_origin && let Some(anchor) = message {
                        boundary(connection, *session, *anchor).await?;
                    }
                    Mutation::Execution(
                        start_control_execution_with_system_origin(
                            connection,
                            *session,
                            ControlExecutionPurpose::Continuation,
                            system_origin,
                        )
                        .await?,
                    )
                } else {
                    Box::pin(commands::apply(
                        connection,
                        &Command::Continue {
                            session: *session,
                            message: message.ok_or_else(|| {
                                invalid("user continuation requires its original input")
                            })?,
                        },
                    ))
                    .await?
                };
                let Mutation::Execution(execution) = continued else {
                    return Err(storage("invalid delivery continuation result"));
                };
                let entry = if plugin_prompt_delivery {
                    execution.message_id
                } else {
                    notice(connection, *session, execution.message_id, text).await?
                };
                sqlx::query("UPDATE agena_deliveries SET state='consumed',result_entry_id=?,resume_execution_id=?,resume_generation=? WHERE id=? AND session_id=? AND state='pending'")
                    .bind(entry.get()).bind(execution.id.to_string()).bind(execution.generation.get()).bind(id.to_string()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
                activity::acknowledge_notice_output(connection, &previous).await?;
                Mutation::Execution(execution)
            }
        }
        Command::PresentInteraction {
            session,
            interaction,
        } => {
            reads::metadata(connection, *session).await?;
            let row=sqlx::query("SELECT i.tool_id,i.request_json,i.decision_json,i.remember_json,i.created_at_ms AS interaction_created_at_ms,i.decided_at_ms AS interaction_decided_at_ms,e.revision FROM agena_interactions i JOIN agena_entries e ON e.interaction_id=i.id WHERE i.id=? AND i.session_id=? AND e.origin_session_id=?").bind(interaction.get()).bind(session.get()).bind(session.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?.ok_or(KernelError::Ownership)?;
            let mut view = reads::interaction_row(*interaction, &row)?;
            if view.decision.is_none()
                && let InteractionRequest::Input { request } = &mut view.request
                && request.presented_at.is_none()
            {
                request.presented_at = Some(chrono::Utc::now());
                sqlx::query("UPDATE agena_interactions SET request_json=? WHERE id=?")
                    .bind(encode(&view.request)?)
                    .bind(interaction.get())
                    .execute(&mut *connection)
                    .await
                    .map_err(sql_error)?;
                sqlx::query("UPDATE agena_entries SET revision=revision+1 WHERE interaction_id=?")
                    .bind(interaction.get())
                    .execute(&mut *connection)
                    .await
                    .map_err(sql_error)?;
                view.revision = view.revision.next().map_err(storage)?;
            }
            Mutation::InteractionView(Box::new(view))
        }
        Command::CreateConfigured {
            workspace_id,
            title,
            configuration,
        } => {
            let id = create_configured(connection, Some(*workspace_id), title, configuration).await?;
            Mutation::Session(Box::new(reads::metadata(connection, id).await?))
        }
        Command::CreateGlobal {
            title,
            configuration,
        } => {
            let id = create_configured(connection, None, title, configuration).await?;
            Mutation::Session(Box::new(reads::metadata(connection, id).await?))
        }
        Command::CreateSeededAgent {
            parent,
            title,
            configuration: config,
        } => {
            if config.parent_session_id != Some(*parent)
                || config.relation_kind != SessionRelationKind::Subagent
                || config.agent.is_none()
            {
                return Err(invalid("a seeded agent requires a declared subagent identity"));
            }
            let source = configuration(connection, *parent).await?;
            let nested_cordis = source.agent.as_ref().is_some_and(|agent| agent.cordis.is_some())
                && config.agent.as_ref().is_some_and(|agent| agent.cordis.is_some())
                && source.channel_authority.is_none();
            if source.channel_authority != config.channel_authority
                || (source.relation_kind.is_subagent() && !nested_cordis)
            {
                return Err(KernelError::Ownership);
            }
            let workspace_id = reads::metadata(connection, *parent).await?.workspace_id;
            let id = create_configured(connection, workspace_id, title, config).await?;
            agent_seed::capture(connection, *parent, id).await?;
            Mutation::Session(Box::new(reads::metadata(connection, id).await?))
        }
        Command::DetachGlobal { session, guard } => {
            let row = sqlx::query("SELECT metadata_version,control_version,parent_session_id,deleted_at_ms FROM agena_sessions WHERE id=?")
                .bind(session.get()).fetch_optional(&mut *connection).await.map_err(sql_error)?
                .ok_or_else(|| KernelError::NotFound("session".into()))?;
            let tombstone_guard = guard.metadata_version == 0
                && guard.control_version == 0
                && row
                    .try_get::<Option<i64>, _>("deleted_at_ms")
                    .map_err(storage)?
                    .is_some();
            if !tombstone_guard
                && (row.try_get::<i64, _>("metadata_version").map_err(storage)?
                    != guard.metadata_version
                    || row.try_get::<i64, _>("control_version").map_err(storage)?
                        != guard.control_version)
            {
                return Err(KernelError::Conflict("global detach root changed".into()));
            }
            if row
                .try_get::<Option<i64>, _>("parent_session_id")
                .map_err(storage)?
                .is_some()
            {
                return Err(KernelError::Conflict(
                    "global detach requires a registry root".into(),
                ));
            }
            const TREE: &str = "WITH RECURSIVE tree(id) AS (SELECT id FROM agena_sessions WHERE id=? UNION SELECT s.id FROM agena_sessions s JOIN tree t ON s.parent_session_id=t.id)";
            let invalid: bool = sqlx::query_scalar(&format!("{TREE} SELECT EXISTS(SELECT 1 FROM tree t JOIN agena_sessions s ON s.id=t.id WHERE json_type(s.configuration_json)!='object') OR EXISTS(SELECT 1 FROM tree t JOIN agena_assistant_reminders r ON r.source_session_id=t.id WHERE json_type(r.reminder_json)!='object')"))
                .bind(session.get()).fetch_one(&mut *connection).await.map_err(sql_error)?;
            if invalid {
                return Err(KernelError::Conflict(
                    "global detach subtree has invalid configuration or reminder payload".into(),
                ));
            }
            let busy_sql = format!(
                "{TREE} SELECT EXISTS(SELECT 1 FROM tree t JOIN agena_attempts a ON a.session_id=t.id WHERE a.phase IN ('queued','running')) OR EXISTS(SELECT 1 FROM tree t JOIN agena_interactions i ON i.session_id=t.id WHERE i.decision_json IS NULL) OR EXISTS(SELECT 1 FROM tree t JOIN agena_sessions s ON s.id=t.id WHERE s.agent_status IN ('created','running')) OR EXISTS(SELECT 1 FROM tree t JOIN agena_background_activities b ON b.session_id=t.id WHERE b.phase='running') OR EXISTS(SELECT 1 FROM tree t JOIN agena_deliveries d ON d.session_id=t.id WHERE d.state IN ('pending','claimed')) OR EXISTS(SELECT 1 FROM tree t JOIN agena_assistant_reminders r ON r.source_session_id=t.id WHERE r.state='delivering')"
            );
            let busy: bool = sqlx::query_scalar(&busy_sql)
                .bind(session.get())
                .fetch_one(&mut *connection)
                .await
                .map_err(sql_error)?;
            if busy {
                return Err(KernelError::Conflict(
                    "global detach subtree has pending or active work".into(),
                ));
            }
            let total: i64 = sqlx::query_scalar(&format!("{TREE} SELECT count(*) FROM tree"))
                .bind(session.get())
                .fetch_one(&mut *connection)
                .await
                .map_err(sql_error)?;
            let changed = sqlx::query(&format!("{TREE} UPDATE agena_sessions SET workspace_id=NULL,configuration_json=json_remove(json_set(configuration_json,'$.effective_workspace_root',NULL),'$.additional_working_directories','$.working_directory'),metadata_version=metadata_version+1,control_version=control_version+1,updated_at_ms=MAX(updated_at_ms,?) WHERE id IN (SELECT id FROM tree) AND (workspace_id IS NOT NULL OR json_type(configuration_json,'$.effective_workspace_root') NOT IN ('null') AND json_type(configuration_json,'$.effective_workspace_root') IS NOT NULL OR json_type(configuration_json,'$.additional_working_directories') IS NOT NULL OR json_type(configuration_json,'$.working_directory') IS NOT NULL)"))
                .bind(session.get()).bind(now_ms()).execute(&mut *connection).await.map_err(sql_error)?.rows_affected();
            let reminders = sqlx::query(&format!("{TREE} UPDATE agena_assistant_reminders SET workspace_id=NULL,reminder_json=json_set(reminder_json,'$.workspace_id',NULL) WHERE source_session_id IN (SELECT id FROM tree) AND (workspace_id IS NOT NULL OR json_type(reminder_json,'$.workspace_id') IS NOT 'null')"))
                .bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?.rows_affected();
            Mutation::DetachedGlobal(DetachGlobalResult {
                root: *session,
                affected_sessions: total as u64,
                changed_sessions: changed,
                changed_reminders: reminders,
            })
        }
        Command::Configure { session, change } => configure(connection, *session, change).await?,
        Command::RegisterWorkingDirectory {
            session,
            metadata_version,
            workspace_root,
            directory,
            access,
        } => {
            register_working_directory(
                connection,
                *session,
                *metadata_version,
                workspace_root,
                directory,
                *access,
            )
            .await?
        }
        Command::RemoveWorkingDirectory {
            session,
            metadata_version,
            directory,
        } => remove_working_directory(connection, *session, *metadata_version, directory).await?,
        Command::RecoverChannelAuthority { session, recovery } => {
            recover_channel_authority(connection, *session, recovery).await?
        }
        Command::FinishAgent {
            session,
            agent,
            business_key,
            payload,
        } => {
            let config = configuration(connection, *session).await?;
            if config
                .agent
                .as_ref()
                .is_none_or(|previous| previous.name != agent.name)
                || config.relation_kind != SessionRelationKind::Subagent
                || !agent.status.is_terminal()
            {
                return Err(KernelError::Ownership);
            }
            let parent = config.parent_session_id.ok_or(KernelError::Ownership)?;
            let outcome = configure(
                connection,
                *session,
                &SessionConfigurationChange {
                    agent: Some(Some(agent.clone())),
                    ..Default::default()
                },
            )
            .await?;
            if config.agent.as_ref().is_some_and(SessionAgentConfiguration::delivers_to_parent) {
                publish_delivery(connection, parent, None, business_key, payload).await?;
            }
            outcome
        }

        Command::Fork {
            session,
            through,
            rewind,
            conversation_mode,
            management,
            external_agent,
        } => {
            fork(
                connection,
                *session,
                *through,
                *rewind,
                *conversation_mode,
                management.as_ref(),
                external_agent.as_ref(),
            )
            .await?
        }
        Command::ImportExternalAgent {
            workspace_id,
            agent,
            title,
            link,
            turns,
            state,
            replace_view,
        } => {
            super::external_agent::import(
                connection,
                *workspace_id,
                agent.clone(),
                title,
                link,
                turns,
                state,
                *replace_view,
            )
            .await?
        }
        Command::DetachExternalAgent { session, expected } => {
            super::external_agent::detach(connection, *session, expected).await?
        }
        Command::Withdraw { session, message } => withdraw(connection, *session, *message).await?,
        Command::Truncate {
            session,
            message,
            external_agent,
        } => truncate(connection, *session, *message, external_agent.as_deref()).await?,
        Command::Clear { session, mode } => clear(connection, *session, *mode).await?,
        Command::DeleteSession { session, guard } => {
            if let Some(guard) = guard {
                check_delete(connection, *session, guard).await?;
            }
            delete(connection, *session).await?
        }
        Command::StartControlExecution { session, purpose } => {
            Mutation::Execution(start_control_execution(connection, *session, *purpose).await?)
        }
        Command::Continue { session, message } => {
            boundary(connection, *session, *message).await?;
            let id: Option<String> = sqlx::query_scalar(
                "SELECT id FROM agena_executions WHERE session_id=? AND message_id=?",
            )
            .bind(session.get())
            .bind(message.get())
            .fetch_optional(&mut *connection)
            .await
            .map_err(sql_error)?;
            if let Some(id) = id {
                let execution = id.parse().map_err(storage)?;
                let (view, _) = reads::execution(connection, *session, execution).await?;
                let newer_control: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM agena_executions x JOIN agena_execution_purposes p ON p.execution_id=x.id WHERE x.session_id=? AND x.message_id>?)",
                )
                .bind(session.get())
                .bind(message.get())
                .fetch_one(&mut *connection)
                .await
                .map_err(sql_error)?;
                if view.purpose == ExecutionPurpose::Message && !newer_control {
                    Box::pin(commands::apply(
                        connection,
                        &Command::Retry {
                            session: *session,
                            execution,
                        },
                    ))
                    .await?
                } else {
                    // A continuation after control work needs a fresh anchor:
                    // retrying an older user anchor would hide newer context.
                    Mutation::Execution(
                        start_control_execution_with_system_origin(
                            connection,
                            *session,
                            ControlExecutionPurpose::Continuation,
                            view.purpose != ExecutionPurpose::Message,
                        )
                        .await?,
                    )
                }
            } else {
                let kind: String = sqlx::query_scalar("SELECT kind FROM agena_entries WHERE id=?")
                    .bind(message.get())
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(sql_error)?;
                if kind != "user" {
                    return Err(KernelError::Ownership);
                }
                Mutation::Execution(
                    start_control_execution(
                        connection,
                        *session,
                        ControlExecutionPurpose::Continuation,
                    )
                    .await?,
                )
            }
        }
        Command::Notice { scope, text } => {
            let view = commands::check_scope(connection, *scope, true).await?;
            Mutation::Checkpoint(notice(connection, scope.session, view.message_id, text).await?)
        }
        Command::Deliver {
            session,
            business_key,
            payload,
        } => Mutation::Delivery(
            publish_delivery(connection, *session, None, business_key, payload).await?,
        ),
        Command::DeliverToExecution {
            session,
            execution,
            business_key,
            payload,
        } => Mutation::Delivery(
            publish_delivery(
                connection,
                *session,
                Some(*execution),
                business_key,
                payload,
            )
            .await?,
        ),
        Command::ConsumeDelivery {
            session,
            delivery: id,
            message,
            text,
        } => {
            reads::metadata(connection, *session).await?;
            let previous = delivery(connection, *session, *id).await?;
            if let Some(execution) = previous.target_execution {
                let (target, _) = reads::execution(connection, *session, execution).await?;
                if target.message_id != *message {
                    return Err(KernelError::Ownership);
                }
                if previous.entry.is_none() && target.phase != ExecutionPhase::Running {
                    return Err(KernelError::Conflict(
                        "execution guidance is no longer active".into(),
                    ));
                }
            }
            if let Some(entry) = previous.entry {
                Mutation::Checkpoint(entry)
            } else {
                let pending: bool = sqlx::query_scalar(
                    "SELECT state='pending' FROM agena_deliveries WHERE id=? AND session_id=?",
                )
                .bind(id.to_string())
                .bind(session.get())
                .fetch_one(&mut *connection)
                .await
                .map_err(sql_error)?;
                if !pending {
                    return Err(KernelError::Conflict(
                        "delivery is no longer pending".into(),
                    ));
                }
                let entry = if let Some(prompt) = delivery_plugin_prompt(&previous.payload)? {
                    if previous.target_execution.is_none() {
                        return Err(KernelError::Conflict(
                            "A detached plugin prompt requires a new turn".into(),
                        ));
                    }
                    append_notice_body(
                        connection,
                        *session,
                        *message,
                        encode_plugin_prompt(&prompt)?,
                    )
                    .await?
                } else {
                    notice(connection, *session, *message, text).await?
                };
                sqlx::query("UPDATE agena_deliveries SET state='consumed',result_entry_id=? WHERE id=? AND session_id=? AND state='pending'").bind(entry.get()).bind(id.to_string()).bind(session.get()).execute(&mut *connection).await.map_err(sql_error)?;
                activity::acknowledge_notice_output(connection, &previous).await?;
                Mutation::Checkpoint(entry)
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

async fn create_configured(
    connection: &mut SqliteConnection,
    workspace_id: Option<i64>,
    title: &str,
    config: &SessionConfiguration,
) -> Result<SessionId> {
    if workspace_id.is_none()
        && (config.effective_workspace_root.is_some() || config.working_directory.is_some())
    {
        return Err(invalid("global sessions cannot have a workspace root"));
    }
    let created = commands::create_session(connection, workspace_id, title, now_ms()).await?;
    let Mutation::Session(metadata) = created else {
        return Err(storage("invalid create result"));
    };
    configure(
        connection,
        metadata.id,
        &SessionConfigurationChange {
            title_state: Some(config.title_state.clone()),
            message_queue_paused: Some(config.message_queue_paused),
            parent_session_id: config.parent_session_id,
            relation_kind: Some(config.relation_kind),
            external_agent: config.external_agent.clone(),
            external_agent_link: None,
            external_agent_directories: (!config.external_agent_directories.is_empty())
                .then(|| config.external_agent_directories.clone()),
            external_agent_selection: (!config.external_agent_selection.is_empty()).then(|| {
                ExternalAgentSelectionChange {
                    expected: Default::default(),
                    selection: config.external_agent_selection.clone(),
                }
            }),
            external_agent_options: None,
            conversation: Some(config.conversation.clone()),
            prompts: Some(config.prompts.clone()),
            profile: Some(config.profile.clone()),
            selection_defaults: Some(config.selection_defaults.clone()),
            permission: Some(config.permission.clone()),
            permission_profile: Some(config.permission_profile.clone()),
            permission_ceiling: Some(config.permission_ceiling.clone()),
            permission_ceiling_layers: Some(config.permission_ceiling_layers.clone()),
            channel_authority: config.channel_authority.clone(),
            owner: Some(config.owner.clone()),
            capability_denied_tool_names: Some(config.capability_denied_tool_names.clone()),
            effective_workspace_root: Some(config.effective_workspace_root.clone()),
            working_directory: Some(config.working_directory.clone()),
            worktree: config.worktree.clone().map(SessionWorktreeChange::Attach),
            team_name: Some(config.team_name.clone()),
            task_list_id: Some(config.task_list_id.clone()),
            agent: Some(config.agent.clone()),
            pending_model_switch_context: Some(config.pending_model_switch_context.clone()),
        },
    )
    .await?;
    Ok(metadata.id)
}

/// Apply the paused presentation at the write boundary, never by loading
/// configuration documents on the compact session-list read path.
pub(super) async fn refresh_paused_summary(
    connection: &mut SqliteConnection,
    session: SessionId,
) -> Result<()> {
    sqlx::query("UPDATE agena_session_statistics SET processing_state='ready' WHERE session_id=? AND running_executions=0 AND queued_executions>0 AND EXISTS(SELECT 1 FROM agena_sessions s WHERE s.id=? AND COALESCE(json_extract(s.configuration_json,'$.message_queue_paused'),0)=1)")
        .bind(session.get()).bind(session.get()).execute(connection).await.map_err(sql_error)?;
    Ok(())
}

pub(super) async fn rounds(
    backend: &Backend,
    session: SessionId,
    after: Option<RoundId>,
    limit: usize,
) -> Result<ReadView<Vec<ProviderRoundView>>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::metadata(&mut tx, session).await?;
    let rows=sqlx::query("SELECT id,provider_state_bytes FROM agena_rounds WHERE session_id=? AND id>? ORDER BY id LIMIT ?").bind(session.get()).bind(after.map_or(0,|id|id.get())).bind(limit.clamp(1,128) as i64).fetch_all(&mut *tx).await.map_err(sql_error)?;
    let mut values = Vec::new();
    let mut bytes = 0usize;
    for row in rows {
        let id =
            RoundId::try_from(row.try_get::<i64, _>("id").map_err(storage)?).map_err(storage)?;
        let cost = row
            .try_get::<i64, _>("provider_state_bytes")
            .map_err(storage)? as usize
            + 10000 * 16
            + 512;
        if !values.is_empty() && bytes + cost > 4 * 1024 * 1024 {
            break;
        }
        let row=sqlx::query("SELECT execution_id,phase,provider_state_json,created_at_ms,finished_at_ms FROM agena_rounds WHERE id=?").bind(id.get()).fetch_one(&mut *tx).await.map_err(sql_error)?;
        let state = row
            .try_get::<Option<&str>, _>("provider_state_json")
            .map_err(storage)?;
        let input: Vec<i64> = sqlx::query_scalar(
            "SELECT entry_id FROM agena_round_inputs WHERE round_id=? ORDER BY start_ordinal,block_ordinal LIMIT 10001",
        )
        .bind(id.get())
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        if input.len() > 10000 {
            return Err(storage("round input exceeds identity budget"));
        }
        values.push(ProviderRoundView {
            execution_id: row
                .try_get::<&str, _>("execution_id")
                .map_err(storage)?
                .parse()
                .map_err(storage)?,
            created_at_ms: row.try_get("created_at_ms").map_err(storage)?,
            finished_at_ms: row.try_get("finished_at_ms").map_err(storage)?,
            id,
            phase: decode(&encode(&row.try_get::<&str, _>("phase").map_err(storage)?)?)?,
            inputs: input
                .into_iter()
                .map(EntryId::try_from)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(storage)?,
            provider_state: state.map(decode).transpose()?,
        });
        bytes += cost;
    }
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&values)?;
    backend.wrap_read(session, values, bytes)
}
pub(super) async fn read_delivery(
    backend: &Backend,
    session: SessionId,
    id: agena_domain::CommandId,
) -> Result<ReadView<DeliveryView>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::metadata(&mut tx, session).await?;
    let value = delivery(&mut tx, session, id).await?;
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}

pub(super) async fn resumed_delivery(
    backend: &Backend,
    session: SessionId,
    execution: ExecutionId,
    generation: AttemptGeneration,
) -> Result<ReadView<Option<DeliveryView>>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::execution(&mut tx, session, execution).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM agena_deliveries WHERE session_id=? AND resume_execution_id=? AND resume_generation=? AND state='consumed' LIMIT 2"
    ).bind(session.get()).bind(execution.to_string()).bind(generation.get())
        .fetch_all(&mut *tx).await.map_err(storage)?;
    if ids.len() > 1 {
        return Err(KernelError::Conflict(
            "ambiguous continuation delivery origin".into(),
        ));
    }
    let value = match ids.first() {
        Some(id) => Some(delivery(&mut tx, session, id.parse().map_err(storage)?).await?),
        None => None,
    };
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}

pub(super) async fn pending_deliveries(
    backend: &Backend,
    session: SessionId,
    after: Option<agena_domain::CommandId>,
    limit: usize,
) -> Result<ReadView<Vec<DeliveryView>>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::metadata(&mut tx, session).await?;
    let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM agena_deliveries WHERE session_id=?1 AND state='pending' AND rowid>COALESCE((SELECT rowid FROM agena_deliveries WHERE session_id=?1 AND id=?2),0) ORDER BY rowid LIMIT ?3")
        .bind(session.get()).bind(after.map(|id|id.to_string())).bind(limit.clamp(1,64) as i64).fetch_all(&mut *tx).await.map_err(sql_error)?;
    let mut values = Vec::with_capacity(ids.len());
    for id in ids {
        values.push(delivery(&mut tx, session, id.parse().map_err(storage)?).await?);
    }
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&values)?;
    backend.wrap_read(session, values, bytes)
}

pub(super) async fn find_agent(
    backend: &Backend,
    parent: SessionId,
    agent_name: &str,
) -> Result<ReadView<Option<SessionId>>> {
    backend.cache.ensure_open()?;
    if agent_name.is_empty() || agent_name.len() > 4096 {
        return Err(invalid("invalid agent identity"));
    }
    let _read = backend
        .control_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::metadata(&mut tx, parent).await?;
    let id:Option<i64>=sqlx::query_scalar("SELECT id FROM agena_sessions WHERE parent_session_id=? AND agent_name=? AND deleted_at_ms IS NULL ORDER BY id LIMIT 1")
        .bind(parent.get()).bind(agent_name).fetch_optional(&mut *tx).await.map_err(sql_error)?;
    let value = id.map(SessionId::try_from).transpose().map_err(storage)?;
    backend.wrap_read(parent, value, std::mem::size_of::<Option<SessionId>>())
}

pub(super) async fn agent_catalog(
    backend: &Backend,
    parent: SessionId,
    limit: usize,
) -> Result<ReadView<Vec<AgentCatalogMember>>> {
    backend.cache.ensure_open()?;
    let _read = backend.control_reads.clone().try_acquire_owned().map_err(|_| KernelError::Busy)?;
    let mut tx = backend.reader.get_sqlite_connection_pool().begin().await.map_err(storage)?;
    let metadata = reads::metadata(&mut tx, parent).await?;
    let rows = sqlx::query(
        "WITH RECURSIVE tree(id, depth, position) AS (
            SELECT ?1, 0, ''
            UNION ALL
            SELECT c.id, t.depth+1, t.position || printf('%020d/',c.id)
            FROM tree t JOIN agena_sessions c ON c.parent_session_id=t.id
            WHERE c.deleted_at_ms IS NULL AND c.workspace_id=?2 AND c.relation_kind='subagent'
                AND c.owner_bot_id IS NULL AND c.agent_name IS NOT NULL AND t.depth<128
                AND json_extract(c.configuration_json,'$.channel_authority') IS NULL
                AND json_extract(c.configuration_json,'$.agent.workflow') IS NULL
                AND (json_extract(c.configuration_json,'$.agent.cordis') IS NULL
                     OR EXISTS(SELECT 1 FROM agena_executions e WHERE e.session_id=c.id))
            ORDER BY 3 LIMIT ?3
         )
         SELECT s.id,s.parent_session_id,s.agent_name,tree.depth,
                COALESCE(json_extract(s.configuration_json,'$.agent.cordis.label'),s.title) AS label,
                json_extract(s.configuration_json,'$.agent.cordis.reserved_id') AS reserved_id,
                stats.running_executions>0 AS running
         FROM tree JOIN agena_sessions s ON s.id=tree.id
         JOIN agena_session_statistics stats ON stats.session_id=s.id
         WHERE tree.depth>0 ORDER BY tree.position",
    )
    .bind(parent.get()).bind(metadata.workspace_id).bind((limit.clamp(1, 1025) + 1) as i64)
    .fetch_all(&mut *tx).await.map_err(sql_error)?;
    let values = rows.iter().map(|row| {
        Ok(AgentCatalogMember {
            id: SessionId::try_from(row.try_get::<i64, _>("id").map_err(storage)?).map_err(storage)?,
            parent: SessionId::try_from(row.try_get::<i64, _>("parent_session_id").map_err(storage)?).map_err(storage)?,
            name: row.try_get("agent_name").map_err(storage)?,
            label: row.try_get("label").map_err(storage)?,
            depth: row.try_get("depth").map_err(storage)?,
            running: row.try_get("running").map_err(storage)?,
            reserved_id: row.try_get("reserved_id").map_err(storage)?,
        })
    }).collect::<Result<Vec<_>>>()?;
    tx.rollback().await.map_err(storage)?;
    let bytes = modeled_read_bytes(&values)?;
    backend.wrap_read(parent, values, bytes)
}

pub(super) async fn active_agent_count(
    backend: &Backend,
    root: SessionId,
) -> Result<ReadView<u64>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .control_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend.reader.get_sqlite_connection_pool().begin().await.map_err(storage)?;
    let metadata = reads::metadata(&mut tx, root).await?;
    // Start at occupied sessions so a long history of idle children doesn't
    // make admission scan the entire catalog.
    let count: i64 = sqlx::query_scalar(
        "WITH RECURSIVE occupied(id) AS (
            SELECT id FROM agena_sessions
            WHERE deleted_at_ms IS NULL AND agent_status IN ('created','running')
            UNION
            SELECT session_id FROM agena_attempts WHERE phase IN ('queued','running')
        ), ancestry(parent, depth) AS (
            SELECT s.parent_session_id, 1 FROM occupied o JOIN agena_sessions s ON s.id=o.id
            WHERE s.parent_session_id < s.id AND s.workspace_id=?2
                AND s.deleted_at_ms IS NULL AND s.relation_kind='subagent'
                AND s.agent_name IS NOT NULL AND s.owner_bot_id IS NULL
                AND json_extract(s.configuration_json,'$.channel_authority') IS NULL
                AND json_extract(s.configuration_json,'$.agent.workflow') IS NULL
            UNION ALL
            SELECT s.parent_session_id, a.depth+1
            FROM ancestry a JOIN agena_sessions s ON s.id=a.parent
            WHERE a.parent>?1 AND a.depth<128 AND s.parent_session_id < s.id AND s.workspace_id=?2
                AND s.deleted_at_ms IS NULL AND s.relation_kind='subagent'
                AND s.agent_name IS NOT NULL AND s.owner_bot_id IS NULL
                AND json_extract(s.configuration_json,'$.channel_authority') IS NULL
                AND json_extract(s.configuration_json,'$.agent.workflow') IS NULL
        )
        SELECT count(*) FROM ancestry WHERE parent=?1",
    )
    .bind(root.get())
    .bind(metadata.workspace_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.rollback().await.map_err(storage)?;
    backend.wrap_read(root, u64::try_from(count).map_err(storage)?, std::mem::size_of::<u64>())
}

pub(super) async fn history_after(
    backend: &Backend,
    session: SessionId,
    after: Option<EntryId>,
    limit: usize,
) -> Result<ReadView<HistoryPage>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .content_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    let metadata = reads::metadata(&mut tx, session).await?;
    let (sequence, ordinal) = if let Some(after) = after {
        boundary(&mut tx, session, after).await?
    } else {
        (-1, -1)
    };
    let limit = limit.clamp(1, 200);
    let segments=sqlx::query("SELECT sequence,segment_id,first_ordinal,end_ordinal FROM agena_session_segments WHERE session_id=? AND sequence>=? ORDER BY sequence LIMIT ?")
        .bind(session.get()).bind(sequence).bind((limit+2) as i64).fetch_all(&mut *tx).await.map_err(sql_error)?;
    metrics::add(&backend.live.diagnostics().0.history_queries, 2);
    let mut selected = Vec::<i64>::with_capacity(limit);
    let mut bytes = 0usize;
    let mut next = None;
    let mut has_more = false;
    'segments: for segment in segments {
        let seq: i64 = segment.try_get("sequence").map_err(storage)?;
        let first = segment
            .try_get::<i64, _>("first_ordinal")
            .map_err(storage)?
            .max(if seq == sequence { ordinal + 1 } else { 0 });
        let rows=sqlx::query("SELECT m.entry_id,m.ordinal,e.body_bytes FROM agena_segment_entries m JOIN agena_entries e ON e.id=m.entry_id WHERE m.segment_id=? AND m.ordinal>=? AND m.ordinal<? ORDER BY m.ordinal LIMIT ?")
            .bind(segment.try_get::<i64,_>("segment_id").map_err(storage)?).bind(first).bind(segment.try_get::<i64,_>("end_ordinal").map_err(storage)?).bind((limit+1-selected.len()) as i64).fetch_all(&mut *tx).await.map_err(sql_error)?;
        metrics::add(&backend.live.diagnostics().0.history_queries, 1);
        metrics::add(
            &backend.live.diagnostics().0.history_candidate_rows,
            rows.len(),
        );
        for row in rows {
            let charge = usize::try_from(row.try_get::<i64, _>("body_bytes").map_err(storage)?)
                .map_err(storage)?
                .saturating_add(512);
            if selected.len() == limit || bytes.saturating_add(charge) > 1024 * 1024 {
                if selected.is_empty() {
                    return Err(KernelError::Busy);
                }
                has_more = true;
                break 'segments;
            }
            selected.push(row.try_get("entry_id").map_err(storage)?);
            bytes += charge;
            next = Some(HistoryCursor {
                session,
                membership: metadata.membership_generation,
                segment_sequence: seq,
                ordinal: u32::try_from(row.try_get::<i64, _>("ordinal").map_err(storage)?)
                    .map_err(storage)?,
                anchor: Some(
                    EntryId::try_from(row.try_get::<i64, _>("entry_id").map_err(storage)?)
                        .map_err(storage)?,
                ),
            });
        }
    }
    let mut entries = Vec::with_capacity(selected.len());
    if !selected.is_empty() {
        let rows=sqlx::query("SELECT e.*,EXISTS(SELECT 1 FROM agena_attempts started WHERE started.execution_id=e.execution_id AND started.started_at_ms IS NOT NULL) AS execution_started,CASE WHEN e.kind='user' THEN (SELECT x.current_generation FROM agena_executions x WHERE x.id=e.execution_id) ELSE e.generation END AS execution_generation,(SELECT a.response_entry_id FROM agena_attempts a WHERE a.execution_id=e.execution_id AND a.generation=e.generation) AS response_entry_id,(SELECT a.phase FROM agena_attempts a WHERE a.execution_id=e.execution_id AND a.generation=CASE WHEN e.kind='user' THEN (SELECT x.current_generation FROM agena_executions x WHERE x.id=e.execution_id) ELSE e.generation END) AS execution_phase FROM agena_entries e WHERE e.id IN (SELECT value FROM json_each(?))")
            .bind(encode(&selected)?).fetch_all(&mut *tx).await.map_err(sql_error)?;
        metrics::add(&backend.live.diagnostics().0.history_queries, 1);
        metrics::add(&backend.live.diagnostics().0.history_entry_rows, rows.len());
        let mut by_id = std::collections::HashMap::with_capacity(rows.len());
        for row in rows {
            metrics::add(
                &backend.live.diagnostics().0.history_entry_body_bytes,
                row.try_get::<Option<&str>, _>("body_json")
                    .map_err(storage)?
                    .map_or(0, str::len),
            );
            by_id.insert(
                row.try_get::<i64, _>("id").map_err(storage)?,
                reads::entry_row(&row)?,
            );
        }
        for id in selected {
            entries.push(
                by_id
                    .remove(&id)
                    .ok_or_else(|| storage("history entry disappeared"))?,
            );
        }
    }
    let value = HistoryPage {
        metadata,
        entries,
        next: has_more.then_some(next).flatten(),
        has_more,
    };
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}

pub(super) async fn background_activities(
    backend: &Backend,
    session: Option<SessionId>,
    after: Option<agena_domain::ActivityId>,
    active_only: bool,
    limit: usize,
) -> Result<ReadView<Vec<BackgroundActivityView>>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .control_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    if let Some(session) = session {
        reads::metadata(&mut tx, session).await?;
    }
    let mut query = sqlx::QueryBuilder::new(
        "SELECT a.* FROM agena_background_activities a JOIN agena_sessions s ON s.id=a.session_id WHERE s.deleted_at_ms IS NULL AND a.id>",
    );
    query.push_bind(after.map(|id| id.to_string()).unwrap_or_default());
    if let Some(session) = session {
        query.push(" AND a.session_id=").push_bind(session.get());
    }
    if active_only {
        query.push(" AND a.phase='running'");
    }
    query
        .push(" ORDER BY a.id LIMIT ")
        .push_bind(limit.clamp(1, 256) as i64);
    let rows = query.build().fetch_all(&mut *tx).await.map_err(sql_error)?;
    let value = rows
        .iter()
        .map(activity::view)
        .collect::<Result<Vec<_>>>()?;
    let bytes = modeled_read_bytes(&value)?;
    if let Some(session) = session {
        backend.wrap_read(session, value, bytes)
    } else {
        Ok(ReadView::from_lease(
            value,
            backend.views.reserve_owned(ReadOwner::Shared, bytes)?,
        ))
    }
}

fn prompt_status_row(row: &sqlx::sqlite::SqliteRow) -> Result<PromptWindowStatus> {
    let entry = |name| {
        row.try_get::<Option<i64>, _>(name)
            .map_err(storage)?
            .map(EntryId::try_from)
            .transpose()
            .map_err(storage)
    };
    let tokens = |name| {
        row.try_get::<Option<i64>, _>(name)
            .map_err(storage)?
            .map(u64::try_from)
            .transpose()
            .map_err(storage)
    };
    Ok(PromptWindowStatus {
        generation: u64::try_from(row.try_get::<i64, _>("rewrite_epoch").map_err(storage)?)
            .map_err(storage)?,
        checkpoint_entry_id: entry("checkpoint_entry_id")?,
        through_entry_id: entry("through_entry_id")?,
        policy_key: row.try_get("policy_key").map_err(storage)?,
        consecutive_compaction_failures: u32::try_from(
            row.try_get::<i64, _>("consecutive_compaction_failures")
                .map_err(storage)?,
        )
        .map_err(storage)?,
        auto_compaction_disabled: row.try_get("auto_compaction_disabled").map_err(storage)?,
        native_compaction_unavailable: row
            .try_get("native_compaction_unavailable")
            .map_err(storage)?,
        last_before_tokens: tokens("last_before_tokens")?,
        last_after_tokens: tokens("last_after_tokens")?,
    })
}
async fn record_compaction(
    connection: &mut SqliteConnection,
    scope: port::Scope,
    key: &str,
    outcome: &CompactionPolicyOutcome,
) -> Result<Mutation> {
    commands::check_scope(connection, scope, true).await?;
    if key.is_empty() || key.len() > 1024 {
        return Err(invalid("compaction policy key must contain 1..1024 bytes"));
    }
    let row = sqlx::query("SELECT * FROM agena_prompt_windows WHERE session_id=?")
        .bind(scope.session.get())
        .fetch_one(&mut *connection)
        .await
        .map_err(sql_error)?;
    let mut status = prompt_status_row(&row)?;
    if status.policy_key.as_deref() != Some(key) {
        status.policy_key = Some(key.to_owned());
        status.consecutive_compaction_failures = 0;
        status.auto_compaction_disabled = false;
        status.native_compaction_unavailable = false;
        status.last_before_tokens = None;
        status.last_after_tokens = None;
    }
    match outcome {
        CompactionPolicyOutcome::Succeeded {
            native,
            before_tokens,
            after_tokens,
        } => {
            status.consecutive_compaction_failures = 0;
            status.auto_compaction_disabled = false;
            if *native {
                status.native_compaction_unavailable = false;
            }
            status.last_before_tokens = *before_tokens;
            status.last_after_tokens = *after_tokens;
        }
        CompactionPolicyOutcome::Failed => {
            status.consecutive_compaction_failures =
                (status.consecutive_compaction_failures + 1).min(3);
            status.auto_compaction_disabled = status.consecutive_compaction_failures >= 3;
        }
        CompactionPolicyOutcome::NativeUnavailable => status.native_compaction_unavailable = true,
        CompactionPolicyOutcome::Unchanged => {}
    }
    let before = status
        .last_before_tokens
        .map(i64::try_from)
        .transpose()
        .map_err(invalid)?;
    let after = status
        .last_after_tokens
        .map(i64::try_from)
        .transpose()
        .map_err(invalid)?;
    sqlx::query("UPDATE agena_prompt_windows SET policy_key=?,consecutive_compaction_failures=?,auto_compaction_disabled=?,native_compaction_unavailable=?,last_before_tokens=?,last_after_tokens=? WHERE session_id=?").bind(key).bind(i64::from(status.consecutive_compaction_failures)).bind(status.auto_compaction_disabled).bind(status.native_compaction_unavailable).bind(before).bind(after).bind(scope.session.get()).execute(connection).await.map_err(sql_error)?;
    Ok(Mutation::PromptWindowStatus(status))
}
pub(super) async fn prompt_window_status(
    backend: &Backend,
    session: SessionId,
) -> Result<ReadView<PromptWindowStatus>> {
    backend.cache.ensure_open()?;
    let _read = backend
        .control_reads
        .clone()
        .try_acquire_owned()
        .map_err(|_| KernelError::Busy)?;
    let mut tx = backend
        .reader
        .get_sqlite_connection_pool()
        .begin()
        .await
        .map_err(storage)?;
    reads::metadata(&mut tx, session).await?;
    let row = sqlx::query("SELECT * FROM agena_prompt_windows WHERE session_id=?")
        .bind(session.get())
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
    let value = prompt_status_row(&row)?;
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}

pub(super) async fn session_resume_facts(
    backend: &Backend,
    session: SessionId,
) -> Result<ReadView<Option<SessionResumeFacts>>> {
    backend.cache.ensure_open()?;
    let _read = backend.control_reads.clone().try_acquire_owned().map_err(|_| KernelError::Busy)?;
    let mut tx = backend.reader.get_sqlite_connection_pool().begin().await.map_err(storage)?;
    reads::metadata(&mut tx, session).await?;
    // Inspect visible response entries so a fork reads its frozen prefix,
    // including the branch's view of whether that round actually finished.
    let row = sqlx::query(
        "SELECT CASE WHEN r.session_id=s.session_id THEN r.finished_at_ms ELSE f.finished_at_ms END AS finished_at_ms,
                json_extract(r.provider_state_json,'$.model') AS model,
                json_extract(r.provider_state_json,'$.usage') AS usage,
                COALESCE(checkpoint.id>e.id,0) AS context_rewritten,
                CASE WHEN checkpoint.id>e.id AND json_extract(checkpoint.body_json,'$.kind')='compaction'
                     THEN w.last_after_tokens END AS compacted_context_tokens
           FROM agena_session_segments s
           JOIN agena_segment_entries m ON m.segment_id=s.segment_id AND m.ordinal>=s.first_ordinal AND m.ordinal<s.end_ordinal
           JOIN agena_entries e ON e.id=m.entry_id AND e.kind IN ('text','reasoning','tool')
           JOIN agena_rounds r ON r.id=e.round_id
           LEFT JOIN agena_branch_rounds f ON f.session_id=s.session_id AND f.round_id=r.id
           LEFT JOIN agena_compaction_rounds c ON c.round_id=r.id
           JOIN agena_prompt_windows w ON w.session_id=s.session_id
           LEFT JOIN agena_entries checkpoint ON checkpoint.id=w.checkpoint_entry_id
          WHERE s.session_id=? AND c.round_id IS NULL AND r.provider_state_json IS NOT NULL
            AND ((r.session_id=s.session_id AND r.phase='succeeded' AND r.finished_at_ms IS NOT NULL)
                 OR (r.session_id!=s.session_id AND f.phase='succeeded' AND f.has_provider_state=1 AND f.finished_at_ms IS NOT NULL))
          ORDER BY s.sequence DESC,m.ordinal DESC LIMIT 1",
    ).bind(session.get()).fetch_optional(&mut *tx).await.map_err(sql_error)?;
    let value = row.as_ref().map(|row| -> Result<_> {
        let model = row.try_get::<Option<&str>, _>("model").map_err(storage)?;
        let usage = row.try_get::<Option<&str>, _>("usage").map_err(storage)?;
        let compacted = row.try_get::<Option<i64>, _>("compacted_context_tokens").map_err(storage)?;
        Ok(SessionResumeFacts {
            finished_at_ms: row.try_get("finished_at_ms").map_err(storage)?,
            model: model.map(decode).transpose()?,
            usage: usage.map(decode).transpose()?,
            context_rewritten: row.try_get("context_rewritten").map_err(storage)?,
            compacted_context_tokens: compacted.map(u64::try_from).transpose().map_err(storage)?,
        })
    }).transpose()?;
    let bytes = modeled_read_bytes(&value)?;
    backend.wrap_read(session, value, bytes)
}
