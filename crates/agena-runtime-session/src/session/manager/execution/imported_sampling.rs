use super::*;
use crate::provider::{
    ModelAttemptHooks, ModelAttemptObserver, ModelAttemptOutcome, ModelAttemptStatus,
};
use agena_plugin_host::sdk::{
    HookSubscription, ImportedModelAttemptInput, ImportedModelAttemptOutcome,
    ImportedModelAttemptStatus, ImportedModelTokenUsage, ImportedSamplingKind,
};
use agena_provider::{BillableUsageItem, CompletionUsage};
use agena_runtime_config::CodexRolloutBudgetAction;

pub(super) enum CodexRolloutBudgetDecision {
    Allow,
    Pause(String),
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
    rollout_budgets: Option<Arc<parking_lot::Mutex<HashMap<SessionId, f64>>>>,
}

impl SessionManager {
    pub(super) async fn root_session_id(&self, session: SessionId) -> SessionId {
        match self.kernel().reader.summary(session).await {
            Ok(summary) => summary.root_session_id,
            Err(_) => session,
        }
    }

    pub(super) fn codex_rollout_budget_used(&self, root_session: SessionId) -> f64 {
        self.codex_rollout_budgets
            .lock()
            .get(&root_session)
            .copied()
            .unwrap_or(0.0)
    }

    pub(super) async fn check_codex_rollout_budget(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> CodexRolloutBudgetDecision {
        let Some(budget) = config.codex_rollout_budget.as_ref() else {
            return CodexRolloutBudgetDecision::Allow;
        };
        let Some(max_units) = budget.max_units else {
            return CodexRolloutBudgetDecision::Allow;
        };
        let root = self.root_session_id(session).await;
        let used = self.codex_rollout_budget_used(root);
        if used < max_units {
            return CodexRolloutBudgetDecision::Allow;
        }
        match budget.on_exceed {
            CodexRolloutBudgetAction::Block => CodexRolloutBudgetDecision::Block(format!(
                "Codex rollout budget exceeded ({used:.2}/{max_units:.2} units)"
            )),
            CodexRolloutBudgetAction::Pause => CodexRolloutBudgetDecision::Pause(format!(
                "Codex rollout budget reached ({used:.2}/{max_units:.2} units); execution paused"
            )),
            CodexRolloutBudgetAction::ThrottleSubagents => CodexRolloutBudgetDecision::Allow,
        }
    }

    pub(in crate::session::manager) async fn codex_subagent_cap(
        &self,
        session: SessionId,
        config: &RuntimeSessionManagerConfig,
    ) -> Option<usize> {
        let budget = config.codex_rollout_budget.as_ref()?;
        let max_units = budget.max_units?;
        if budget.on_exceed != CodexRolloutBudgetAction::ThrottleSubagents {
            return None;
        }
        let root = self.root_session_id(session).await;
        let used = self.codex_rollout_budget_used(root);
        (used >= max_units).then(|| budget.subagent_concurrency_cap.unwrap_or(1).max(1))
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
        let track_rollout = control
            .state
            .config
            .codex_rollout_budget
            .as_ref()
            .and_then(|budget| budget.max_units)
            .is_some();
        if !dispatch_before && !dispatch_after && !track_rollout {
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
            rollout_budgets: track_rollout.then(|| Arc::clone(&self.codex_rollout_budgets)),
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
        if let Some(budgets) = &self.rollout_budgets {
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
            let delta = base_units + extra_units;
            if delta > 0.0 {
                let mut map = budgets.lock();
                *map.entry(self.root_session).or_insert(0.0) += delta;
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
