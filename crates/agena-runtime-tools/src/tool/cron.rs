//! cron_create / cron_list / cron_delete / cron_update / cron_pause / cron_resume / cron_history
//! plugin tools.

use std::sync::Arc;

use agena_scheduler::{JobKind, MisfirePolicy, RetryPolicy, ScheduledJob, Scheduler};
use agena_tool::CronRunSummary;

use crate::part::{
    CronCreateToolInput, CronDeleteToolInput, CronHistoryToolInput, CronJobControlToolInput,
    CronMisfirePolicyInput, CronRetryPolicyInput, CronUpdateToolInput,
};

use super::{ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution, ToolPayloadOutput};
use agena_tool::CronJobSummary;

pub(super) async fn execute_create_async(
    executor: &ToolExecutor,
    input: &CronCreateToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let scheduler = require_scheduler(executor)?;
    let mut job = ScheduledJob::new_cron_in_timezone(
        input.expression.trim(),
        input.prompt.trim(),
        input.max_age_days,
        input.timezone.trim(),
    )
    .map_err(|e| ToolError::plugin(format!("cron_create: {e}")))?;
    job.set_recovery_policy(
        scheduler_misfire_policy(input.misfire_policy),
        scheduler_retry_policy(&input.retry_policy),
    );
    match context.launch_provenance {
        Some(provenance) => {
            if context.session_id != Some(provenance.session_id)
                || context.call_id != Some(provenance.call_id)
            {
                return Err(ToolError::plugin(
                    "cron_create: launch provenance does not match the tool context".to_owned(),
                ));
            }
            job.set_launch_provenance(provenance);
        }
        None => {
            if let Some(session_id) = context.session_id {
                job.set_owner(session_id);
            }
        }
    }
    job.owner_workspace = Some(
        tokio::fs::canonicalize(executor.workspace_root())
            .await
            .map_err(ToolError::Io)?
            .display()
            .to_string(),
    );
    let id = job.id;
    let next = job.next_fire_at.map(|t| t.to_rfc3339());
    scheduler
        .add(job)
        .await
        .map_err(|error| ToolError::plugin(format!("cron_create: {error}")))?;

    let view = ToolExecutionView::simple(
        "Create schedule",
        next.as_deref()
            .map(|next| format!("Next run {next}"))
            .unwrap_or_else(|| "Created · no next run".to_string()),
        format!(
            "scheduled cron `{}` in `{}` -> {:?}",
            input.expression,
            input.timezone,
            next.as_deref()
        ),
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronCreate {
            id: id.to_string(),
            next_fire_at: next,
        },
        view,
    ))
}

#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
    agena_plugin_sdk::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
/// Input parameters for listing scheduled cron jobs with pagination.
pub struct CronListToolInput {
    /// Zero-based offset returned by the previous page.
    offset: u32,
    /// Maximum jobs on this page. The default is 20.
    #[schemars(range(min = 1, max = 50))]
    limit: Option<u32>,
    /// Select a single job owned by this session.
    id: Option<String>,
    /// Include the full prompt for the selected job.
    include_prompt: bool,
}

impl CronListToolInput {
    fn validate(&self) -> Result<(), ToolError> {
        if self.include_prompt && self.id.is_none() {
            return Err(ToolError::invalid_input("include_prompt requires a job id"));
        }
        if self.limit.is_some_and(|limit| !(1..=50).contains(&limit)) {
            return Err(ToolError::invalid_input("cron.list limit must be 1–50"));
        }
        Ok(())
    }
}

pub(super) async fn execute_list_async(
    executor: &ToolExecutor,
    input: &CronListToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    input.validate()?;
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let jobs = scheduler
        .list_owned(&workspace, context.session_id)
        .await
        .map_err(|error| ToolError::plugin(format!("cron_list: {error}")))?;
    list_page(jobs, input)
}

