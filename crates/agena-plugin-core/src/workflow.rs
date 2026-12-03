//! Shared implementation for the agent/tools/interaction/planning/repo/session plugins.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::host_api::{
    AskUserOption as HostAskUserOption, AskUserQuestion as HostAskUserQuestion, AskUserRequest,
    HostClient, HostDisplayContributeRequest, HostDisplayRemoveRequest, HostGetSessionRequest,
    HostRenameSessionRequest, HostSession, HostStorageGetRequest, HostStorageScope,
    HostStorageVisibility,
};
use agena_plugin_host::sdk::{
    CommandBeforeInput, CommandBeforeResponse, ContributionKind, PluginDisplayContent,
    PluginDisplayContribution, Result as SdkResult, ToolBeforeInput, ToolBeforePatch,
    ToolInvokeOutput, ToolTag,
};
use agena_runtime_contracts::part::AskUserToolInput;
use agena_runtime_tools::tool::ask_user;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod plan_storage;
mod review;
mod workflow_plan;
mod workflow_runtime;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkflowPluginConfig {
    pub(crate) plan: WorkflowPlanConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkflowPlanConfig {
    pub(crate) default_autorun: bool,
    /// Trusted configuration opt-in; a model argument alone cannot waive review.
    pub(crate) allow_unreviewed_activation: bool,
}

impl Default for WorkflowPlanConfig {
    fn default() -> Self {
        Self {
            default_autorun: true,
            allow_unreviewed_activation: false,
        }
    }
}

mod planning_tools;
mod runtime_tools;

pub(crate) use planning_tools::{
    PlanEditInput, PlanGetInput, PlanGetView, PlanPhaseInput, PlanReviewInput, PlanSetInput,
    WorkflowPlan, WorkflowPlanCheckpoint, WorkflowPlanExecutor, WorkflowPlanPhase,
    WorkflowPlanStep, WorkflowPlanStepInput, WorkflowPlanStepStatus,
};
pub(crate) use runtime_tools::{SessionRenameToolInput, SessionToolResponse};
pub(crate) use workflow_runtime::invoke_ask_user;

const PLAN_NAMESPACE: &str = "workflow_plan";
const PLAN_KEY_ACTIVE: &str = "active";
const PLAN_DISPLAY_CONTRIBUTION_ID: &str = "plan";

#[derive(Debug)]
enum PlanEditTarget {
    Step(usize),
    Check {
        step_index: usize,
        check_index: usize,
    },
}

/// What kind of review a plan approval request is for. Plan creation and
/// later phase transitions present slightly different titles and bodies, but
/// share the same decision flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanReviewKind {
    /// The agent just created/replaced the plan and asks for approval to start.
    Creation,
    /// The plan already exists and a status change (active/blocked/completed/...) is being reviewed.
    StatusChange,
}

pub(crate) struct WorkflowPlugin {
    host: OnceLock<Arc<dyn HostClient>>,
    config: OnceLock<WorkflowPluginConfig>,
}

impl WorkflowPlugin {
    pub(crate) fn initialize(
        &self,
        config: WorkflowPluginConfig,
        host: Arc<dyn HostClient>,
    ) -> SdkResult<()> {
        self.config
            .set(config)
            .map_err(|_| PluginError::internal("workflow plugin config already initialized"))?;
        self.initialize_host(host)
    }

