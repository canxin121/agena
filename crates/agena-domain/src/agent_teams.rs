//! Built-in Agent Teams domain types and task-graph validation helpers.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of tasks allowed in a single agent team board.
pub const MAX_TEAM_TASKS: usize = 256;
/// Maximum serialized byte size of a team's persisted state.
pub const MAX_TEAM_STATE_BYTES: usize = 512 * 1024;
/// Maximum character length of a team identifier.
pub const MAX_TEAM_NAME_LEN: usize = 64;
/// Maximum character length of a team task title.
pub const MAX_TASK_TITLE_LEN: usize = 200;
/// Maximum character length of a team task description.
pub const MAX_TASK_DESCRIPTION_LEN: usize = 8 * 1024;
/// Maximum character length of a completed task's result summary.
pub const MAX_TASK_SUMMARY_LEN: usize = 4 * 1024;

/// Lifecycle status of a task on an agent team's task board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentTeamTaskStatus {
    /// Waiting to be claimed or unblocked.
    #[default]
    Pending,
    /// Actively being worked on by an assigned teammate.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Explicitly marked blocked pending external resolution.
    Blocked,
    /// Cancelled and will not be executed.
    Cancelled,
}

impl AgentTeamTaskStatus {
    /// Returns the canonical snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }

    /// Returns `true` when the task has reached a terminal state (`Completed` or `Cancelled`).
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// Durable record for one task on an agent team board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamTask {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub status: AgentTeamTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    pub created_by: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Projected view of an `AgentTeamTask` enriched with dependency readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamTaskView {
    #[serde(flatten)]
    pub task: AgentTeamTask,
    /// True when status is `pending` and every blocker in `blocked_by` is `completed`.
    pub is_ready: bool,
    /// Subset of `blocked_by` whose tasks are not yet `completed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_blockers: Vec<String>,
}

/// Point-in-time status snapshot of one member in an agent team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamMemberSnapshot {
    pub name: String,
    pub agent_id: i64,
    pub is_lead: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specialty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    pub status: String,
    #[serde(default)]
    pub active_tasks: usize,
    #[serde(default)]
    pub completed_tasks: usize,
    pub joined_at_ms: i64,
}

/// Aggregate resource-budget usage and limits for an agent team.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamBudgetSnapshot {
    pub active_subagents: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_subagents: Option<usize>,
    pub used_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tree_tokens: Option<u64>,
    pub used_cost_microusd: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tree_cost_microusd: Option<u64>,
    #[serde(default)]
    pub used_rollout_units: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rollout_units: Option<f64>,
    pub exceeded: bool,
}

impl PartialEq for AgentTeamBudgetSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.active_subagents == other.active_subagents
            && self.max_active_subagents == other.max_active_subagents
            && self.used_tokens == other.used_tokens
            && self.max_tree_tokens == other.max_tree_tokens
            && self.used_cost_microusd == other.used_cost_microusd
            && self.max_tree_cost_microusd == other.max_tree_cost_microusd
            && self.used_rollout_units.to_bits() == other.used_rollout_units.to_bits()
            && self.max_rollout_units.map(f64::to_bits) == other.max_rollout_units.map(f64::to_bits)
            && self.exceeded == other.exceeded
    }
}

impl Eq for AgentTeamBudgetSnapshot {}

/// Summary task counts grouped by status and readiness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamTaskCounts {
    pub total: usize,
    pub pending: usize,
    pub ready: usize,
    pub in_progress: usize,
    pub completed: usize,
    pub blocked: usize,
    pub cancelled: usize,
}

/// Full read-model snapshot of an agent team's membership, tasks, and budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamSnapshot {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub lead_session_id: i64,
    pub active: bool,
    pub revision: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub members: Vec<AgentTeamMemberSnapshot>,
    pub task_counts: AgentTeamTaskCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<AgentTeamTaskView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<AgentTeamBudgetSnapshot>,
}

/// HTTP request body for shutting down a teammate or disbanding a team.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamShutdownHttpRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub disband: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// HTTP response payload returning the active team attached to a session, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamSessionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<AgentTeamSnapshot>,
}

/// Single file status entry inside a teammate's Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamWorktreeStatusEntry {
    pub path: String,
    /// `added`, `modified`, `deleted`, `renamed`, or `untracked`.
    pub status: String,
}

/// Diff summary and patch text for a teammate's isolated Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamWorktreeDiff {
    pub member_name: String,
    pub agent_id: i64,
    pub worktree_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub entries: Vec<AgentTeamWorktreeStatusEntry>,
    pub diff: String,
    pub truncated: bool,
}

/// HTTP request body for integrating a teammate's worktree changes into the parent workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamWorktreeIntegrateHttpRequest {
    /// Validate patch applicability and untracked file safety without modifying the workspace.
    #[serde(default)]
    pub check_only: bool,
    /// Release and remove the teammate's worktree after changes integrate cleanly.
    #[serde(default)]
    pub cleanup_after: bool,
}

/// Result of checking or applying a teammate's worktree changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamWorktreeIntegrateResult {
    pub member_name: String,
    pub agent_id: i64,
    pub applied: bool,
    pub check_only: bool,
    pub cleaned_up: bool,
    pub tracked_files: usize,
    pub untracked_files: usize,
    pub message: String,
}

/// HTTP request body for discarding a teammate's isolated worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamWorktreeDiscardHttpRequest {
    /// Force removal even when the worktree still contains uncommitted edits or commits.
    #[serde(default)]
    pub force: bool,
}