fn list_page(
    mut jobs: Vec<ScheduledJob>,
    input: &CronListToolInput,
) -> Result<ToolPayloadExecution, ToolError> {
    if let Some(id) = &input.id {
        let id = parse_job_id("cron_list", id)?;
        jobs.retain(|job| job.id == id);
    }
    jobs.sort_unstable_by_key(|job| job.id);
    let total = jobs.len();
    let offset = input.offset as usize;
    let limit = input.limit.unwrap_or(20) as usize;
    let summaries = jobs
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|job| summarize(job, input.include_prompt))
        .collect::<Vec<_>>();
    let returned = summaries.len();
    let next = (returned > 0 && offset + returned < total).then_some(offset + returned);
    let mut lines = Vec::new();
    for job in &summaries {
        let state = if job.completed {
            "complete"
        } else if job.paused {
            "paused"
        } else {
            "active"
        };
        let next_run = job
            .retry_at
            .as_deref()
            .or(job.next_fire_at.as_deref())
            .unwrap_or("none");
        lines.push(format!(
            "{} · {} · {state} · next {next_run}",
            job.id, job.kind
        ));
    }
    if let Some(next) = next {
        lines.push(format!(
            "More schedules available. Continue with offset={next}."
        ));
    }
    if lines.is_empty() {
        lines.push(if total == 0 {
            "No scheduled jobs.".into()
        } else {
            "No jobs on this page.".into()
        });
    }
    let mut view = ToolExecutionView::simple(
        "List schedules",
        format!("{returned} of {total} schedules"),
        lines.join("\n"),
    );
    for (key, value) in [("total", total), ("offset", offset), ("returned", returned)] {
        view.metadata.insert(key.into(), value.to_string());
    }
    view.metadata
        .insert("has_more".into(), next.is_some().to_string());
    if let Some(next) = next {
        view.metadata.insert("next_offset".into(), next.to_string());
    }
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronList { jobs: summaries },
        view,
    ))
}

pub(super) async fn execute_delete_async(
    executor: &ToolExecutor,
    input: &CronDeleteToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let id = uuid::Uuid::parse_str(input.id.trim())
        .map_err(|e| ToolError::plugin(format!("cron_delete: invalid id: {e}")))?;
    let removed = scheduler
        .remove_owned(&workspace, context.session_id, id)
        .await
        .map_err(|error| ToolError::plugin(format!("cron_delete: {error}")))?;
    let view = ToolExecutionView::simple(
        "Delete schedule",
        if removed { "Removed" } else { "Not found" },
        format!("removed: {removed}"),
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronDelete {
            id: id.to_string(),
            removed,
        },
        view,
    ))
}

pub(super) async fn execute_update_async(
    executor: &ToolExecutor,
    input: &CronUpdateToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    if input.prompt.is_none()
        && input.expression.is_none()
        && input.max_age_days.is_none()
        && input.misfire_policy.is_none()
        && input.retry_policy.is_none()
    {
        return Err(ToolError::plugin(
            "cron_update: provide prompt, expression, max_age_days, misfire_policy, or retry_policy"
                .to_string(),
        ));
    }
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let id = parse_job_id("cron_update", input.id.as_str())?;
    let prompt = normalized_optional(input.prompt.clone());
    let expression = normalized_optional(input.expression.clone());
    let max_age_days = input.max_age_days;
    let misfire_policy = input.misfire_policy.map(scheduler_misfire_policy);
    let retry_policy = input.retry_policy.as_ref().map(scheduler_retry_policy);
    let updated = scheduler
        .update_owned(
            &workspace,
            context.session_id,
            id,
            prompt,
            expression,
            max_age_days,
            misfire_policy,
            retry_policy,
        )
        .await
        .map_err(|error| ToolError::plugin(format!("cron_update: {error}")))?
        .ok_or_else(|| ToolError::plugin(format!("cron_update: job {id} was not found")))?;
    let summary = summarize(updated, true);
    let view = ToolExecutionView::simple(
        "Update schedule",
        summary
            .next_fire_at
            .as_deref()
            .map(|next| format!("Updated · next run {next}"))
            .unwrap_or_else(|| "Updated · no next run".to_string()),
        format!("updated job {id}; next={:?}", summary.next_fire_at),
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronUpdate { job: summary },
        view,
    ))
}

