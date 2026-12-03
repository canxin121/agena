use super::{PlanReviewKind, WorkflowPlanPhase, WorkflowPlugin, plan_storage::StoredPlan};
use agena_plugin_host::sdk::{
    PluginError, Result as SdkResult, ToolInvokeOutput,
    host_api::{AskUserOption, AskUserQuestion, AskUserRequest, AskUserResponse},
};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReviewOption {
    Approve,
    ApproveWithAutorunOn,
    ApproveWithAutorunOff,
    KeepPlanning,
    Reject,
    CancelPlan,
    GiveFeedback,
}

impl ReviewOption {
    fn label(self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::ApproveWithAutorunOn => "Approve with autorun on",
            Self::ApproveWithAutorunOff => "Approve with autorun off",
            Self::KeepPlanning => "Keep in planning",
            Self::Reject => "Reject",
            Self::CancelPlan => "Cancel plan",
            Self::GiveFeedback => "Give feedback",
        }
    }

    fn host_option(self, phase: WorkflowPlanPhase) -> AskUserOption {
        let description = match self {
            Self::Approve => format!(
                "Approve the plan and move it to {}.",
                WorkflowPlugin::plan_phase_label(phase)
            ),
            Self::ApproveWithAutorunOn => "Activate the plan and turn autorun on.".into(),
            Self::ApproveWithAutorunOff => "Activate the plan for manual execution.".into(),
            Self::KeepPlanning => "Return to planning so the plan can be edited.".into(),
            Self::Reject => "Decline approval of the requested change.".into(),
            Self::CancelPlan => "Cancel the plan entirely and stop work on it.".into(),
            Self::GiveFeedback => "Send written feedback for the agent to revise the plan.".into(),
        };
        AskUserOption {
            label: self.label().into(),
            description,
            custom: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReviewOutcome {
    Selected(ReviewOption),
    Feedback(String),
    TimedOut(Option<String>),
    Cancelled(Option<String>),
    InvalidSelection,
}

impl ReviewOutcome {
    fn feedback(&self) -> Option<&str> {
        match self {
            Self::Feedback(text) => Some(text),
            Self::TimedOut(text) | Self::Cancelled(text) => text.as_deref(),
            _ => None,
        }
    }

    fn option(&self) -> Option<ReviewOption> {
        match self {
            Self::Selected(option) => Some(*option),
            _ => None,
        }
    }

    fn status(&self) -> &'static str {
        match self {
            Self::Selected(_) => "selected",
            Self::Feedback(_) => "feedback",
            Self::TimedOut(_) => "timed_out",
            Self::Cancelled(_) => "cancelled",
            Self::InvalidSelection => "invalid_selection",
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Selected(option) => option.label(),
            Self::Feedback(_) => "Feedback received",
            Self::TimedOut(_) => "Review timed out",
            Self::Cancelled(_) => "Review dismissed",
            Self::InvalidSelection => "No valid review option was selected",
        }
    }
}

fn reply_text(response: &AskUserResponse) -> Option<String> {
    let reply = response.reply.trim();
    if !reply.is_empty() {
        return Some(reply.to_owned());
    }
    response.answers.get("0").and_then(|answers| {
        if let [text] = answers.as_slice() {
            let text = text.trim();
            return (!text.is_empty()).then(|| text.to_owned());
        }
        None
    })
}

fn dismissal(response: &AskUserResponse) -> Option<ReviewOutcome> {
    if response.timed_out {
        Some(ReviewOutcome::TimedOut(reply_text(response)))
    } else if response.cancelled {
        Some(ReviewOutcome::Cancelled(reply_text(response)))
    } else {
        None
    }
}

fn review_selection(response: &AskUserResponse, offered: &[ReviewOption]) -> ReviewOutcome {
    if let Some(dismissal) = dismissal(response) {
        return dismissal;
    }
    // The host accepts only offered labels for a closed question. Map its
    // structured selection to an ID at that boundary. A free-text reply can
    // never authorize a transition, even when it spells an approval label.
    if response.answers.len() == 1
        && let Some(answers) = response.answers.get("0")
        && let [answer] = answers.as_slice()
        && (response.reply.is_empty() || &response.reply == answer)
        && let Some(id) = offered.iter().find(|id| id.label() == answer)
    {
        return ReviewOutcome::Selected(*id);
    }
    ReviewOutcome::InvalidSelection
}

impl WorkflowPlugin {
    pub(super) async fn review_plan_status_transition(
        &self,
        previous: StoredPlan,
        phase: WorkflowPlanPhase,
        requested_autorun: Option<bool>,
        completion_summary: Option<&str>,
        kind: PlanReviewKind,
    ) -> SdkResult<ToolInvokeOutput> {
        let mut plan = previous.plan.clone();
        if match kind {
            PlanReviewKind::Creation => plan.phase != WorkflowPlanPhase::Planning,
            PlanReviewKind::StatusChange => Self::plan_phase_is_approved(plan.phase),
        } {
            return Err(PluginError::invalid_params(
                "this plan phase does not need review; use plan.phase for progress transitions or plan.set to propose a new plan",
            ));
        }
        Self::validate_plan_phase_change(&plan, phase)?;

        let requested_autorun = requested_autorun.unwrap_or(plan.autorun);
        let mut offered = if phase != WorkflowPlanPhase::Active {
            vec![ReviewOption::Approve]
        } else if plan.steps.is_empty() {
            vec![ReviewOption::ApproveWithAutorunOff]
        } else if requested_autorun {
            vec![
                ReviewOption::ApproveWithAutorunOn,
                ReviewOption::ApproveWithAutorunOff,
            ]
        } else {
            vec![
                ReviewOption::ApproveWithAutorunOff,
                ReviewOption::ApproveWithAutorunOn,
            ]
        };
        offered.extend([
            ReviewOption::KeepPlanning,
            ReviewOption::Reject,
            ReviewOption::CancelPlan,
            ReviewOption::GiveFeedback,
        ]);
        let host = self.host()?;
        let response = host
            .ask_user(AskUserRequest {
                title: match kind {
                    PlanReviewKind::Creation => "Approve New Plan",
                    PlanReviewKind::StatusChange => "Review Plan Status Change",
                }
                .into(),
                kind: "review".into(),
                body_markdown: Self::workflow_plan_markdown(&plan),
                questions: vec![AskUserQuestion {
                    header: "Decision".into(),
                    question: format!(
                        "Should this plan move to {}?",
                        Self::plan_phase_label(phase)
                    ),
                    options: offered
                        .iter()
                        .map(|option| option.host_option(phase))
                        .collect(),
                    multiple: false,
                    allow_custom: false,
                }],
                ..Default::default()
            })
            .await?;

        let mut outcome = review_selection(&response, &offered);
        let selection = outcome.option();
        if selection == Some(ReviewOption::GiveFeedback) {
            let feedback = host
                .ask_user(AskUserRequest {
                    title: "Plan review feedback".into(),
                    kind: "ask_user".into(),
                    questions: vec![AskUserQuestion {
                        header: "Feedback".into(),
                        question: "What should change in the plan?".into(),
                        options: Vec::new(),
                        allow_custom: true,
                        multiple: false,
                    }],
                    ..Default::default()
                })
                .await?;
            outcome = dismissal(&feedback).unwrap_or_else(|| {
                reply_text(&feedback)
                    .map_or(ReviewOutcome::InvalidSelection, ReviewOutcome::Feedback)
            });
        }

        let transition = match outcome.option() {
            Some(ReviewOption::Approve) => Some((phase, requested_autorun)),
            Some(ReviewOption::ApproveWithAutorunOn) => Some((phase, true)),
            Some(ReviewOption::ApproveWithAutorunOff) => Some((phase, false)),
            Some(ReviewOption::KeepPlanning) => Some((WorkflowPlanPhase::Planning, plan.autorun)),
            Some(ReviewOption::CancelPlan) => Some((WorkflowPlanPhase::Cancelled, false)),
            _ => None,
        };
        if let Some((phase, autorun)) = transition {
            let summary = completion_summary.filter(|_| phase == WorkflowPlanPhase::Completed);
            Self::set_plan_phase(&mut plan, phase, summary)?;
            plan.autorun = !plan.steps.is_empty() && autorun;
            self.save_plan_version(&mut plan, Some(&previous)).await?;
        }

        let decision = outcome.label();
        let feedback = outcome.feedback();
        let text = match feedback {
            Some(feedback) => format!("{decision}.\nUser feedback: {feedback}"),
            None => format!("{decision}."),
        };
        let payload = json!({
            "decision": decision,
            "outcome": outcome.status(),
            "option_id": selection,
            "feedback": feedback,
            "phase": plan.phase,
            "revision": plan.revision,
            "reviewed_revision": previous.plan.revision,
            "step": Self::next_actionable_step(&plan).map(|(index, _)| index + 1),
        });
        Ok(ToolInvokeOutput::from_parts(
            "plan review",
            format!("{decision} · {:?}", plan.phase),
            Self::plan_output_text(&text, &plan),
            Some(payload),
            Default::default(),
            Vec::new(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(answer: &str) -> AskUserResponse {
        AskUserResponse {
            reply: answer.to_owned(),
            answers: [("0".into(), vec![answer.to_owned()])].into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_offered_structured_selections_resolve_to_stable_option_ids() {
        let approved = ReviewOption::ApproveWithAutorunOff;
        let offered = [approved, ReviewOption::Reject];
        assert_eq!(
            review_selection(&response(approved.label()), &offered),
            ReviewOutcome::Selected(approved)
        );
        assert_eq!(
            serde_json::to_value(approved).unwrap(),
            "approve_with_autorun_off"
        );
        assert_eq!(
            review_selection(
                &response(ReviewOption::ApproveWithAutorunOn.label()),
                &offered
            ),
            ReviewOutcome::InvalidSelection
        );
        let mut free_text = response(approved.label());
        free_text.answers.clear();
        assert_eq!(
            review_selection(&free_text, &offered),
            ReviewOutcome::InvalidSelection
        );
        let mut unrelated = response(approved.label());
        unrelated
            .answers
            .insert("1".into(), vec!["Extra answer".into()]);
        assert_eq!(
            review_selection(&unrelated, &offered),
            ReviewOutcome::InvalidSelection
        );
    }

    #[test]
    fn timeout_and_cancellation_take_precedence_over_an_approval_answer() {
        let option = ReviewOption::Approve;
        let mut response = response(option.label());
        response.timed_out = true;
        assert_eq!(
            review_selection(&response, &[option]),
            ReviewOutcome::TimedOut(Some(option.label().into()))
        );
        response.timed_out = false;
        response.cancelled = true;
        response.reply = "Please revise the second step.".into();
        assert_eq!(
            review_selection(&response, &[option]),
            ReviewOutcome::Cancelled(Some(response.reply))
        );
    }
}