    pub(crate) fn initialize_host(&self, host: Arc<dyn HostClient>) -> SdkResult<()> {
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("workflow plugin host already initialized"))
    }

    pub(crate) async fn tool_execute_before_hook(
        &self,
        input: ToolBeforeInput,
    ) -> SdkResult<Option<ToolBeforePatch>> {
        if Self::tool_allowed_during_planning(&input) {
            return Ok(None);
        }
        let Some(plan) = self.load_active_plan().await? else {
            return Ok(None);
        };
        if !Self::plan_lock_active(&plan) {
            return Ok(None);
        }
        Ok(Some(ToolBeforePatch {
            abort_reason: Some(
                "the active plan is still in planning. Use a read-only agent profile for research, or use plan.review to request approval before implementation"
                    .to_string(),
            ),
            ..ToolBeforePatch::default()
        }))
    }

    pub(crate) async fn subagent_start_hook(
        &self,
        input: agena_plugin_host::SubagentStartInput,
    ) -> SdkResult<Option<agena_plugin_host::SubagentStartPatch>> {
        if input.profile_read_only {
            return Ok(None);
        }
        let planning = self
            .load_active_plan()
            .await?
            .as_ref()
            .is_some_and(Self::plan_lock_active);
        Ok(planning.then(|| agena_plugin_host::SubagentStartPatch {
            deny_reason: Some(format!(
                "the active plan is still in planning. Profile `{}` cannot be used here. Choose a read-only agent profile, such as `explore` or `planner`.",
                input.profile.as_deref().unwrap_or("default"),
            )),
        }))
    }

    pub(crate) async fn command_execute_before_hook(
        &self,
        input: CommandBeforeInput,
    ) -> SdkResult<Option<CommandBeforeResponse>> {
        let Some(_session_id) = input.session_id else {
            return Ok(None);
        };
        let Some(plan) = self.load_active_plan().await? else {
            return Ok(None);
        };
        let command_text = Self::command_text_for_policy(&input);
        if !Self::plan_lock_active(&plan) || Self::is_probably_read_only_shell(&command_text) {
            return Ok(None);
        }
        Ok(Some(CommandBeforeResponse::Abort {
            reason: "the active plan is still in planning; only read-only shell commands are allowed until the plan is approved or cleared".to_string(),
        }))
    }

    pub(crate) async fn agent_stop_hook(
        &self,
        input: agena_plugin_host::AgentStopInput,
    ) -> SdkResult<Option<agena_plugin_host::AgentStopPatch>> {
        // A plan may legitimately continue through multiple model turns.
        // The session's model-turn budget bounds plan autorun independently
        // of the general stop-hook reentry guard.
        let Some(plan) = self.load_active_plan().await? else {
            if let Err(error) = self.sync_plan_display(input.session_id, None).await {
                tracing::warn!(
                    target: "agena::workflow",
                    diagnostic = %error.diagnostic_message(),
                    "stale plan display could not be cleared during agent.stop"
                );
            }
            return Ok(None);
        };
        // The display sync is cosmetic. A failure here must not abort the
        // stop hook, which would hide the plan autorun continuation (and, at
        // the dispatch level, every other plugin's hook run) from the run.
        if let Err(error) = self.sync_plan_display(input.session_id, Some(&plan)).await {
            tracing::warn!(
                target: "agena::workflow",
                plan = %plan.title,
                diagnostic = %error.diagnostic_message(),
                "plan display sync failed during agent.stop"
            );
        }
        if plan.phase != WorkflowPlanPhase::Active || !plan.autorun {
            return Ok(None);
        }
        let Some((step_index, step)) = Self::next_actionable_step(&plan) else {
            return Ok(None);
        };
        if step.executor != WorkflowPlanExecutor::Ai {
            return Ok(None);
        }
        Ok(Some(agena_plugin_host::AgentStopPatch {
            continue_with_message: Some(Self::autorun_prompt(
                &plan,
                step_index,
                step,
                input.run_error.as_deref(),
            )),
            reason: Some("workflow plan autorun".to_string()),
        }))
    }

    pub(crate) async fn agent_cancel_hook(
        &self,
        _input: agena_plugin_host::AgentCancelInput,
    ) -> SdkResult<()> {
        for _ in 0..4 {
            let Some(previous) = self.load_plan_record().await? else {
                return Ok(());
            };
            if !previous.plan.autorun {
                return Ok(());
            }
            let mut plan = previous.plan.clone();
            plan.autorun = false;
            if self.try_save_plan(&mut plan, Some(&previous)).await? {
                return Ok(());
            }
        }
        Err(PluginError::invalid_params(
            "the plan kept changing while cancellation was pausing autorun",
        ))
    }
}