pub(super) async fn execute_pause_async(
    executor: &ToolExecutor,
    input: &CronJobControlToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let id = parse_job_id("cron_pause", input.id.as_str())?;
    let job = scheduler
        .pause_owned(&workspace, context.session_id, id)
        .await
        .map_err(|error| ToolError::plugin(format!("cron_pause: {error}")))?
        .ok_or_else(|| ToolError::plugin(format!("cron_pause: job {id} was not found")))?;
    let summary = summarize(job, true);
    let view = ToolExecutionView::simple(
        "Pause schedule",
        if summary.paused {
            "Paused"
        } else {
            "Not paused"
        },
        format!("paused job {id}: {}", summary.paused),
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronPause { job: summary },
        view,
    ))
}

pub(super) async fn execute_resume_async(
    executor: &ToolExecutor,
    input: &CronJobControlToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let id = parse_job_id("cron_resume", input.id.as_str())?;
    let job = scheduler
        .resume_owned(&workspace, context.session_id, id)
        .await
        .map_err(|error| ToolError::plugin(format!("cron_resume: {error}")))?
        .ok_or_else(|| ToolError::plugin(format!("cron_resume: job {id} was not found")))?;
    let summary = summarize(job, true);
    let view = ToolExecutionView::simple(
        "Resume schedule",
        if summary.completed {
            "Already completed".to_string()
        } else {
            summary
                .next_fire_at
                .as_deref()
                .map(|next| format!("Resumed · next run {next}"))
                .unwrap_or_else(|| "Resumed · no next run".to_string())
        },
        if summary.completed {
            format!("job {id} is terminal and cannot resume")
        } else {
            format!("resumed job {id}; next={:?}", summary.next_fire_at)
        },
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronResume { job: summary },
        view,
    ))
}

pub(super) async fn execute_history_async(
    executor: &ToolExecutor,
    input: &CronHistoryToolInput,
    context: &super::ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let workspace = tokio::fs::canonicalize(executor.workspace_root())
        .await
        .map_err(ToolError::Io)?
        .display()
        .to_string();
    let scheduler = require_scheduler(executor)?;
    let filter_id = input
        .id
        .as_deref()
        .map(|id| parse_job_id("cron_history", id))
        .transpose()?;
    let mut entries = scheduler
        .history_owned(
            &workspace,
            context.session_id,
            filter_id,
            input.limit as usize,
        )
        .await
        .map_err(|error| ToolError::plugin(format!("cron_history: {error}")))?
        .into_iter()
        .map(|entry| CronRunSummary {
            job_id: entry.job_id.to_string(),
            triggered_at: entry.record.triggered_at.to_rfc3339(),
            finished_at: entry.record.finished_at.to_rfc3339(),
            status: format!("{:?}", entry.record.status).to_ascii_lowercase(),
            scheduled_for: entry.record.scheduled_for.map(|time| time.to_rfc3339()),
            delivery_key: entry.record.delivery_key,
            attempt: entry.record.attempt,
            session_id: entry.record.session_id,
            failure: entry.record.failure.map(Into::into),
        })
        .collect::<Vec<_>>();
    // A database-backed ledger has a stable newest-first order.  Keep this
    // deterministic for in-memory/embedded stores as well before returning
    // the JSON payload that callers can export without choosing a host path.
    entries.sort_by(|left, right| right.finished_at.cmp(&left.finished_at));
    let view = ToolExecutionView::simple(
        "Schedule history",
        format!("{} runs", entries.len()),
        if entries.is_empty() {
            "no scheduler history".to_string()
        } else {
            format!("{} scheduler run record(s)", entries.len())
        },
    );
    Ok(ToolPayloadExecution::new(
        ToolPayloadOutput::CronHistory { entries },
        view,
    ))
}

fn require_scheduler(executor: &ToolExecutor) -> Result<Arc<Scheduler>, ToolError> {
    executor
        .scheduler()
        .cloned()
        .ok_or_else(|| ToolError::plugin("scheduler not configured".to_string()))
}

fn parse_job_id(operation: &str, id: &str) -> Result<uuid::Uuid, ToolError> {
    uuid::Uuid::parse_str(id.trim())
        .map_err(|error| ToolError::plugin(format!("{operation}: invalid id: {error}")))
}

fn normalized_optional(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string())
}

