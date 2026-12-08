//! Built-in durable Agent Teams runtime owned by `SessionManager`.
//!
//! Team metadata and the shared task board persist in `agena_server_state`
//! (`agent-team/{lead_session_id}`), serialized per lead session tree and
//! enriched with live child session states from the SQLite session kernel.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use agena_domain::AgentIsolation;
use agena_domain::agent_teams::{
    AgentTeamMemberSnapshot, AgentTeamShutdownHttpRequest, AgentTeamSnapshot, AgentTeamTask,
    AgentTeamTaskStatus, AgentTeamWorktreeDiff, AgentTeamWorktreeDiscardHttpRequest,
    AgentTeamWorktreeDiscardResult, AgentTeamWorktreeIntegrateHttpRequest,
    AgentTeamWorktreeIntegrateResult, MAX_TASK_DESCRIPTION_LEN, MAX_TASK_SUMMARY_LEN,
    MAX_TASK_TITLE_LEN, MAX_TEAM_STATE_BYTES, MAX_TEAM_TASKS, project_team_tasks,
    validate_task_dependencies, validate_team_name,
};
use agena_plugin_host::sdk::host_api::{
    AgentMessageRequest, AgentSpawnRequest, AgentTargetRequest, AgentTeamAssignRequest,
    AgentTeamBroadcastRequest, AgentTeamCreateRequest, AgentTeamMessageRequest, AgentTeamOperation,
    AgentTeamShutdownRequest, AgentTeamSpawnRequest, AgentTeamStatusRequest,
    AgentTeamTaskClaimRequest, AgentTeamTaskCreateRequest, AgentTeamTaskDraft,
    AgentTeamTaskUpdateRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::*;

const TEAM_STATE_KEY_PREFIX: &str = "agent-team/";
const MAX_TEAM_GOAL_LEN: usize = 4 * 1024;
const MAX_SPECIALTY_LEN: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredTeamMember {
    name: String,
    agent_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    specialty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_path: Option<String>,
    joined_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAgentTeam {
    version: u32,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    lead_session_id: i64,
    active: bool,
    revision: u64,
    created_at_ms: i64,
    updated_at_ms: i64,
    next_task_id: u64,
    #[serde(default)]
    members: BTreeMap<String, StoredTeamMember>,
    #[serde(default)]
    tasks: Vec<AgentTeamTask>,
}

impl SessionManager {
    fn team_state_key(lead: SessionId) -> String {
        format!("{TEAM_STATE_KEY_PREFIX}{}", lead.get())
    }

    pub(super) async fn lock_team(&self, lead: SessionId) -> OwnedMutexGuard<()> {
        let gate = {
            let mut locks = self
                .team_locks
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            locks.retain(|_, entry| entry.strong_count() > 0);
            if let Some(existing) = locks.get(&lead).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(AsyncMutex::new(()));
                locks.insert(lead, Arc::downgrade(&fresh));
                fresh
            }
        };
        gate.lock_owned().await
    }

    async fn load_team_state(&self, lead: SessionId) -> Result<Option<StoredAgentTeam>, AppError> {
        let key = Self::team_state_key(lead);
        let raw = self
            .kernel_runtime
            .instance_state
            .get_payload(&key)
            .await
            .map_err(|error| AppError::Internal(format!("could not read team state: {error}")))?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let state: StoredAgentTeam = serde_json::from_str(&raw)
            .map_err(|error| AppError::Internal(format!("corrupt team state: {error}")))?;
        Ok(Some(state))
    }

    async fn save_team_state(&self, team: &mut StoredAgentTeam) -> Result<(), AppError> {
        team.revision = team.revision.saturating_add(1);
        team.updated_at_ms = Utc::now().timestamp_millis();
        let payload = serde_json::to_string(team)
            .map_err(|error| AppError::Internal(format!("could not encode team state: {error}")))?;
        if payload.len() > MAX_TEAM_STATE_BYTES {
            return Err(AppError::Config(format!(
                "agent team state exceeds the {MAX_TEAM_STATE_BYTES}-byte limit; trim task descriptions or summaries"
            )));
        }
        let key = Self::team_state_key(session_id(team.lead_session_id)?);
        self.kernel_runtime
            .instance_state
            .set_payload(&key, payload)
            .await
            .map_err(|error| AppError::Internal(format!("could not persist team state: {error}")))
    }

    async fn caller_team_identity(
        &self,
        caller: SessionId,
    ) -> Result<(SessionId, String, bool), AppError> {
        let owner = self.agent_group(caller).await?;
        let is_lead = caller == owner;
        let name = if is_lead {
            "lead".to_owned()
        } else {
            let cfg = read_with_busy_retry(caller, "team_caller_configuration", || {
                self.kernel().reader.configuration(caller)
            })
            .await?;
            cfg.agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| format!("agent-{}", caller.get()))
        };
        Ok((owner, name, is_lead))
    }

    async fn live_team_children(
        &self,
        lead: SessionId,
    ) -> Result<Vec<SessionSummaryView>, AppError> {
        let page = read_with_busy_retry(lead, "team_children", || {
            self.kernel().reader.query_summaries(SummaryQuery {
                parent_id: Some(lead),
                agents_only: true,
                limit: 32,
                ..Default::default()
            })
        })
        .await?;
        Ok(page.sessions.clone())
    }

    async fn build_team_snapshot(
        &self,
        team: &StoredAgentTeam,
        include_tasks: bool,
    ) -> Result<AgentTeamSnapshot, AppError> {
        let lead = session_id(team.lead_session_id)?;
        let children = self.live_team_children(lead).await?;
        let (task_views, task_counts) = project_team_tasks(&team.tasks);

        let mut active_by_owner: BTreeMap<&str, usize> = BTreeMap::new();
        let mut completed_by_owner: BTreeMap<&str, usize> = BTreeMap::new();
        for task in &team.tasks {
            if let Some(owner) = task.owner.as_deref() {
                match task.status {
                    AgentTeamTaskStatus::InProgress => {
                        *active_by_owner.entry(owner).or_default() += 1;
                    }
                    AgentTeamTaskStatus::Completed => {
                        *completed_by_owner.entry(owner).or_default() += 1;
                    }
                    _ => {}
                }
            }
        }

        let lead_active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .values()
            .any(|run| run.session == lead);
        let lead_cfg = self.kernel().reader.configuration(lead).await.ok();
        let lead_profile = lead_cfg
            .as_ref()
            .and_then(|cfg| cfg.profile.clone())
            .or_else(|| Some("main".into()));
        let lead_worktree = match lead_cfg.as_ref() {
            Some(cfg) => super::agents::worktree::active_agent_worktree_path(cfg).await,
            None => None,
        };
        let mut members = vec![AgentTeamMemberSnapshot {
            name: "lead".into(),
            agent_id: lead.get(),
            is_lead: true,
            profile: lead_profile,
            specialty: Some("Team lead".into()),
            worktree_path: lead_worktree,
            status: if lead_active { "running" } else { "idle" }.into(),
            active_tasks: active_by_owner.get("lead").copied().unwrap_or(0),
            completed_tasks: completed_by_owner.get("lead").copied().unwrap_or(0),
            joined_at_ms: team.created_at_ms,
        }];

        let mut seen_names = BTreeSet::new();
        seen_names.insert("lead".to_owned());
        let mut active_subagents = 0usize;

        for child in &children {
            let name = child
                .agent_name
                .clone()
                .unwrap_or_else(|| format!("agent-{}", child.id.get()));
            let stored = team.members.get(&name);
            if matches!(
                child.agent_status,
                Some(agena_domain::AgentStatus::Running | agena_domain::AgentStatus::Created)
            ) {
                active_subagents += 1;
            }
            let status = child
                .agent_status
                .as_ref()
                .map(AsRef::as_ref)
                .unwrap_or("idle")
                .to_owned();
            let child_cfg = self.kernel().reader.configuration(child.id).await.ok();
            let profile = stored
                .and_then(|entry| entry.profile.clone())
                .or_else(|| child_cfg.as_ref().and_then(|cfg| cfg.profile.clone()));
            let worktree_path = match child_cfg.as_ref() {
                Some(cfg) => super::agents::worktree::active_agent_worktree_path(cfg).await,
                None => None,
            };
            members.push(AgentTeamMemberSnapshot {
                name: name.clone(),
                agent_id: child.id.get(),
                is_lead: false,
                profile,
                specialty: stored.and_then(|entry| entry.specialty.clone()),
                worktree_path,
                status,
                active_tasks: active_by_owner.get(name.as_str()).copied().unwrap_or(0),
                completed_tasks: completed_by_owner.get(name.as_str()).copied().unwrap_or(0),
                joined_at_ms: stored
                    .map(|entry| entry.joined_at_ms)
                    .unwrap_or(child.created_at_ms),
            });
            seen_names.insert(name);
        }

        for (name, stored) in &team.members {
            if seen_names.contains(name) {
                continue;
            }
            members.push(AgentTeamMemberSnapshot {
                name: name.clone(),
                agent_id: stored.agent_id,
                is_lead: false,
                profile: stored.profile.clone(),
                specialty: stored.specialty.clone(),
                worktree_path: stored.worktree_path.clone(),
                status: "offline".into(),
                active_tasks: active_by_owner.get(name.as_str()).copied().unwrap_or(0),
                completed_tasks: completed_by_owner.get(name.as_str()).copied().unwrap_or(0),
                joined_at_ms: stored.joined_at_ms,
            });
        }

        let budget = self
            .session_tree_budget_snapshot(lead, active_subagents)
            .await;

        Ok(AgentTeamSnapshot {
            name: team.name.clone(),
            goal: team.goal.clone(),
            lead_session_id: team.lead_session_id,
            active: team.active,
            revision: team.revision,
            created_at_ms: team.created_at_ms,
            updated_at_ms: team.updated_at_ms,
            members,
            task_counts,
            tasks: if include_tasks {
                task_views
            } else {
                Vec::new()
            },
            budget,
        })
    }

    /// Stable, cache-friendly team header appended to `agent_roster`.
    /// Deliberately excludes mutable task counts and live statuses so prompt
    /// prefix caching stays intact across turns.
    pub(in crate::session::manager) async fn team_roster_header(
        &self,
        caller: SessionId,
    ) -> Result<Option<String>, AppError> {
        let owner = self.agent_group(caller).await?;
        let Some(team) = self.load_team_state(owner).await? else {
            return Ok(None);
        };
        if !team.active {
            return Ok(None);
        }
        let mut header = format!("Team: {}", team.name);
        if let Some(goal) = &team.goal {
            header.push_str(&format!("\nTeam goal: {goal}"));
        }
        if caller == owner {
            header.push_str(
                "\nTeam role: lead. Coordinate teammates with `agena.team.*` (shared task board, messaging, broadcast, shutdown).",
            );
        } else {
            header.push_str(
                "\nTeam role: teammate. Use `agena.team.status`, `agena.team.task_claim`, `agena.team.task_update`, `agena.team.message`, `agena.team.broadcast`, and `agena.team.wait` to collaborate with the lead and peers.",
            );
        }
        Ok(Some(header))
    }

    /// Read-only team snapshot for REST API, CLI, and Web UI inspection.
    pub fn session_team_snapshot(
        &self,
        session: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<AgentTeamSnapshot>, AppError>> {
        Box::pin(self.session_team_snapshot_boxed(session))
    }

    async fn session_team_snapshot_boxed(
        &self,
        session: i64,
    ) -> Result<Option<AgentTeamSnapshot>, AppError> {
        let sid = session_id(session)?;
        let owner = self.agent_group(sid).await?;
        let Some(team) = self.load_team_state(owner).await? else {
            return Ok(None);
        };
        Ok(Some(self.build_team_snapshot(&team, true).await?))
    }

    /// Operator/REST endpoint to stop teammates and optionally disband a session's team.
    pub fn shutdown_session_team(
        &self,
        session: i64,
        request: AgentTeamShutdownHttpRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<AgentTeamSnapshot>, AppError>> {
        Box::pin(self.shutdown_session_team_boxed(session, request))
    }

    async fn shutdown_session_team_boxed(
        &self,
        session: i64,
        request: AgentTeamShutdownHttpRequest,
    ) -> Result<Option<AgentTeamSnapshot>, AppError> {
        let sid = session_id(session)?;
        let owner = self.agent_group(sid).await?;
        if sid != owner {
            return Err(AppError::Config(
                "team shutdown must target the team lead session".into(),
            ));
        }
        let Some(_) = self.load_team_state(owner).await? else {
            return Ok(None);
        };
        self.execute_team_shutdown(
            owner,
            None,
            AgentTeamShutdownRequest {
                target: request.target,
                disband: request.disband,
                summary: request.summary,
            },
        )
        .await?;
        self.session_team_snapshot(owner.get()).await
    }

    async fn resolve_team_member_child(
        &self,
        lead: SessionId,
        target: &str,
    ) -> Result<(SessionId, String), AppError> {
        let needle = target.trim();
        if needle.is_empty() {
            return Err(AppError::Config("teammate target must not be empty".into()));
        }
        let children = self.live_team_children(lead).await?;
        let found = children
            .into_iter()
            .find(|child| {
                child.agent_name.as_deref() == Some(needle) || child.id.get().to_string() == needle
            })
            .ok_or_else(|| AppError::Config(format!("teammate `{needle}` not found in team")))?;
        let name = found
            .agent_name
            .unwrap_or_else(|| format!("agent-{}", found.id.get()));
        Ok((found.id, name))
    }

    async fn clear_stored_member_worktree(&self, lead: SessionId, member_name: &str) {
        let _guard = self.lock_team(lead).await;
        if let Ok(Some(mut team)) = self.load_team_state(lead).await
            && let Some(entry) = team.members.get_mut(member_name)
        {
            entry.worktree_path = None;
            let _ = self.save_team_state(&mut team).await;
        }
    }

    /// Computes the Git worktree diff produced by a teammate session in an agent team.
    pub fn session_team_worktree_diff<'a>(
        &'a self,
        session: i64,
        target: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<AgentTeamWorktreeDiff, AppError>> {
        Box::pin(self.session_team_worktree_diff_boxed(session, target))
    }

    async fn session_team_worktree_diff_boxed(
        &self,
        session: i64,
        target: &str,
    ) -> Result<AgentTeamWorktreeDiff, AppError> {
        let sid = session_id(session)?;
        let owner = self.agent_group(sid).await?;
        let (child, member_name) = self.resolve_team_member_child(owner, target).await?;
        self.inspect_child_worktree_diff(child, member_name).await
    }

    /// Integrates (merges/applies) a teammate's isolated worktree changes into the main workspace.
    pub fn session_team_worktree_integrate<'a>(
        &'a self,
        session: i64,
        target: &'a str,
        request: AgentTeamWorktreeIntegrateHttpRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<AgentTeamWorktreeIntegrateResult, AppError>>
    {
        Box::pin(self.session_team_worktree_integrate_boxed(session, target, request))
    }

    async fn session_team_worktree_integrate_boxed(
        &self,
        session: i64,
        target: &str,
        request: AgentTeamWorktreeIntegrateHttpRequest,
    ) -> Result<AgentTeamWorktreeIntegrateResult, AppError> {
        let sid = session_id(session)?;
        let owner = self.agent_group(sid).await?;
        if sid != owner {
            return Err(AppError::Config(
                "worktree integration must target the team lead session".into(),
            ));
        }
        let (child, member_name) = self.resolve_team_member_child(owner, target).await?;
        let result = self
            .integrate_child_worktree(
                owner,
                child,
                member_name.clone(),
                request.check_only,
                request.cleanup_after,
            )
            .await?;
        if result.cleaned_up {
            self.clear_stored_member_worktree(owner, &member_name).await;
        }
        Ok(result)
    }

    /// Discards a teammate's isolated Git worktree without integrating its changes.
    pub fn session_team_worktree_discard<'a>(
        &'a self,
        session: i64,
        target: &'a str,
        request: AgentTeamWorktreeDiscardHttpRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<AgentTeamWorktreeDiscardResult, AppError>> {
        Box::pin(self.session_team_worktree_discard_boxed(session, target, request))
    }

    async fn session_team_worktree_discard_boxed(
        &self,
        session: i64,
        target: &str,
        request: AgentTeamWorktreeDiscardHttpRequest,
    ) -> Result<AgentTeamWorktreeDiscardResult, AppError> {
        let sid = session_id(session)?;
        let owner = self.agent_group(sid).await?;
        if sid != owner {
            return Err(AppError::Config(
                "worktree discard must target the team lead session".into(),
            ));
        }
        let (child, member_name) = self.resolve_team_member_child(owner, target).await?;
        let cfg = self
            .kernel()
            .reader
            .configuration(child)
            .await
            .map_err(kernel_error)?;
        let previous_path = super::agents::worktree::active_agent_worktree_path(&cfg).await;
        if previous_path.is_none() {
            return Ok(AgentTeamWorktreeDiscardResult {
                member_name,
                agent_id: child.get(),
                removed: false,
                worktree_path: None,
            });
        }
        self.discard_child_worktree(child, request.force).await?;
        self.clear_stored_member_worktree(owner, &member_name).await;
        Ok(AgentTeamWorktreeDiscardResult {
            member_name,
            agent_id: child.get(),
            removed: true,
            worktree_path: previous_path,
        })
    }

    /// Entry point invoked by the built-in `agena.team` plugin via `HostClient::team_operation`.
    pub fn team_operation(
        &self,
        caller: i64,
        call: Option<i64>,
        operation: AgentTeamOperation,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, AppError>> {
        Box::pin(self.team_operation_boxed(caller, call, operation))
    }

    async fn team_operation_boxed(
        &self,
        caller: i64,
        call: Option<i64>,
        operation: AgentTeamOperation,
    ) -> Result<Value, AppError> {
        if let AgentTeamOperation::Wait(wait_req) = operation {
            let response = self.wait_agent(caller, call, wait_req).await?;
            return serde_json::to_value(response)
                .map_err(|error| AppError::Internal(error.to_string()));
        }
        self.agent_callback(caller, call)?;
        let caller_id = session_id(caller)?;
        let (lead, caller_name, is_lead) = self.caller_team_identity(caller_id).await?;
        match operation {
            AgentTeamOperation::Create(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may create or reconfigure a team".into(),
                    ));
                }
                self.execute_team_create(lead, req).await
            }
            AgentTeamOperation::Status(req) => self.execute_team_status(lead, req).await,
            AgentTeamOperation::Spawn(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may spawn teammates".into(),
                    ));
                }
                self.execute_team_spawn(lead, call, req).await
            }
            AgentTeamOperation::Assign(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may assign tasks to teammates".into(),
                    ));
                }
                self.execute_team_assign(lead, call, req).await
            }
            AgentTeamOperation::TaskCreate(req) => {
                self.execute_team_task_create(lead, &caller_name, req).await
            }
            AgentTeamOperation::TaskClaim(req) => {
                self.execute_team_task_claim(lead, &caller_name, req).await
            }
            AgentTeamOperation::TaskUpdate(req) => {
                self.execute_team_task_update(lead, caller_id, call, &caller_name, is_lead, req)
                    .await
            }
            AgentTeamOperation::Message(req) => {
                self.execute_team_message(lead, caller_id, call, is_lead, req)
                    .await
            }
            AgentTeamOperation::Broadcast(req) => {
                self.execute_team_broadcast(lead, caller_id, call, is_lead, req)
                    .await
            }
            AgentTeamOperation::Shutdown(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may shut down or disband a team".into(),
                    ));
                }
                self.execute_team_shutdown(lead, call, req).await
            }
            AgentTeamOperation::WorktreeDiff(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may inspect teammate worktree diffs".into(),
                    ));
                }
                let diff = self
                    .session_team_worktree_diff(lead.get(), &req.target)
                    .await?;
                serde_json::to_value(diff).map_err(|error| AppError::Internal(error.to_string()))
            }
            AgentTeamOperation::WorktreeIntegrate(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may integrate teammate worktrees".into(),
                    ));
                }
                let result = self
                    .session_team_worktree_integrate(
                        lead.get(),
                        &req.target,
                        AgentTeamWorktreeIntegrateHttpRequest {
                            check_only: req.check_only,
                            cleanup_after: req.cleanup_after,
                        },
                    )
                    .await?;
                serde_json::to_value(result).map_err(|error| AppError::Internal(error.to_string()))
            }
            AgentTeamOperation::WorktreeDiscard(req) => {
                if !is_lead {
                    return Err(AppError::Config(
                        "only the team lead session may discard teammate worktrees".into(),
                    ));
                }
                let result = self
                    .session_team_worktree_discard(
                        lead.get(),
                        &req.target,
                        AgentTeamWorktreeDiscardHttpRequest { force: req.force },
                    )
                    .await?;
                serde_json::to_value(result).map_err(|error| AppError::Internal(error.to_string()))
            }
            AgentTeamOperation::Wait(_) => unreachable!("handled above"),
        }
    }

    async fn execute_team_create(
        &self,
        lead: SessionId,
        req: AgentTeamCreateRequest,
    ) -> Result<Value, AppError> {
        let name = validate_team_name(&req.name).map_err(AppError::Config)?;
        let goal = sanitize_optional_text(req.goal, MAX_TEAM_GOAL_LEN, "goal")?;
        let _guard = self.lock_team(lead).await;
        let now = Utc::now().timestamp_millis();
        let mut team = match self.load_team_state(lead).await? {
            Some(mut existing) if existing.active => {
                existing.name = name.clone();
                if goal.is_some() {
                    existing.goal = goal;
                }
                existing
            }
            Some(mut disbanded) => {
                disbanded.name = name.clone();
                disbanded.goal = goal;
                disbanded.active = true;
                disbanded
            }
            None => StoredAgentTeam {
                version: 1,
                name: name.clone(),
                goal,
                lead_session_id: lead.get(),
                active: true,
                revision: 0,
                created_at_ms: now,
                updated_at_ms: now,
                next_task_id: 1,
                members: BTreeMap::new(),
                tasks: Vec::new(),
            },
        };
        let created_tasks = append_task_drafts(&mut team, "lead", req.tasks, now)?;
        self.save_team_state(&mut team).await?;
        let snapshot = self.build_team_snapshot(&team, true).await?;
        Ok(json!({
            "team": snapshot,
            "created_tasks": created_tasks,
        }))
    }

    async fn execute_team_status(
        &self,
        lead: SessionId,
        req: AgentTeamStatusRequest,
    ) -> Result<Value, AppError> {
        let Some(team) = self.load_team_state(lead).await? else {
            return Ok(json!({
                "active": false,
                "team": Value::Null,
            }));
        };
        let snapshot = self.build_team_snapshot(&team, req.include_tasks).await?;
        Ok(json!({
            "active": snapshot.active,
            "team": snapshot,
        }))
    }

    async fn ensure_active_team_locked(
        &self,
        lead: SessionId,
    ) -> Result<StoredAgentTeam, AppError> {
        if let Some(team) = self.load_team_state(lead).await?
            && team.active
        {
            return Ok(team);
        }
        let now = Utc::now().timestamp_millis();
        let mut team = StoredAgentTeam {
            version: 1,
            name: "default".into(),
            goal: None,
            lead_session_id: lead.get(),
            active: true,
            revision: 0,
            created_at_ms: now,
            updated_at_ms: now,
            next_task_id: 1,
            members: BTreeMap::new(),
            tasks: Vec::new(),
        };
        self.save_team_state(&mut team).await?;
        Ok(team)
    }

    async fn execute_team_spawn(
        &self,
        lead: SessionId,
        call: Option<i64>,
        req: AgentTeamSpawnRequest,
    ) -> Result<Value, AppError> {
        let member_name = req.name.trim().to_owned();
        if matches!(member_name.as_str(), "lead" | "parent" | "self") {
            return Err(AppError::Config(format!(
                "teammate name `{member_name}` is reserved"
            )));
        }
        let specialty = sanitize_optional_text(req.specialty, MAX_SPECIALTY_LEN, "specialty")?;
        let (team_name, team_goal, assigned_task) = {
            let _guard = self.lock_team(lead).await;
            let team = self.ensure_active_team_locked(lead).await?;
            let assigned = if let Some(task_id) = req.task_id.as_deref() {
                let (views, _) = project_team_tasks(&team.tasks);
                let view = views
                    .into_iter()
                    .find(|v| v.task.id == task_id)
                    .ok_or_else(|| AppError::Config(format!("unknown team task `{task_id}`")))?;
                if view.task.status != AgentTeamTaskStatus::Pending {
                    return Err(AppError::Config(format!(
                        "task `{task_id}` cannot be auto-claimed because its status is `{}`",
                        view.task.status.as_str()
                    )));
                }
                if !view.open_blockers.is_empty() {
                    return Err(AppError::Config(format!(
                        "task `{task_id}` is blocked by incomplete dependencies: {}",
                        view.open_blockers.join(", ")
                    )));
                }
                if view
                    .task
                    .owner
                    .as_deref()
                    .is_some_and(|owner| owner != member_name)
                {
                    return Err(AppError::Config(format!(
                        "task `{task_id}` is already owned by `{}`",
                        view.task.owner.as_deref().unwrap_or_default()
                    )));
                }
                Some(view.task)
            } else {
                None
            };
            (team.name, team.goal, assigned)
        };

        let mut prompt = format!("[Agent Team `{team_name}` — Teammate `{member_name}`]\n");
        if let Some(goal) = &team_goal {
            prompt.push_str(&format!("Team goal: {goal}\n"));
        }
        if let Some(spec) = &specialty {
            prompt.push_str(&format!("Specialty: {spec}\n"));
        }
        if let Some(task) = &assigned_task {
            prompt.push_str(&format!("Assigned task: [{}] {}", task.id, task.title));
            if !task.description.is_empty() {
                prompt.push_str(&format!("\nTask details: {}", task.description));
            }
            prompt.push('\n');
        }
        if req.isolation == Some(AgentIsolation::Worktree) {
            prompt.push_str(
                "Workspace isolation: you are running in an isolated Git worktree; commit or summarize your changes clearly so the lead can review and integrate them.\n",
            );
        }
        prompt.push_str(
            "Collaboration tools: use `agena.team.status` to view teammates and tasks, `agena.team.task_claim` to pick ready tasks, `agena.team.task_update` to mark progress/completion with a concise `result_summary`, and `agena.team.message` (to `lead` or a peer name) to coordinate.\n\n",
        );
        prompt.push_str(req.prompt.trim());

        let handle = self
            .spawn_agent(
                lead.get(),
                call,
                AgentSpawnRequest {
                    name: member_name.clone(),
                    prompt,
                    profile: req.profile,
                    isolation: req.isolation,
                    worktree_base: req.worktree_base,
                    verification_commands: Vec::new(),
                    selection: req.selection,
                    timeout_ms: req.timeout_ms,
                    max_tokens: req.max_tokens,
                    max_cost_microusd: req.max_cost_microusd,
                },
            )
            .await?;

        let now = Utc::now().timestamp_millis();
        let claimed_task = {
            let _guard = self.lock_team(lead).await;
            let mut team = self.ensure_active_team_locked(lead).await?;
            team.members.insert(
                member_name.clone(),
                StoredTeamMember {
                    name: member_name.clone(),
                    agent_id: handle.agent_id,
                    profile: handle.profile.clone(),
                    specialty,
                    worktree_path: handle
                        .worktree
                        .as_ref()
                        .map(|wt| wt.path.to_string_lossy().into_owned()),
                    joined_at_ms: now,
                },
            );
            let mut claimed = None;
            if let Some(task_id) = req.task_id.as_deref()
                && let Some(task) = team.tasks.iter_mut().find(|task| task.id == task_id)
                && task.status == AgentTeamTaskStatus::Pending
            {
                task.status = AgentTeamTaskStatus::InProgress;
                task.owner = Some(member_name.clone());
                task.updated_at_ms = now;
                claimed = Some(task.clone());
            }
            self.save_team_state(&mut team).await?;
            claimed
        };

        Ok(json!({
            "team": team_name,
            "member": handle,
            "claimed_task": claimed_task,
        }))
    }

    async fn execute_team_assign(
        &self,
        lead: SessionId,
        call: Option<i64>,
        req: AgentTeamAssignRequest,
    ) -> Result<Value, AppError> {
        let assignee = req.assignee.trim().to_owned();
        let task_snapshot = {
            let _guard = self.lock_team(lead).await;
            let mut team = self
                .load_team_state(lead)
                .await?
                .filter(|team| team.active)
                .ok_or_else(|| {
                    AppError::Config(
                        "no active team in this session; call team.create first".into(),
                    )
                })?;
            let task = team
                .tasks
                .iter_mut()
                .find(|task| task.id == req.task_id)
                .ok_or_else(|| AppError::Config(format!("unknown team task `{}`", req.task_id)))?;
            if task.status.is_terminal() {
                return Err(AppError::Config(format!(
                    "task `{}` is already `{}` and cannot be reassigned",
                    task.id,
                    task.status.as_str()
                )));
            }
            task.owner = Some(assignee.clone());
            task.updated_at_ms = Utc::now().timestamp_millis();
            let copy = task.clone();
            self.save_team_state(&mut team).await?;
            copy
        };

        let mut delivery = None;
        if req.wake && !matches!(assignee.as_str(), "lead" | "parent") {
            let mut text = format!(
                "You have been assigned team task [{}]: {}",
                task_snapshot.id, task_snapshot.title
            );
            if !task_snapshot.description.is_empty() {
                text.push_str(&format!("\nDetails: {}", task_snapshot.description));
            }
            if let Some(note) = req
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                text.push_str(&format!("\nLead note: {note}"));
            }
            text.push_str(
                "\nUpdate progress with `agena.team.task_claim` / `agena.team.task_update`.",
            );
            if let Ok(handle) = self
                .followup_agent(
                    lead.get(),
                    call,
                    AgentMessageRequest {
                        target: assignee.clone(),
                        message: text,
                    },
                )
                .await
            {
                delivery = Some(json!({
                    "woke": true,
                    "agent_id": handle.agent_id,
                    "status": handle.status,
                }));
            }
        }

        Ok(json!({
            "task": task_snapshot,
            "delivery": delivery,
        }))
    }

    async fn execute_team_task_create(
        &self,
        lead: SessionId,
        caller_name: &str,
        req: AgentTeamTaskCreateRequest,
    ) -> Result<Value, AppError> {
        let mut drafts = req.tasks;
        if let Some(title) = req.title.filter(|t| !t.trim().is_empty()) {
            drafts.insert(
                0,
                AgentTeamTaskDraft {
                    title,
                    description: req.description,
                    owner: req.owner,
                    blocked_by: req.blocked_by,
                },
            );
        }
        if drafts.is_empty() {
            return Err(AppError::Config(
                "provide `title` or a non-empty `tasks` array".into(),
            ));
        }
        let _guard = self.lock_team(lead).await;
        let mut team = self
            .load_team_state(lead)
            .await?
            .filter(|team| team.active)
            .ok_or_else(|| {
                AppError::Config("no active team in this session; call team.create first".into())
            })?;
        let now = Utc::now().timestamp_millis();
        let created = append_task_drafts(&mut team, caller_name, drafts, now)?;
        self.save_team_state(&mut team).await?;
        let (_, counts) = project_team_tasks(&team.tasks);
        Ok(json!({
            "created": created,
            "task_counts": counts,
        }))
    }

    async fn execute_team_task_claim(
        &self,
        lead: SessionId,
        caller_name: &str,
        req: AgentTeamTaskClaimRequest,
    ) -> Result<Value, AppError> {
        let _guard = self.lock_team(lead).await;
        let mut team = self
            .load_team_state(lead)
            .await?
            .filter(|team| team.active)
            .ok_or_else(|| {
                AppError::Config("no active team in this session; call team.create first".into())
            })?;
        let (views, counts) = project_team_tasks(&team.tasks);
        let chosen_id = if let Some(requested) = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let view = views
                .iter()
                .find(|v| v.task.id == requested)
                .ok_or_else(|| AppError::Config(format!("unknown team task `{requested}`")))?;
            if view.task.status == AgentTeamTaskStatus::InProgress
                && view.task.owner.as_deref() == Some(caller_name)
            {
                return Ok(json!({
                    "claimed": true,
                    "already_owned": true,
                    "task": view.task,
                    "task_counts": counts,
                }));
            }
            if view.task.status != AgentTeamTaskStatus::Pending {
                return Err(AppError::Config(format!(
                    "task `{requested}` is `{}` (owner: {}) and cannot be claimed",
                    view.task.status.as_str(),
                    view.task.owner.as_deref().unwrap_or("unassigned")
                )));
            }
            if !view.open_blockers.is_empty() {
                return Err(AppError::Config(format!(
                    "task `{requested}` is blocked by incomplete dependencies: {}",
                    view.open_blockers.join(", ")
                )));
            }
            if let Some(existing_owner) = view.task.owner.as_deref()
                && existing_owner != caller_name
                && caller_name != "lead"
            {
                return Err(AppError::Config(format!(
                    "task `{requested}` is assigned to `{existing_owner}`"
                )));
            }
            Some(requested.to_owned())
        } else {
            // Prefer tasks already assigned to this caller, then unassigned ready tasks.
            views
                .iter()
                .find(|v| v.is_ready && v.task.owner.as_deref() == Some(caller_name))
                .or_else(|| views.iter().find(|v| v.is_ready && v.task.owner.is_none()))
                .map(|v| v.task.id.clone())
        };

        let Some(chosen_id) = chosen_id else {
            return Ok(json!({
                "claimed": false,
                "task": Value::Null,
                "task_counts": counts,
            }));
        };
        let now = Utc::now().timestamp_millis();
        let claimed_task = {
            let task = team
                .tasks
                .iter_mut()
                .find(|task| task.id == chosen_id)
                .expect("validated task id");
            task.status = AgentTeamTaskStatus::InProgress;
            task.owner = Some(caller_name.to_owned());
            task.updated_at_ms = now;
            task.clone()
        };
        self.save_team_state(&mut team).await?;
        let (_, updated_counts) = project_team_tasks(&team.tasks);
        Ok(json!({
            "claimed": true,
            "task": claimed_task,
            "task_counts": updated_counts,
        }))
    }

    async fn execute_team_task_update(
        &self,
        lead: SessionId,
        caller: SessionId,
        call: Option<i64>,
        caller_name: &str,
        is_lead: bool,
        req: AgentTeamTaskUpdateRequest,
    ) -> Result<Value, AppError> {
        let (updated_task, unblocked_ids, counts, became_notifiable) = {
            let _guard = self.lock_team(lead).await;
            let mut team = self
                .load_team_state(lead)
                .await?
                .filter(|team| team.active)
                .ok_or_else(|| {
                    AppError::Config(
                        "no active team in this session; call team.create first".into(),
                    )
                })?;
            let (before_views, _) = project_team_tasks(&team.tasks);
            let before_ready: BTreeSet<String> = before_views
                .iter()
                .filter(|v| v.is_ready)
                .map(|v| v.task.id.clone())
                .collect();

            let index = team
                .tasks
                .iter()
                .position(|task| task.id == req.task_id)
                .ok_or_else(|| AppError::Config(format!("unknown team task `{}`", req.task_id)))?;

            let previous_status = team.tasks[index].status;
            if !is_lead
                && team.tasks[index].status == AgentTeamTaskStatus::InProgress
                && let Some(owner) = team.tasks[index].owner.as_deref()
                && owner != caller_name
            {
                return Err(AppError::Config(format!(
                    "task `{}` is currently in progress by `{owner}`; only that teammate or the lead may update it",
                    req.task_id
                )));
            }

            let mut candidate = team.tasks.clone();
            {
                let task = &mut candidate[index];
                if let Some(title) = req.title {
                    let trimmed = title.trim();
                    if trimmed.is_empty() || trimmed.len() > MAX_TASK_TITLE_LEN {
                        return Err(AppError::Config(format!(
                            "task title must be 1..={MAX_TASK_TITLE_LEN} characters"
                        )));
                    }
                    task.title = trimmed.to_owned();
                }
                if let Some(description) = req.description {
                    if description.len() > MAX_TASK_DESCRIPTION_LEN {
                        return Err(AppError::Config(format!(
                            "task description exceeds {MAX_TASK_DESCRIPTION_LEN} bytes"
                        )));
                    }
                    task.description = description;
                }
                if req.clear_owner {
                    task.owner = None;
                } else if let Some(owner) = req.owner {
                    let trimmed = owner.trim();
                    if trimmed.is_empty() {
                        task.owner = None;
                    } else {
                        task.owner = Some(trimmed.to_owned());
                    }
                }
                for dep in req.add_blocked_by {
                    let dep = dep.trim();
                    if !dep.is_empty() && !task.blocked_by.iter().any(|existing| existing == dep) {
                        task.blocked_by.push(dep.to_owned());
                    }
                }
                if !req.remove_blocked_by.is_empty() {
                    let remove: BTreeSet<&str> =
                        req.remove_blocked_by.iter().map(|s| s.trim()).collect();
                    task.blocked_by.retain(|dep| !remove.contains(dep.as_str()));
                }
                if let Some(summary) = req.result_summary {
                    let trimmed = summary.trim();
                    if trimmed.len() > MAX_TASK_SUMMARY_LEN {
                        return Err(AppError::Config(format!(
                            "result_summary exceeds {MAX_TASK_SUMMARY_LEN} bytes"
                        )));
                    }
                    task.result_summary = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
                if let Some(next_status) = req.status {
                    task.status = next_status;
                    if next_status == AgentTeamTaskStatus::InProgress && task.owner.is_none() {
                        task.owner = Some(caller_name.to_owned());
                    }
                }
                task.updated_at_ms = Utc::now().timestamp_millis();
            }

            validate_task_dependencies(&candidate).map_err(AppError::Config)?;
            let (after_views, after_counts) = project_team_tasks(&candidate);
            if candidate[index].status == AgentTeamTaskStatus::InProgress
                && !after_views[index].open_blockers.is_empty()
            {
                return Err(AppError::Config(format!(
                    "cannot start task `{}` while blockers are incomplete: {}",
                    req.task_id,
                    after_views[index].open_blockers.join(", ")
                )));
            }

            let unblocked_ids: Vec<String> = after_views
                .iter()
                .filter(|v| {
                    v.is_ready
                        && !before_ready.contains(&v.task.id)
                        && v.task.blocked_by.iter().any(|dep| dep == &req.task_id)
                })
                .map(|v| v.task.id.clone())
                .collect();

            let updated = candidate[index].clone();
            team.tasks = candidate;
            self.save_team_state(&mut team).await?;

            let became_notifiable = req.notify_lead
                && !is_lead
                && updated.status != previous_status
                && matches!(
                    updated.status,
                    AgentTeamTaskStatus::Completed | AgentTeamTaskStatus::Blocked
                );

            (updated, unblocked_ids, after_counts, became_notifiable)
        };

        if became_notifiable {
            let mut note = format!(
                "Team task [{}] ({}) marked `{}` by `{caller_name}`.",
                updated_task.id,
                updated_task.title,
                updated_task.status.as_str()
            );
            if let Some(summary) = &updated_task.result_summary {
                note.push_str(&format!("\nSummary: {summary}"));
            }
            if !unblocked_ids.is_empty() {
                note.push_str(&format!(
                    "\nNewly unblocked tasks: {}",
                    unblocked_ids.join(", ")
                ));
            }
            let _ = self
                .message_agent(
                    caller.get(),
                    call,
                    AgentMessageRequest {
                        target: "parent".into(),
                        message: note,
                    },
                )
                .await;
        }

        Ok(json!({
            "task": updated_task,
            "unblocked_task_ids": unblocked_ids,
            "task_counts": counts,
        }))
    }

    async fn execute_team_message(
        &self,
        lead: SessionId,
        caller: SessionId,
        call: Option<i64>,
        is_lead: bool,
        req: AgentTeamMessageRequest,
    ) -> Result<Value, AppError> {
        let mut target = req.to.trim().to_owned();
        if target.eq_ignore_ascii_case("lead") {
            if is_lead {
                return Err(AppError::Config(
                    "team lead cannot send a message to itself".into(),
                ));
            }
            target = "parent".into();
        }
        if req.wake && is_lead {
            let handle = self
                .followup_agent(
                    lead.get(),
                    call,
                    AgentMessageRequest {
                        target,
                        message: req.message,
                    },
                )
                .await?;
            return Ok(json!({
                "delivered": true,
                "woke": true,
                "agent_id": handle.agent_id,
                "name": handle.name,
                "status": handle.status,
            }));
        }
        let receipt = self
            .message_agent(
                caller.get(),
                call,
                AgentMessageRequest {
                    target,
                    message: req.message,
                },
            )
            .await?;
        Ok(json!({
            "delivered": receipt.accepted,
            "woke": false,
            "agent_id": receipt.agent_id,
            "state": receipt.state,
        }))
    }

    async fn execute_team_broadcast(
        &self,
        lead: SessionId,
        caller: SessionId,
        call: Option<i64>,
        is_lead: bool,
        req: AgentTeamBroadcastRequest,
    ) -> Result<Value, AppError> {
        let children = self.live_team_children(lead).await?;
        let mut targets: Vec<(String, String)> = Vec::new();
        for child in children {
            if child.id == caller {
                continue;
            }
            let label = child
                .agent_name
                .clone()
                .unwrap_or_else(|| child.id.get().to_string());
            targets.push((label, child.id.get().to_string()));
        }
        if !is_lead && req.include_lead {
            targets.push(("lead".into(), "parent".into()));
        }
        let mut delivered = Vec::new();
        let mut failed = Vec::new();
        for (label, target) in targets {
            let outcome = if req.wake && is_lead {
                self.followup_agent(
                    lead.get(),
                    call,
                    AgentMessageRequest {
                        target: target.clone(),
                        message: req.message.clone(),
                    },
                )
                .await
                .map(|handle| {
                    json!({
                        "to": label,
                        "agent_id": handle.agent_id,
                        "woke": true,
                        "state": handle.status,
                    })
                })
            } else {
                self.message_agent(
                    caller.get(),
                    call,
                    AgentMessageRequest {
                        target: target.clone(),
                        message: req.message.clone(),
                    },
                )
                .await
                .map(|receipt| {
                    json!({
                        "to": label,
                        "agent_id": receipt.agent_id,
                        "woke": false,
                        "state": receipt.state,
                    })
                })
            };
            match outcome {
                Ok(entry) => delivered.push(entry),
                Err(error) => failed.push(json!({
                    "to": label,
                    "error": error.public_message(),
                })),
            }
        }
        Ok(json!({
            "delivered_count": delivered.len(),
            "delivered": delivered,
            "failed": failed,
        }))
    }

    async fn execute_team_shutdown(
        &self,
        lead: SessionId,
        call: Option<i64>,
        req: AgentTeamShutdownRequest,
    ) -> Result<Value, AppError> {
        let children = self.live_team_children(lead).await?;
        let targets: Vec<SessionSummaryView> = if let Some(target) = req
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let found = children
                .into_iter()
                .find(|child| {
                    child.agent_name.as_deref() == Some(target)
                        || child.id.get().to_string() == target
                })
                .ok_or_else(|| AppError::Config(format!("teammate `{target}` not found")))?;
            vec![found]
        } else {
            children
        };

        let mut stopped = Vec::new();
        for child in &targets {
            let name = child
                .agent_name
                .clone()
                .unwrap_or_else(|| child.id.get().to_string());
            let cancel_res = if call.is_some() {
                self.cancel_agent(
                    lead.get(),
                    call,
                    AgentTargetRequest {
                        target: child.id.get().to_string(),
                    },
                )
                .await
                .map(|_| ())
            } else {
                self.cancel_active_execution_with_outcome(child.id.get())
                    .await
                    .map(|_| ())
            };
            stopped.push(json!({
                "name": name,
                "agent_id": child.id.get(),
                "cancelled": cancel_res.is_ok(),
            }));
        }

        let disbanded = if req.disband {
            let _guard = self.lock_team(lead).await;
            if let Some(mut team) = self.load_team_state(lead).await? {
                team.active = false;
                if let Some(summary) =
                    sanitize_optional_text(req.summary, MAX_TASK_SUMMARY_LEN, "summary")?
                {
                    team.goal = Some(match team.goal {
                        Some(existing) => format!("{existing}\n\nFinal summary: {summary}"),
                        None => summary,
                    });
                }
                self.save_team_state(&mut team).await?;
            }
            true
        } else {
            false
        };

        Ok(json!({
            "stopped": stopped,
            "disbanded": disbanded,
        }))
    }
}