/// Result of discarding a teammate's isolated worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTeamWorktreeDiscardResult {
    pub member_name: String,
    pub agent_id: i64,
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

/// Validate and normalize a team identifier (`1..=64` ASCII alphanumeric, `-`, `_`, `.`).
pub fn validate_team_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TEAM_NAME_LEN {
        return Err(format!(
            "team name must be 1..={MAX_TEAM_NAME_LEN} characters"
        ));
    }
    if !trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(
            "team name may contain only ASCII letters, digits, hyphens, underscores, or dots"
                .into(),
        );
    }
    Ok(trimmed.to_owned())
}

/// Build views and summary counts for a task board, computing open blockers and readiness.
pub fn project_team_tasks(
    tasks: &[AgentTeamTask],
) -> (Vec<AgentTeamTaskView>, AgentTeamTaskCounts) {
    let statuses: BTreeMap<&str, AgentTeamTaskStatus> = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.status))
        .collect();
    let mut counts = AgentTeamTaskCounts {
        total: tasks.len(),
        ..Default::default()
    };
    let mut views = Vec::with_capacity(tasks.len());
    for task in tasks {
        let open_blockers: Vec<String> = task
            .blocked_by
            .iter()
            .filter(|dep| statuses.get(dep.as_str()) != Some(&AgentTeamTaskStatus::Completed))
            .cloned()
            .collect();
        let is_ready = task.status == AgentTeamTaskStatus::Pending && open_blockers.is_empty();
        match task.status {
            AgentTeamTaskStatus::Pending => counts.pending += 1,
            AgentTeamTaskStatus::InProgress => counts.in_progress += 1,
            AgentTeamTaskStatus::Completed => counts.completed += 1,
            AgentTeamTaskStatus::Blocked => counts.blocked += 1,
            AgentTeamTaskStatus::Cancelled => counts.cancelled += 1,
        }
        if is_ready {
            counts.ready += 1;
        }
        views.push(AgentTeamTaskView {
            task: task.clone(),
            is_ready,
            open_blockers,
        });
    }
    (views, counts)
}

/// Detect whether adding/keeping `blocked_by` edges produces a dependency cycle.
pub fn validate_task_dependencies(tasks: &[AgentTeamTask]) -> Result<(), String> {
    let by_id: BTreeMap<&str, &[String]> = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.blocked_by.as_slice()))
        .collect();
    for task in tasks {
        for dep in &task.blocked_by {
            if dep == &task.id {
                return Err(format!("task `{}` cannot depend on itself", task.id));
            }
            if !by_id.contains_key(dep.as_str()) {
                return Err(format!(
                    "task `{}` references unknown dependency `{dep}`",
                    task.id
                ));
            }
        }
    }
    let mut visited = BTreeSet::new();
    let mut stack = BTreeSet::new();
    for task in tasks {
        if has_cycle(task.id.as_str(), &by_id, &mut visited, &mut stack) {
            return Err(format!(
                "task dependency cycle detected involving `{}`",
                task.id
            ));
        }
    }
    Ok(())
}

fn has_cycle<'a>(
    node: &'a str,
    graph: &BTreeMap<&'a str, &'a [String]>,
    visited: &mut BTreeSet<&'a str>,
    stack: &mut BTreeSet<&'a str>,
) -> bool {
    if stack.contains(node) {
        return true;
    }
    if visited.contains(node) {
        return false;
    }
    visited.insert(node);
    stack.insert(node);
    if let Some(deps) = graph.get(node) {
        for dep in *deps {
            if has_cycle(dep.as_str(), graph, visited, stack) {
                return true;
            }
        }
    }
    stack.remove(node);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_task(id: &str, status: AgentTeamTaskStatus, blocked_by: &[&str]) -> AgentTeamTask {
        AgentTeamTask {
            id: id.into(),
            title: format!("Task {id}"),
            description: String::new(),
            status,
            owner: None,
            blocked_by: blocked_by.iter().map(|s| (*s).to_owned()).collect(),
            result_summary: None,
            created_by: "lead".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn validates_team_names() {
        assert_eq!(
            validate_team_name("  core-team_1.0 ").unwrap(),
            "core-team_1.0"
        );
        assert!(validate_team_name("").is_err());
        assert!(validate_team_name("bad/team").is_err());
        assert!(validate_team_name("bad name").is_err());
    }

    #[test]
    fn projects_task_readiness_and_detects_cycles() {
        let tasks = vec![
            sample_task("t1", AgentTeamTaskStatus::Completed, &[]),
            sample_task("t2", AgentTeamTaskStatus::Pending, &["t1"]),
            sample_task("t3", AgentTeamTaskStatus::Pending, &["t2"]),
        ];
        validate_task_dependencies(&tasks).unwrap();
        let (views, counts) = project_team_tasks(&tasks);
        assert_eq!(counts.total, 3);
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.pending, 2);
        assert_eq!(counts.ready, 1);
        assert!(views[1].is_ready);
        assert!(!views[2].is_ready);
        assert_eq!(views[2].open_blockers, vec!["t2"]);

        let cyclic = vec![
            sample_task("t1", AgentTeamTaskStatus::Pending, &["t2"]),
            sample_task("t2", AgentTeamTaskStatus::Pending, &["t1"]),
        ];
        assert!(validate_task_dependencies(&cyclic).is_err());
    }
}
