use super::*;
use crate::provider::{
    ModelAttemptHooks, ModelAttemptObserver, ModelAttemptOutcome, ModelAttemptStatus,
};
use agena_domain::agent_teams::AgentTeamBudgetSnapshot;
use agena_plugin_host::sdk::{
    HookSubscription, ImportedModelAttemptInput, ImportedModelAttemptOutcome,
    ImportedModelAttemptStatus, ImportedModelTokenUsage, ImportedSamplingKind,
};
use agena_provider::{BillableUsageItem, CompletionUsage};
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

struct ImportedSamplingObserver {
    executor: ToolExecutor,
    session_id: i64,
    root_session_id: i64,
    root_session: SessionId,
    turn_id: String,
    request_id: String,
    kind: ImportedSamplingKind,
    agent_type: Option<String>,
    dispatch_before: bool,
    dispatch_after: bool,
    tree_budgets: Option<Arc<parking_lot::Mutex<HashMap<SessionId, TreeBudgetUsage>>>>,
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
    pub(super) async fn root_session_id(&self, session: SessionId) -> SessionId {
        match self.kernel().reader.summary(session).await {
            Ok(summary) => summary.root_session_id,
            Err(_) => session,
        }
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

    pub(in crate::session::manager) async fn check_session_tree_budget(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> SessionTreeBudgetDecision {
        let has_native = config
            .subagent_budget
            .as_ref()
            .is_some_and(agena_runtime_config::SubagentBudgetConfig::has_cumulative_limit);
        let has_codex = config
            .codex_rollout_budget
            .as_ref()
            .and_then(|b| b.max_units)
            .is_some();
        if !has_native && !has_codex {
            return SessionTreeBudgetDecision::Allow;
        }
        let root = self.root_session_id(session).await;
        let used = self.session_tree_budget_usage(root);

        if let Some(budget) = config.subagent_budget.as_ref()
            && let Some(reason) = subagent_budget_exceeded_reason(budget, used)
        {
            match budget.on_exceed {
                BudgetExceedAction::Block => return SessionTreeBudgetDecision::Block(reason),
                BudgetExceedAction::Pause => {
                    return SessionTreeBudgetDecision::Pause {
                        kind: "session_tree_budget_paused",
                        title: "Session tree budget paused",
                        reason: format!("{reason}; execution paused"),
                    };
                }
                BudgetExceedAction::ThrottleSubagents => {}
            }
        }

        if let Some(budget) = config.codex_rollout_budget.as_ref()
            && let Some(max_units) = budget.max_units
            && used.rollout_units >= max_units
        {
            match budget.on_exceed {
                BudgetExceedAction::Block => {
                    return SessionTreeBudgetDecision::Block(format!(
                        "Codex rollout budget exceeded ({:.2}/{max_units:.2} units)",
                        used.rollout_units
                    ));
                }
                BudgetExceedAction::Pause => {
                    return SessionTreeBudgetDecision::Pause {
                        kind: "codex_rollout_budget_paused",
                        title: "Codex rollout budget paused",
                        reason: format!(
                            "Codex rollout budget reached ({:.2}/{max_units:.2} units); execution paused",
                            used.rollout_units
                        ),
                    };
                }
                BudgetExceedAction::ThrottleSubagents => {}
            }
        }

        SessionTreeBudgetDecision::Allow
    }

    pub(in crate::session::manager) async fn subagent_concurrency_limit(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> Option<(usize, String)> {
        let mut effective: Option<(usize, String)> = None;
        let mut tighten = |cap: usize, reason: String| {
            let cap = cap.max(1);
            match &effective {
                Some((existing, _)) if *existing <= cap => {}
                _ => effective = Some((cap, reason)),
            }
        };

        if let Some(budget) = config.subagent_budget.as_ref()
            && let Some(cap) = budget.max_active_subagents
        {
            tighten(
                cap,
                format!(
                    "subagent concurrency limit reached (at most {cap} active subagents configured by session.subagent_budget.max_active_subagents)"
                ),
            );
        }

        let needs_usage = config.subagent_budget.as_ref().is_some_and(|b| {
            b.on_exceed == BudgetExceedAction::ThrottleSubagents && b.has_cumulative_limit()
        }) || config.codex_rollout_budget.as_ref().is_some_and(|b| {
            b.on_exceed == BudgetExceedAction::ThrottleSubagents && b.max_units.is_some()
        });
        if needs_usage {
            let root = self.root_session_id(session).await;
            let used = self.session_tree_budget_usage(root);

            if let Some(budget) = config.subagent_budget.as_ref()
                && budget.on_exceed == BudgetExceedAction::ThrottleSubagents
                && let Some(exceeded) = subagent_budget_exceeded_reason(budget, used)
            {
                let cap = budget.throttled_concurrency_cap.unwrap_or(1).max(1);
                tighten(
                    cap,
                    format!(
                        "{exceeded}; subagent concurrency throttled to at most {cap} active agents"
                    ),
                );
            }

            if let Some(budget) = config.codex_rollout_budget.as_ref()
                && budget.on_exceed == BudgetExceedAction::ThrottleSubagents
                && let Some(max_units) = budget.max_units
                && used.rollout_units >= max_units
            {
                let cap = budget.subagent_concurrency_cap.unwrap_or(1).max(1);
                tighten(
                    cap,
                    format!(
                        "Codex rollout budget throttled subagent concurrency to at most {cap} active agents"
                    ),
                );
            }
        }

        effective
    }

    pub(in crate::session::manager) async fn session_tree_budget_snapshot(
        &self,
        lead: SessionId,
        active_subagents: usize,
    ) -> Option<AgentTeamBudgetSnapshot> {
        let state = self.state_for_session(lead).await.unwrap_or_else(|_| self.state.load_full());
        let native = state.config.subagent_budget.as_ref();
        let codex = state.config.codex_rollout_budget.as_ref();
        if native.is_none() && codex.is_none() {
            return None;
        }
        let root = self.root_session_id(lead).await;
        let used = self.session_tree_budget_usage(root);
        let max_rollout_units = native
            .and_then(|b| b.max_rollout_units)
            .or_else(|| codex.and_then(|b| b.max_units));
        let native_exceeded = native.is_some_and(|b| subagent_budget_exceeded_reason(b, used).is_some());
        let codex_exceeded = codex
            .and_then(|b| b.max_units)
            .is_some_and(|max| used.rollout_units >= max);
        let effective_cap = self
            .subagent_concurrency_limit(lead, &state.config)
            .await
            .map(|(cap, _)| cap);
        Some(AgentTeamBudgetSnapshot {
            active_subagents,
            max_active_subagents: effective_cap,
            used_tokens: used.tokens,
            max_tree_tokens: native.and_then(|b| b.max_tree_tokens),
            used_cost_microusd: used.cost_microusd,
            max_tree_cost_microusd: native.and_then(|b| b.max_tree_cost_microusd),
            used_rollout_units: used.rollout_units,
            max_rollout_units,
            exceeded: native_exceeded || codex_exceeded,
        })
    }

    pub(super) async fn imported_model_attempt_hooks(
        &self,
        control: &RunControl,
        executor: &ToolExecutor,
        context: &crate::session::model::SessionExecutionContext,
        round: &RoundHandle,
        kind: ImportedSamplingKind,
    ) -> Option<ModelAttemptHooks> {
        let host = executor.plugin_manager();
        let dispatch_before = host.has_subscription(HookSubscription::IMPORTED_MODEL_ATTEMPT_BEFORE);
        let dispatch_after = host.has_subscription(HookSubscription::IMPORTED_MODEL_ATTEMPT_AFTER);
        let track_tree_budget = control
            .state
            .config
            .codex_rollout_budget
            .as_ref()
            .and_then(|budget| budget.max_units)
            .is_some()
            || control
                .state
                .config
                .subagent_budget
                .as_ref()
                .is_some_and(agena_runtime_config::SubagentBudgetConfig::has_cumulative_limit);
        if !dispatch_before && !dispatch_after && !track_tree_budget {
            return None;
        }
        let session_id = control.session.get();
        let (root_session, agent_type) = if context.relation_kind.is_subagent() {
            let root = match self.kernel().reader.summary(control.session).await {
                Ok(summary) => summary.root_session_id,
                Err(error) => {
                    tracing::warn!(session_id, %error, "could not resolve sampling hook thread ancestry");
                    control.session
                }
            };
            let profile = control
                .state
                .config
                .effective_profile_name(context.profile.as_deref(), context.relation_kind);
            (root, Some(host.imported_subagent_type(profile)))
        } else {
            (control.session, None)
        };
        Some(ModelAttemptHooks::new(Arc::new(ImportedSamplingObserver {
            executor: executor.clone(),
            session_id,
            root_session_id: root_session.get(),
            root_session,
            turn_id: control.execution.to_string(),
            request_id: round.id().get().to_string(),
            kind,
            agent_type,
            dispatch_before,
            dispatch_after,
            tree_budgets: track_tree_budget.then(|| Arc::clone(&self.session_tree_budgets)),
        })))
    }
}

impl ImportedSamplingObserver {
    fn input(&self, model: &ModelRef, number: u32) -> ImportedModelAttemptInput {
        ImportedModelAttemptInput {
            session_id: self.session_id,
            root_session_id: self.root_session_id,
            turn_id: self.turn_id.clone(),
            request_id: self.request_id.clone(),
            attempt_number: number,
            kind: self.kind,
            model: model.model_id.to_string(),
            agent_type: self.agent_type.clone(),
            outcome: None,
        }
    }
}

#[async_trait::async_trait]
impl ModelAttemptObserver for ImportedSamplingObserver {
    async fn before(&self, model: &ModelRef, number: u32) {
        if !self.dispatch_before {
            return;
        }
        self.executor
            .plugin_manager()
            .dispatch_imported_model_attempt(self.input(model, number), |key| {
                self.executor.plugin_is_enabled(key)
            })
            .await;
    }

    async fn after(
        &self,
        model: &ModelRef,
        number: u32,
        outcome: ModelAttemptOutcome,
    ) -> Option<BillableUsageItem> {
        let completed = matches!(outcome.status, ModelAttemptStatus::Completed);
        let usage_tokens = outcome
            .usage
            .as_ref()
            .map(CompletionUsage::total_tokens)
            .unwrap_or(0);
        let usage_cost_microusd = outcome
            .usage
            .as_ref()
            .map(|usage| {
                let cost = usage.effective_cost_usd();
                if cost.is_finite() && cost > 0.0 {
                    (cost * 1_000_000.0).round() as u64
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let usage_rollout_units: f64 = outcome
            .usage
            .as_ref()
            .map(|usage| {
                usage
                    .billable_items
                    .iter()
                    .filter(|item| {
                        item.unit == "codex_rollout_budget_unit"
                            || item.kind.contains("codex_rollout_budget")
                    })
                    .map(|item| item.quantity)
                    .filter(|q| q.is_finite() && *q > 0.0)
                    .sum()
            })
            .unwrap_or(0.0);
        let charge = if self.dispatch_after {
            let mut input = self.input(model, number);
            input.outcome = Some(ImportedModelAttemptOutcome {
                status: match outcome.status {
                    ModelAttemptStatus::Completed => ImportedModelAttemptStatus::Completed,
                    ModelAttemptStatus::Failed => ImportedModelAttemptStatus::Failed,
                    ModelAttemptStatus::Cancelled => ImportedModelAttemptStatus::Cancelled,
                },
                duration_ms: outcome.duration_ms,
                error: outcome.error,
                response_id: outcome.response_id,
                token_usage: outcome.usage.as_ref().map(token_usage),
                usage: outcome
                    .usage
                    .and_then(|usage| serde_json::to_value(usage).ok()),
            });
            self.executor
                .plugin_manager()
                .dispatch_imported_model_attempt(input, |key| self.executor.plugin_is_enabled(key))
                .await
        } else {
            Default::default()
        };
        if let Some(budgets) = &self.tree_budgets {
            let base_units = if usage_rollout_units > 0.0 {
                usage_rollout_units
            } else if completed {
                1.0
            } else {
                0.0
            };
            let extra_units = if charge.extra_codex_rollout_budget_units.is_finite()
                && charge.extra_codex_rollout_budget_units > 0.0
            {
                charge.extra_codex_rollout_budget_units
            } else {
                0.0
            };
            let delta_units = base_units + extra_units;
            if usage_tokens > 0 || usage_cost_microusd > 0 || delta_units > 0.0 {
                let mut map = budgets.lock();
                let entry = map.entry(self.root_session).or_default();
                entry.tokens = entry.tokens.saturating_add(usage_tokens);
                entry.cost_microusd = entry.cost_microusd.saturating_add(usage_cost_microusd);
                entry.rollout_units += delta_units;
            }
        }
        (charge.extra_codex_rollout_budget_units > 0.0).then(|| BillableUsageItem {
            kind: "extra_codex_rollout_budget_units".into(),
            quantity: charge.extra_codex_rollout_budget_units,
            unit: "codex_rollout_budget_unit".into(),
            pricing_source: Some("codex_post_model_request".into()),
            ..Default::default()
        })
    }
}

fn token_usage(usage: &CompletionUsage) -> ImportedModelTokenUsage {
    ImportedModelTokenUsage {
        input_tokens: usage.own_cache_input_tokens(),
        output_tokens: usage.output_tokens.saturating_add(usage.reasoning_tokens),
        cached_input_tokens: usage.cache_read_tokens,
        cache_write_input_tokens: usage.cache_write_tokens,
        reasoning_output_tokens: usage.reasoning_tokens,
        total_tokens: usage.own_total_tokens(),
    }
}