fn append_task_drafts(
    team: &mut StoredAgentTeam,
    creator: &str,
    drafts: Vec<AgentTeamTaskDraft>,
    now: i64,
) -> Result<Vec<AgentTeamTask>, AppError> {
    if team.tasks.len().saturating_add(drafts.len()) > MAX_TEAM_TASKS {
        return Err(AppError::Config(format!(
            "a team may track at most {MAX_TEAM_TASKS} tasks"
        )));
    }
    let mut candidate = team.tasks.clone();
    let mut next_id = team.next_task_id.max(1);
    let mut created = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let title = draft.title.trim();
        if title.is_empty() || title.len() > MAX_TASK_TITLE_LEN {
            return Err(AppError::Config(format!(
                "task title must be 1..={MAX_TASK_TITLE_LEN} characters"
            )));
        }
        if draft.description.len() > MAX_TASK_DESCRIPTION_LEN {
            return Err(AppError::Config(format!(
                "task description exceeds {MAX_TASK_DESCRIPTION_LEN} bytes"
            )));
        }
        let id = format!("t{next_id}");
        next_id += 1;
        let owner = draft
            .owner
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut blocked_by = Vec::new();
        for dep in draft.blocked_by {
            let dep = dep.trim();
            if !dep.is_empty() && !blocked_by.iter().any(|existing| existing == dep) {
                blocked_by.push(dep.to_owned());
            }
        }
        let task = AgentTeamTask {
            id,
            title: title.to_owned(),
            description: draft.description,
            status: AgentTeamTaskStatus::Pending,
            owner,
            blocked_by,
            result_summary: None,
            created_by: creator.to_owned(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        candidate.push(task.clone());
        created.push(task);
    }
    validate_task_dependencies(&candidate).map_err(AppError::Config)?;
    team.tasks = candidate;
    team.next_task_id = next_id;
    Ok(created)
}

fn sanitize_optional_text(
    raw: Option<String>,
    limit: usize,
    field: &str,
) -> Result<Option<String>, AppError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > limit {
        return Err(AppError::Config(format!(
            "{field} must be at most {limit} bytes"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}