fn summarize(j: ScheduledJob, include_prompt: bool) -> CronJobSummary {
    let timezone = matches!(&j.kind, JobKind::Cron { .. }).then(|| j.cron_timezone().to_owned());
    let (kind, expression, at) = match &j.kind {
        JobKind::Cron { expression, .. } => ("cron", Some(expression.clone()), None),
        JobKind::Once { at } => ("once", None, Some(at.to_rfc3339())),
    };
    CronJobSummary {
        id: j.id.to_string(),
        kind: kind.to_string(),
        expression,
        timezone,
        at,
        prompt: if include_prompt {
            j.prompt
        } else {
            String::new()
        },
        next_fire_at: j.next_fire_at.map(|t| t.to_rfc3339()),
        last_fired_at: j.last_fired_at.map(|t| t.to_rfc3339()),
        paused: j.paused,
        completed: j.completed,
        misfire_policy: format!("{:?}", j.misfire_policy).to_ascii_lowercase(),
        retry_max_attempts: j.retry_policy.max_attempts,
        retry_at: j.retry_at.map(|time| time.to_rfc3339()),
        last_run_status: j
            .last_run
            .as_ref()
            .map(|run| format!("{:?}", run.status).to_ascii_lowercase()),
        last_run_failure: j.last_run.and_then(|run| run.failure).map(Into::into),
    }
}

fn scheduler_misfire_policy(input: CronMisfirePolicyInput) -> MisfirePolicy {
    match input {
        CronMisfirePolicyInput::Skip => MisfirePolicy::Skip,
        CronMisfirePolicyInput::RunOnceNow => MisfirePolicy::RunOnceNow,
        CronMisfirePolicyInput::Reschedule => MisfirePolicy::Reschedule,
    }
}

fn scheduler_retry_policy(input: &CronRetryPolicyInput) -> RetryPolicy {
    RetryPolicy {
        max_attempts: input.max_attempts,
        initial_delay_seconds: input.initial_delay_seconds,
        max_delay_seconds: input.max_delay_seconds,
        multiplier: input.multiplier,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_list_payload_and_schema_share_the_paging_fields() {
        let params = serde_json::json!({"offset":2, "limit":3, "id":"job", "include_prompt":true});
        let parsed = CronListToolInput::parse_input(params.clone()).unwrap();
        let invocation =
            agena_domain::ToolInvocation::new("agena.cron.list", params.try_into().unwrap());
        let Some(super::super::ToolPayloadInput::CronList(input)) =
            super::super::ToolPayloadInput::from_invocation(&invocation)
        else {
            panic!("expected cron list payload");
        };
        assert_eq!(input, parsed);
        assert_eq!(input.offset, 2);
        assert_eq!(input.limit, Some(3));
        assert_eq!(input.id.as_deref(), Some("job"));
        assert!(input.include_prompt);
        assert!(input.validate().is_ok());
        for field in ["offset", "limit", "id", "include_prompt"] {
            assert!(
                CronListToolInput::input_schema()["properties"]
                    .get(field)
                    .is_some()
            );
        }
        assert!(CronListToolInput { id: None, ..input }.validate().is_err());
    }

    #[test]
    fn list_is_paged_and_the_selected_prompt_is_opt_in() {
        let mut jobs = (1..=3)
            .map(|id| {
                let mut job = ScheduledJob::new_once(chrono::Utc::now(), format!("prompt {id}"));
                job.id = uuid::Uuid::from_u128(id);
                job
            })
            .collect::<Vec<_>>();
        jobs.reverse();
        let first = list_page(
            jobs.clone(),
            &CronListToolInput {
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(first.view.metadata["next_offset"], "2");
        let ToolPayloadOutput::CronList { jobs: page } = first.output else {
            panic!("expected schedules")
        };
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].id, uuid::Uuid::from_u128(1).to_string());
        assert!(page.iter().all(|job| job.prompt.is_empty()));
        let tail = list_page(
            jobs.clone(),
            &CronListToolInput {
                offset: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(tail.view.metadata["returned"], "1");
        assert_eq!(tail.view.metadata["has_more"], "false");
        let selected = list_page(
            jobs,
            &CronListToolInput {
                id: Some(uuid::Uuid::from_u128(2).to_string()),
                include_prompt: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!selected.view.output_text.contains("prompt 2"));
        let ToolPayloadOutput::CronList { jobs: page } = selected.output else {
            panic!("expected schedules")
        };
        assert_eq!(page[0].prompt, "prompt 2");
    }
}
