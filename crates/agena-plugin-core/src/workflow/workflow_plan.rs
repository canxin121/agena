impl WorkflowPlugin {
    pub(crate) fn new() -> Self {
        Self {
            host: OnceLock::new(),
            config: OnceLock::new(),
        }
    }

    pub(in crate::workflow) fn config(&self) -> SdkResult<&WorkflowPluginConfig> {
        self.config
            .get()
            .ok_or_else(|| PluginError::internal("workflow plugin invoked before init"))
    }

    pub(crate) fn host(&self) -> SdkResult<&dyn HostClient> {
        self.host
            .get()
            .map(Arc::as_ref)
            .ok_or_else(|| PluginError::internal("workflow plugin invoked before init"))
    }

    pub(in crate::workflow) fn pretty_json_text(payload: &serde_json::Value) -> String {
        serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string())
    }

    pub(in crate::workflow) fn session_tool_payload(
        session: HostSession,
    ) -> SdkResult<serde_json::Value> {
        serde_json::to_value(SessionToolResponse { session })
            .map_err(|err| PluginError::internal_error(&err))
    }

    pub(in crate::workflow) fn session_summary(session: &HostSession) -> String {
        let mut parts = vec![format!("Session #{} title: {}", session.id, session.title)];
        if let Some(parent_id) = session.parent_id {
            parts.push(format!("parent #{parent_id}"));
        }
        if session.root_id != session.id {
            parts.push(format!("root #{}", session.root_id));
        }
        if session.is_subagent {
            parts.push("subagent".to_string());
        }
        parts.join(" | ")
    }

    pub(crate) async fn invoke_get_session(&self) -> SdkResult<ToolInvokeOutput> {
        let response = self
            .host()?
            .get_session(HostGetSessionRequest::default())
            .await?;
        let payload = Self::session_tool_payload(response.session.clone())?;
        Ok(ToolInvokeOutput::from_parts(
            "session",
            format!(
                "Session #{} · {}",
                response.session.id, response.session.title
            ),
            format!(
                "{}\n\n{}",
                Self::session_summary(&response.session),
                Self::pretty_json_text(&payload)
            ),
            Some(payload),
            std::collections::BTreeMap::new(),
            Vec::new(),
        ))
    }

    pub(crate) async fn invoke_rename_session(
        &self,
        input: &SessionRenameToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let response = self
            .host()?
            .rename_session(HostRenameSessionRequest {
                session_id: None,
                title: input.title.clone(),
            })
            .await?;
        let payload = Self::session_tool_payload(response.session.clone())?;
        Ok(ToolInvokeOutput::from_parts(
            "session",
            format!(
                "Renamed #{} · {}",
                response.session.id, response.session.title
            ),
            format!(
                "Renamed session #{} to {}.\n\n{}",
                response.session.id,
                response.session.title,
                Self::pretty_json_text(&payload)
            ),
            Some(payload),
            std::collections::BTreeMap::new(),
            Vec::new(),
        ))
    }

    pub(super) async fn sync_plan_display(
        &self,
        session_id: i64,
        plan: Option<&WorkflowPlan>,
    ) -> SdkResult<()> {
        let host = self.host()?;
        // The plan contribution is qualified by the contributing session so
        // the UI never renders one session's plan while another session is
        // active.
        let contribution_id = format!("{PLAN_DISPLAY_CONTRIBUTION_ID}:{session_id}");
        match plan {
            Some(plan) => {
                host.display_contribute(HostDisplayContributeRequest {
                    contribution: PluginDisplayContribution {
                        id: contribution_id,
                        kind: ContributionKind::StatusLineText,
                        priority: 120,
                        content: PluginDisplayContent::Text {
                            text: Self::plan_display_content(plan),
                        },
                    },
                })
                .await?;
            }
            None => {
                let _ = host
                    .display_remove(HostDisplayRemoveRequest { contribution_id })
                    .await?;
            }
        }
        Ok(())
    }

    pub(in crate::workflow) fn validate_plan_objective(value: &str) -> SdkResult<String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(PluginError::invalid_params(
                "plan objective must not be empty",
            ));
        }
        Ok(trimmed.to_string())
    }

    pub(in crate::workflow) fn default_plan_title(objective: &str) -> String {
        let line = objective
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or(objective);
        let title = line.trim();
        if title.chars().count() <= 80 {
            return title.to_string();
        }
        title.chars().take(80).collect()
    }

    pub(in crate::workflow) fn normalize_plan_steps(
        inputs: &[WorkflowPlanStepInput],
    ) -> SdkResult<Vec<WorkflowPlanStep>> {
        let mut steps = Vec::with_capacity(inputs.len());
        for (step_index, step) in inputs.iter().enumerate() {
            let title = step.title.trim();
            let description = step.description.trim();
            let resolved_title = if !title.is_empty() {
                title
            } else if !description.is_empty() {
                description
            } else {
                return Err(PluginError::invalid_params(format!(
                    "plan step {} requires a non-empty title",
                    step_index + 1
                )));
            };
            let checkpoints = step
                .checkpoints
                .iter()
                .enumerate()
                .map(|(checkpoint_index, checkpoint)| {
                    let text = checkpoint.text.trim();
                    if text.is_empty() {
                        return Err(PluginError::invalid_params(format!(
                            "plan check {}.{} requires non-empty text",
                            step_index + 1,
                            checkpoint_index + 1
                        )));
                    }
                    Ok(WorkflowPlanCheckpoint {
                        text: text.to_string(),
                        status: checkpoint.status.unwrap_or_default(),
                    })
                })
                .collect::<SdkResult<Vec<_>>>()?;
            steps.push(WorkflowPlanStep {
                title: resolved_title.to_string(),
                description: description.to_string(),
                executor: step.executor,
                status: step.status.unwrap_or_default(),
                note: step.note.clone().unwrap_or_default().trim().to_string(),
                checkpoints,
            });
        }
        Ok(steps)
    }

    pub(in crate::workflow) fn build_plan(
        &self,
        objective: &str,
        title: Option<&str>,
        document_markdown: Option<&str>,
        steps: &[WorkflowPlanStepInput],
        autorun: Option<bool>,
        previous: Option<&WorkflowPlan>,
    ) -> SdkResult<WorkflowPlan> {
        let objective = Self::validate_plan_objective(objective)?;
        let title = title
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| Self::default_plan_title(&objective));
        let autorun = match autorun {
            Some(value) => value,
            None => previous
                .map(|plan| plan.autorun)
                .unwrap_or(self.config()?.plan.default_autorun),
        };
        Ok(WorkflowPlan {
            plan_id: uuid::Uuid::new_v4().to_string(),
            revision: String::new(),
            display_warning: None,
            title,
            objective,
            phase: WorkflowPlanPhase::Planning,
            autorun: !steps.is_empty() && autorun,
            document_markdown: document_markdown
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_default(),
            steps: Self::normalize_plan_steps(steps)?,
        })
    }

    pub(in crate::workflow) fn plan_phase_label(phase: WorkflowPlanPhase) -> &'static str {
        match phase {
            WorkflowPlanPhase::Planning => "planning",
            WorkflowPlanPhase::Active => "active",
            WorkflowPlanPhase::Blocked => "blocked",
            WorkflowPlanPhase::Completed => "completed",
            WorkflowPlanPhase::Cancelled => "cancelled",
        }
    }

    pub(in crate::workflow) fn plan_step_status_label(
        status: WorkflowPlanStepStatus,
    ) -> &'static str {
        match status {
            WorkflowPlanStepStatus::Pending => "pending",
            WorkflowPlanStepStatus::InProgress => "in_progress",
            WorkflowPlanStepStatus::Blocked => "blocked",
            WorkflowPlanStepStatus::Completed => "completed",
            WorkflowPlanStepStatus::Skipped => "skipped",
        }
    }

    pub(in crate::workflow) fn step_status_marker(status: WorkflowPlanStepStatus) -> &'static str {
        match status {
            WorkflowPlanStepStatus::Pending => "[ ]",
            WorkflowPlanStepStatus::InProgress => "[>]",
            WorkflowPlanStepStatus::Blocked => "[!]",
            WorkflowPlanStepStatus::Completed => "[x]",
            WorkflowPlanStepStatus::Skipped => "[-]",
        }
    }

    pub(in crate::workflow) fn step_status_is_terminal(status: WorkflowPlanStepStatus) -> bool {
        matches!(
            status,
            WorkflowPlanStepStatus::Completed | WorkflowPlanStepStatus::Skipped
        )
    }

    /// Resolve a 1-based `step` index to a 0-based index, validating the range.
    pub(in crate::workflow) fn resolve_step_index(
        plan: &WorkflowPlan,
        step: usize,
    ) -> SdkResult<usize> {
        if step == 0 {
            return Err(PluginError::invalid_params(
                "plan step indices are 1-based; `step` must be at least 1".to_string(),
            ));
        }
        let index = step - 1;
        if index >= plan.steps.len() {
            return Err(PluginError::invalid_params(format!(
                "unknown plan step {step}; this plan has {} step(s)",
                plan.steps.len()
            )));
        }
        Ok(index)
    }

    /// Resolve a 1-based `check` index within a step to a 0-based index,
    /// validating the range.
    pub(in crate::workflow) fn resolve_check_index(
        step: &WorkflowPlanStep,
        check: usize,
    ) -> SdkResult<usize> {
        if check == 0 {
            return Err(PluginError::invalid_params(
                "plan check indices are 1-based; `check` must be at least 1".to_string(),
            ));
        }
        let index = check - 1;
        if index >= step.checkpoints.len() {
            return Err(PluginError::invalid_params(format!(
                "unknown check {check}; this step has {} check(s)",
                step.checkpoints.len()
            )));
        }
        Ok(index)
    }

    pub(in crate::workflow) fn step_listing(plan: &WorkflowPlan) -> String {
        plan.steps
            .iter()
            .enumerate()
            .map(|(index, step)| format!("{}: '{}'", index + 1, step.title))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(in crate::workflow) fn check_listing(step: &WorkflowPlanStep) -> String {
        step.checkpoints
            .iter()
            .enumerate()
            .map(|(index, checkpoint)| format!("{}: '{}'", index + 1, checkpoint.text))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(in crate::workflow) fn plan_progress_counts(
        plan: &WorkflowPlan,
    ) -> (usize, usize, usize, usize) {
        let total_steps = plan.steps.len();
        let completed_steps = plan
            .steps
            .iter()
            .filter(|step| Self::step_status_is_terminal(step.status))
            .count();
        let total_checkpoints = plan
            .steps
            .iter()
            .map(|step| step.checkpoints.len())
            .sum::<usize>();
        let completed_checkpoints = plan
            .steps
            .iter()
            .flat_map(|step| step.checkpoints.iter())
            .filter(|checkpoint| Self::step_status_is_terminal(checkpoint.status))
            .count();
        (
            completed_steps,
            total_steps,
            completed_checkpoints,
            total_checkpoints,
        )
    }

    pub(in crate::workflow) fn workflow_plan_markdown(plan: &WorkflowPlan) -> String {
        let document_markdown = plan.document_markdown.trim();
        let mut sections = Vec::new();

        if document_markdown.is_empty() {
            sections.push(format!("# {}", plan.title));
            if plan.objective.trim() != plan.title.trim() {
                sections.push(String::new());
                sections.push(plan.objective.trim().to_string());
            }
        } else {
            sections.push(document_markdown.to_string());
        }

        let metadata = format!("Autorun: {}", if plan.autorun { "on" } else { "off" });
        sections.push(String::new());
        sections.push(format!("_{metadata}_"));

        if !plan.steps.is_empty() {
            sections.push(String::new());
            sections.push("## Steps".to_string());
            for (index, step) in plan.steps.iter().enumerate() {
                sections.push(format!(
                    "{}. {} {} ({})",
                    index + 1,
                    Self::step_status_marker(step.status),
                    step.title,
                    match step.executor {
                        WorkflowPlanExecutor::Ai => "ai",
                        WorkflowPlanExecutor::Human => "human",
                    }
                ));
                if !step.description.trim().is_empty()
                    && step.description.trim() != step.title.trim()
                {
                    sections.push(format!("   - Details: {}", step.description.trim()));
                }
                for checkpoint in &step.checkpoints {
                    sections.push(format!(
                        "   - {} {}",
                        Self::step_status_marker(checkpoint.status),
                        checkpoint.text
                    ));
                }
                if !step.note.trim().is_empty() {
                    sections.push(format!("   - Note: {}", step.note.trim()));
                }
            }
        }
        sections.join("\n")
    }

    pub(in crate::workflow) fn plan_display_content(plan: &WorkflowPlan) -> String {
        let (completed_steps, total_steps, _, _) = Self::plan_progress_counts(plan);
        let mut parts = vec![Self::plan_phase_symbol(plan.phase).to_string()];
        if total_steps > 0 {
            parts.push(format!("{completed_steps}/{total_steps}"));
        }
        if plan.autorun {
            parts.push("↻".to_string());
        }
        parts.join(" ")
    }

    pub(in crate::workflow) fn plan_phase_symbol(phase: WorkflowPlanPhase) -> &'static str {
        match phase {
            WorkflowPlanPhase::Planning => "⏳",
            WorkflowPlanPhase::Active => "▶",
            WorkflowPlanPhase::Blocked => "⚠",
            WorkflowPlanPhase::Completed => "✓",
            WorkflowPlanPhase::Cancelled => "✕",
        }
    }

    pub(in crate::workflow) fn next_actionable_step(
        plan: &WorkflowPlan,
    ) -> Option<(usize, &WorkflowPlanStep)> {
        if matches!(
            plan.phase,
            WorkflowPlanPhase::Completed | WorkflowPlanPhase::Cancelled
        ) {
            return None;
        }
        plan.steps
            .iter()
            .enumerate()
            .find(|(_, step)| !Self::step_status_is_terminal(step.status))
    }

    pub(in crate::workflow) fn step_goal(step: &WorkflowPlanStep) -> &str {
        let description = step.description.trim();
        if !description.is_empty() {
            description
        } else {
            step.title.trim()
        }
    }

    pub(in crate::workflow) fn plan_summary_text(plan: &WorkflowPlan) -> String {
        let (completed_steps, total_steps, _, _) = Self::plan_progress_counts(plan);
        let mut parts = vec![format!("phase {}", Self::plan_phase_label(plan.phase))];
        if total_steps > 0 {
            parts.push(format!("steps {completed_steps}/{total_steps}"));
        }
        parts.push(format!(
            "autorun {}",
            if plan.autorun { "on" } else { "off" }
        ));
        parts.join(" | ")
    }

    pub(in crate::workflow) fn plan_output_text(prefix: &str, plan: &WorkflowPlan) -> String {
        format!(
            "{prefix}\nRevision: {}\n{}{}",
            plan.revision,
            Self::plan_summary_text(plan),
            plan.display_warning
                .as_ref()
                .map(|warning| format!("\nWarning: {warning}"))
                .unwrap_or_default()
        )
    }

    pub(in crate::workflow) fn plan_current_text(plan: &WorkflowPlan) -> String {
        match Self::next_actionable_step(plan) {
            Some((index, step)) => format!(
                "Current step {}: '{}'.\nGoal: {}\nStatus: {}.",
                index + 1,
                step.title,
                Self::step_goal(step),
                Self::plan_step_status_label(step.status)
            ),
            None => "The active plan has no current actionable step.".to_string(),
        }
    }

    pub(in crate::workflow) fn plan_get_text(plan: &WorkflowPlan, view: PlanGetView) -> String {
        let text = match view {
            PlanGetView::Current => Self::plan_current_text(plan),
            PlanGetView::Summary => Self::plan_summary_text(plan),
            PlanGetView::Full => Self::workflow_plan_markdown(plan),
        };
        format!("Revision: {}\n{text}", plan.revision)
    }

    fn compact_plan(plan: &WorkflowPlan) -> serde_json::Value {
        let (done, total, checked, checks) = Self::plan_progress_counts(plan);
        let mut projection = serde_json::json!({
            "plan_id": plan.plan_id,
            "title": plan.title,
            "objective": plan.objective,
            "revision": plan.revision,
            "phase": plan.phase,
            "autorun": plan.autorun,
            "has_document_markdown": !plan.document_markdown.is_empty(),
            "progress": { "completed_steps": done, "total_steps": total, "completed_checks": checked, "total_checks": checks },
        });
        if let Some(warning) = &plan.display_warning {
            projection["display_warning"] = serde_json::json!(warning);
        }
        projection
    }

    pub(super) fn plan_payload(plan: &WorkflowPlan) -> serde_json::Value {
        let mut projection = Self::compact_plan(plan);
        // Existing write receipts expose structured check status under plan.steps.
        projection["steps"] = serde_json::json!(plan.steps);
        serde_json::json!({
            "plan": projection,
            "step": Self::next_actionable_step(plan).map(|(index, _)| index + 1),
        })
    }

    pub(super) fn plan_get_payload(plan: &WorkflowPlan, view: PlanGetView) -> serde_json::Value {
        use serde_json::{Value, json};

        let projection = if view == PlanGetView::Full {
            json!(plan)
        } else {
            Self::compact_plan(plan)
        };
        let mut payload = json!({
            "plan": projection,
            "view": view,
            "step": Value::Null,
            "current_step": Value::Null,
            "current_step_goal": Value::Null,
        });
        if let Some((index, step)) = Self::next_actionable_step(plan) {
            // The editable step uses the same 1-based numbering as plan.edit.
            payload["step"] = json!(index + 1);
            payload["current_step_index"] = json!(index);
            payload["current_step_goal"] = json!(Self::step_goal(step));
            payload["current_step"] = if view == PlanGetView::Summary {
                json!({"title": step.title, "status": step.status, "executor": step.executor})
            } else {
                json!(step)
            };
        }
        payload
    }

    pub(in crate::workflow) fn cascade_terminal_step_status(
        step: &mut WorkflowPlanStep,
        status: WorkflowPlanStepStatus,
    ) {
        if !matches!(
            status,
            WorkflowPlanStepStatus::Completed | WorkflowPlanStepStatus::Skipped
        ) {
            return;
        }
        for checkpoint in &mut step.checkpoints {
            if !Self::step_status_is_terminal(checkpoint.status) {
                checkpoint.status = status;
            }
        }
    }

    pub(in crate::workflow) fn reconcile_step_status_from_checkpoints(step: &mut WorkflowPlanStep) {
        if step.checkpoints.is_empty() {
            return;
        }
        let all_terminal = step
            .checkpoints
            .iter()
            .all(|checkpoint| Self::step_status_is_terminal(checkpoint.status));
        if all_terminal {
            if step
                .checkpoints
                .iter()
                .all(|checkpoint| checkpoint.status == WorkflowPlanStepStatus::Skipped)
            {
                step.status = WorkflowPlanStepStatus::Skipped;
            } else {
                step.status = WorkflowPlanStepStatus::Completed;
            }
            return;
        }
        if matches!(
            step.status,
            WorkflowPlanStepStatus::Completed | WorkflowPlanStepStatus::Skipped
        ) {
            step.status = if step
                .checkpoints
                .iter()
                .any(|checkpoint| checkpoint.status == WorkflowPlanStepStatus::Blocked)
            {
                WorkflowPlanStepStatus::Blocked
            } else if step.checkpoints.iter().any(|checkpoint| {
                matches!(
                    checkpoint.status,
                    WorkflowPlanStepStatus::InProgress | WorkflowPlanStepStatus::Completed
                )
            }) {
                WorkflowPlanStepStatus::InProgress
            } else {
                WorkflowPlanStepStatus::Pending
            };
        }
    }

    pub(in crate::workflow) fn plan_completion_blocker(plan: &WorkflowPlan) -> Option<String> {
        for (step_index, step) in plan.steps.iter().enumerate() {
            if !Self::step_status_is_terminal(step.status) {
                return Some(format!(
                    "step {} ('{}') is still {}",
                    step_index + 1,
                    step.title,
                    Self::plan_step_status_label(step.status)
                ));
            }
            for (checkpoint_index, checkpoint) in step.checkpoints.iter().enumerate() {
                if !Self::step_status_is_terminal(checkpoint.status) {
                    return Some(format!(
                        "check {}.{} ('{}') is still {}",
                        step_index + 1,
                        checkpoint_index + 1,
                        checkpoint.text,
                        Self::plan_step_status_label(checkpoint.status)
                    ));
                }
            }
        }
        None
    }

    pub(in crate::workflow) fn ensure_plan_ready_for_completion(
        plan: &WorkflowPlan,
    ) -> SdkResult<()> {
        if let Some(blocker) = Self::plan_completion_blocker(plan) {
            return Err(PluginError::invalid_params(format!(
                "cannot complete the plan: {blocker}; mark the step or check completed or skipped with plan.edit, then retry"
            )));
        }
        Ok(())
    }

    pub(in crate::workflow) fn append_completion_summary(
        plan: &mut WorkflowPlan,
        summary: Option<&str>,
    ) {
        let Some(summary) = summary.map(str::trim).filter(|value| !value.is_empty()) else {
            return;
        };
        let summary_section = format!("## Completion Summary\n\n{summary}");
        if plan.document_markdown.trim().is_empty() {
            plan.document_markdown = summary_section;
            return;
        }
        if plan.document_markdown.contains(summary_section.as_str()) {
            return;
        }
        plan.document_markdown = format!("{}\n\n{summary_section}", plan.document_markdown.trim());
    }

    /// Validate a `plan.edit` input and classify it as a step or check update.
    /// This tool never touches the plan phase and never requests approval.
    pub(in crate::workflow) fn validate_plan_edit_input(
        input: &PlanEditInput,
    ) -> SdkResult<PlanEditTarget> {
        let step = input.step;
        let check = input.check;

        let Some(step) = step else {
            if check.is_some() {
                return Err(PluginError::invalid_params(
                    "plan.edit check updates require `step`".to_string(),
                ));
            }
            return Err(PluginError::invalid_params(
                "plan.edit requires `step` to address a step or check".to_string(),
            ));
        };

        if let Some(check) = check {
            if input.status.is_none() {
                return Err(PluginError::invalid_params(
                    "plan.edit check updates require `status`".to_string(),
                ));
            }
            if input.note.is_some() {
                return Err(PluginError::invalid_params(
                    "plan.edit check updates do not support `note`".to_string(),
                ));
            }
            return Ok(PlanEditTarget::Check {
                step_index: step,
                check_index: check,
            });
        }

        if input.status.is_none() && input.note.is_none() {
            return Err(PluginError::invalid_params(
                "plan.edit step updates require at least one of `status` or `note`".to_string(),
            ));
        }

        Ok(PlanEditTarget::Step(step))
    }

    /// Validate a `plan.phase` input. At least one of `phase` or `autorun` must
    /// be present; `summary` is only meaningful with `phase: completed`.
    pub(in crate::workflow) fn validate_plan_phase_input(input: &PlanPhaseInput) -> SdkResult<()> {
        if input.phase.is_none() && input.autorun.is_none() {
            return Err(PluginError::invalid_params(
                "plan.phase requires `phase` or `autorun`".to_string(),
            ));
        }
        if input.summary.is_some() && input.phase != Some(WorkflowPlanPhase::Completed) {
            return Err(PluginError::invalid_params(
                "plan.phase summary is only valid when phase is `completed`".to_string(),
            ));
        }
        Ok(())
    }

    pub(in crate::workflow) fn plan_phase_requires_approval(phase: WorkflowPlanPhase) -> bool {
        matches!(
            phase,
            WorkflowPlanPhase::Active | WorkflowPlanPhase::Blocked | WorkflowPlanPhase::Completed
        )
    }

    pub(in crate::workflow) fn plan_phase_is_approved(phase: WorkflowPlanPhase) -> bool {
        matches!(
            phase,
            WorkflowPlanPhase::Active | WorkflowPlanPhase::Blocked | WorkflowPlanPhase::Completed
        )
    }

    pub(in crate::workflow) fn mark_plan_completed(
        plan: &mut WorkflowPlan,
        summary: Option<&str>,
    ) -> SdkResult<()> {
        Self::ensure_plan_ready_for_completion(plan)?;
        plan.phase = WorkflowPlanPhase::Completed;
        Self::append_completion_summary(plan, summary);
        Ok(())
    }

    pub(in crate::workflow) fn validate_plan_phase_change(
        plan: &WorkflowPlan,
        phase: WorkflowPlanPhase,
    ) -> SdkResult<()> {
        match phase {
            WorkflowPlanPhase::Completed => Self::ensure_plan_ready_for_completion(plan),
            WorkflowPlanPhase::Active | WorkflowPlanPhase::Blocked => {
                if !plan.steps.is_empty() && Self::plan_completion_blocker(plan).is_none() {
                    return Err(PluginError::invalid_params(format!(
                        "cannot move the plan to {}: every step and check is already complete. Reopen one with plan.edit, or move the plan to completed instead.",
                        Self::plan_phase_label(phase)
                    )));
                }
                Ok(())
            }
            WorkflowPlanPhase::Planning | WorkflowPlanPhase::Cancelled => Ok(()),
        }
    }

    pub(in crate::workflow) fn set_plan_phase(
        plan: &mut WorkflowPlan,
        phase: WorkflowPlanPhase,
        completion_summary: Option<&str>,
    ) -> SdkResult<()> {
        Self::validate_plan_phase_change(plan, phase)?;
        if phase == WorkflowPlanPhase::Completed {
            return Self::mark_plan_completed(plan, completion_summary);
        }
        plan.phase = phase;
        if plan.steps.is_empty() {
            plan.autorun = false;
        }
        Ok(())
    }
}

