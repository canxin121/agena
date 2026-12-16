//! Native session-tree budget and subagent concurrency guardrails (`session.subagent_budget`).
use super::*;
use agena_domain::agent_teams::AgentTeamBudgetSnapshot;
use agena_provider::CompletionUsage;
use agena_runtime_config::BudgetExceedAction;

#[derive(Debug, Clone, Copy, Default)]
pub(in crate::session::manager) struct TreeBudgetUsage {
    pub tokens: u64,
    pub cost_microusd: u64,
    pub rollout_units: f64,
}

pub(in crate::session::manager) enum SessionTreeBudgetDecision {
    Allow,
    Pause {
        kind: &'static str,
        title: &'static str,
        reason: String,
    },
    Block(String),
}

fn subagent_budget_exceeded_reason(
    budget: &agena_runtime_config::SubagentBudgetConfig,
    used: TreeBudgetUsage,
) -> Option<String> {
    if let Some(max_tokens) = budget.max_tree_tokens
        && used.tokens >= max_tokens
    {
        return Some(format!(
            "Session tree token budget reached ({}/{max_tokens} tokens)",
            used.tokens
        ));
    }
    if let Some(max_cost) = budget.max_tree_cost_microusd
        && used.cost_microusd >= max_cost
    {
        return Some(format!(
            "Session tree cost budget reached (${:.4}/${:.4})",
            used.cost_microusd as f64 / 1_000_000.0,
            max_cost as f64 / 1_000_000.0
        ));
    }
    if let Some(max_units) = budget.max_rollout_units
        && used.rollout_units >= max_units
    {
        return Some(format!(
            "Session tree rollout budget reached ({:.2}/{max_units:.2} units)",
            used.rollout_units
        ));
    }
    None
}

impl SessionManager {
    pub(in crate::session::manager) async fn root_session_id(
        &self,
        session: SessionId,
    ) -> SessionId {
        let mut current = session;
        for _ in 0..8 {
            let Ok(config) = self.kernel().reader.configuration(current).await else {
                break;
            };
            match config.parent_session_id {
                Some(parent) if parent != current => current = parent,
                _ => break,
            }
        }
        current
    }

    pub(in crate::session::manager) fn session_tree_budget_usage(
        &self,
        root_session: SessionId,
    ) -> TreeBudgetUsage {
        self.session_tree_budgets
            .lock()
            .get(&root_session)
            .copied()
            .unwrap_or_default()
    }

    pub(in crate::session::manager) async fn record_session_tree_usage(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
        usage: Option<&CompletionUsage>,
    ) {
        let track = config
            .subagent_budget
            .as_ref()
            .is_some_and(agena_runtime_config::SubagentBudgetConfig::has_cumulative_limit);
        if !track {
            return;
        }
        let usage_tokens = usage.map(CompletionUsage::total_tokens).unwrap_or(0);
        let usage_cost_microusd = usage
            .map(|u| {
                let cost = u.effective_cost_usd();
                if cost.is_finite() && cost > 0.0 {
                    (cost * 1_000_000.0).round() as u64
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let delta_units = 1.0_f64;
        let root = self.root_session_id(session).await;
        let mut map = self.session_tree_budgets.lock();
        let entry = map.entry(root).or_default();
        entry.tokens = entry.tokens.saturating_add(usage_tokens);
        entry.cost_microusd = entry.cost_microusd.saturating_add(usage_cost_microusd);
        entry.rollout_units += delta_units;
    }

    pub(in crate::session::manager) async fn check_session_tree_budget(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> SessionTreeBudgetDecision {
        let Some(budget) = config.subagent_budget.as_ref() else {
            return SessionTreeBudgetDecision::Allow;
        };
        if !budget.has_cumulative_limit() {
            return SessionTreeBudgetDecision::Allow;
        }
        let root = self.root_session_id(session).await;
        let used = self.session_tree_budget_usage(root);
        let Some(reason) = subagent_budget_exceeded_reason(budget, used) else {
            return SessionTreeBudgetDecision::Allow;
        };
        match budget.on_exceed {
            BudgetExceedAction::Block => SessionTreeBudgetDecision::Block(reason),
            BudgetExceedAction::Pause => SessionTreeBudgetDecision::Pause {
                kind: "session_tree_budget_paused",
                title: "Session tree budget paused",
                reason: format!("{reason}; execution paused"),
            },
            BudgetExceedAction::ThrottleSubagents => SessionTreeBudgetDecision::Allow,
        }
    }

    pub(in crate::session::manager) async fn subagent_concurrency_limit(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> Option<(usize, String)> {
        let default_cap = super::agents::MAX_ACTIVE_AGENTS_PER_PARENT;
        let mut effective: Option<(usize, String)> = Some((
            default_cap,
            format!(
                "a parent may have at most {default_cap} active agents; wait for one to finish, reuse an existing agent with agent.followup, or raise session.subagent_budget.max_active_subagents"
            ),
        ));
        let Some(budget) = config.subagent_budget.as_ref() else {
            return effective;
        };

        if let Some(cap) = budget.max_active_subagents {
            let cap = cap.max(1);
            effective = Some((
                cap,
                format!(
                    "subagent concurrency limit reached (at most {cap} active subagents configured by session.subagent_budget.max_active_subagents)"
                ),
            ));
        }
        if budget.on_exceed == BudgetExceedAction::ThrottleSubagents
            && budget.has_cumulative_limit()
        {
            let root = self.root_session_id(session).await;
            let used = self.session_tree_budget_usage(root);
            if let Some(exceeded) = subagent_budget_exceeded_reason(budget, used) {
                let cap = budget.throttled_concurrency_cap.unwrap_or(1).max(1);
                let tightened = effective
                    .as_ref()
                    .is_none_or(|(existing, _)| cap < *existing);
                if tightened {
                    effective = Some((
                        cap,
                        format!(
                            "{exceeded}; subagent concurrency throttled to at most {cap} active agents"
                        ),
                    ));
                }
            }
        }

        effective
    }

    pub(in crate::session::manager) async fn session_tree_budget_snapshot(
        &self,
        lead: SessionId,
        active_subagents: usize,
    ) -> Option<AgentTeamBudgetSnapshot> {
        let state = self
            .state_for_session(lead)
            .await
            .unwrap_or_else(|_| self.state.load_full());
        let budget = state.config.subagent_budget.as_ref()?;
        let root = self.root_session_id(lead).await;
        let used = self.session_tree_budget_usage(root);
        let exceeded = subagent_budget_exceeded_reason(budget, used).is_some();
        let effective_cap = self
            .subagent_concurrency_limit(lead, &state.config)
            .await
            .map(|(cap, _)| cap);
        Some(AgentTeamBudgetSnapshot {
            active_subagents,
            max_active_subagents: effective_cap,
            used_tokens: used.tokens,
            max_tree_tokens: budget.max_tree_tokens,
            used_cost_microusd: used.cost_microusd,
            max_tree_cost_microusd: budget.max_tree_cost_microusd,
            used_rollout_units: used.rollout_units,
            max_rollout_units: budget.max_rollout_units,
            exceeded,
        })
    }
}