use super::{
    Arc, ContributionKind, HostClient, HostDisplayContributeRequest, HostDisplayRemoveRequest,
    HostGetSessionRequest, HostRenameSessionRequest, HostSession, OnceLock,
    PLAN_DISPLAY_CONTRIBUTION_ID, PlanEditInput, PlanEditTarget, PlanGetView, PlanPhaseInput,
    PluginDisplayContent, PluginDisplayContribution, PluginError, SdkResult,
    SessionRenameToolInput, SessionToolResponse, ToolInvokeOutput, WorkflowPlan,
    WorkflowPlanCheckpoint, WorkflowPlanExecutor, WorkflowPlanPhase, WorkflowPlanStep,
    WorkflowPlanStepInput, WorkflowPlanStepStatus, WorkflowPlugin, WorkflowPluginConfig,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projections_use_editable_step_numbers_and_reserve_markdown_for_full() {
        let plan: WorkflowPlan = serde_json::from_value(json!({
            "document_markdown": "Full plan",
            "steps": [
                {"title": "First", "description": "", "status": "completed", "executor": "ai"},
                {"title": "Second", "description": "Do this", "status": "pending", "executor": "ai"}
            ]
        }))
        .unwrap();
        let current = WorkflowPlugin::plan_get_payload(&plan, PlanGetView::Current);
        let summary = WorkflowPlugin::plan_get_payload(&plan, PlanGetView::Summary);
        let full = WorkflowPlugin::plan_get_payload(&plan, PlanGetView::Full);
        let write = WorkflowPlugin::plan_payload(&plan);
        assert_eq!(current["current_step_index"], 1);
        assert_eq!(current["current_step_goal"], "Do this");
        for payload in [&current, &summary, &write] {
            assert_eq!(payload["step"], 2);
            assert!(payload["plan"].get("document_markdown").is_none());
        }
        assert!(current["plan"].get("steps").is_none());
        assert!(summary["plan"].get("steps").is_none());
        assert_eq!(full["plan"]["document_markdown"], "Full plan");
        assert_eq!(write["plan"]["steps"][0]["status"], "completed");
    }

    #[test]
    fn document_only_plan_can_be_activated_manually() {
        let mut plan = WorkflowPlan {
            phase: WorkflowPlanPhase::Planning,
            document_markdown: "Manual plan".into(),
            autorun: true,
            ..Default::default()
        };
        WorkflowPlugin::set_plan_phase(&mut plan, WorkflowPlanPhase::Active, None).unwrap();
        assert_eq!(plan.phase, WorkflowPlanPhase::Active);
        assert!(!plan.autorun);
    }
}
