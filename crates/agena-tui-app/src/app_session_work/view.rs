use super::*;
use agena_tui_components::{FramedSurfaceSpec, SurfaceMode, render_framed_surface};

impl App {
    /// Number of workspace files this session recorded edits for, when the
    /// summary has loaded and is non-empty.
    pub(crate) fn session_work_file_count(&self) -> Option<usize> {
        if !self.session_work_has_files() {
            return None;
        }
        let id = self.transcript.session_id?;
        let files = self.session_work.get(&id)?.files.as_ref()?;
        Some(files.total_files)
    }

    /// Open the full-screen session work surface on `tab`.
    pub(crate) fn open_session_work_panel(&mut self, tab: Tab) {
        let Some(id) = self.current_or_selected_session_id() else {
            self.flash_warning(self.i18n.text("flash-session-work-requires-session"));
            return;
        };
        if self.transcript.session_id != Some(id) {
            let title = self.current_or_selected_session_title().unwrap_or_default();
            self.open_session(id, title);
        }
        let state = self.session_work.entry(id).or_default();
        state.tab = tab;
        state.selected = 0;
        state.select_detail(None);
        state.detail_at = None;
        state.file_at = None;
        state.schedules_at = None;
        state.team_at = None;
        self.route_stack.clear();
        self.current_route = Route::SessionWork(id);
        self.focus = Focus::Transcript;
        self.heal_session_work();
    }

    pub(crate) fn close_session_work_panel(&mut self) {
        if let Some(id) = self.transcript.session_id
            && let Some(state) = self.session_work.get_mut(&id)
        {
            state.cancel_detail();
        }
        self.current_route = Route::Main;
        self.focus = Focus::Composer;
    }

    pub(crate) fn render_session_work_panel(&mut self, frame: &mut Frame, area: Rect) {
        let surface = render_framed_surface(
            frame,
            area,
            SurfaceMode::Route,
            &FramedSurfaceSpec {
                title: self.i18n.text("session-work-title").into(),
                target_width: area.width,
                target_height: area.height,
            },
        );
        let area = surface.inner;
        if area.is_empty() {
            return;
        }
        let Some(id) = self.transcript.session_id else {
            return;
        };
        let retry = self
            .transcript
            .execution
            .as_ref()
            .and_then(|e| e.execution.provider_retry.clone());
        let has_files = self.session_work_has_files();
        let state = self.session_work.entry(id).or_default();
        let schedules_label = self.i18n.text("session-work-schedules");
        let team_label = match state.team.as_ref() {
            Some(team) if team.task_counts.total > 0 => format!(
                "{} {}/{}",
                self.i18n.text("session-work-team"),
                team.task_counts.completed,
                team.task_counts.total
            ),
            Some(team) => format!(
                "{} {}",
                self.i18n.text("session-work-team"),
                team.members.len()
            ),
            None => self.i18n.text("session-work-team"),
        };
        let files_label = match state.files.as_ref() {
            Some(files) => format!(
                "{} {}",
                self.i18n.text("session-work-files"),
                files.total_files
            ),
            None if state.file_task.is_some() => self.i18n.text("session-work-loading"),
            None => self.i18n.text("session-work-files"),
        };
        let status_label = retry.as_ref().map(|retry| {
            format!(
                "↻ {} · {}s",
                retry.attempt,
                ((retry.next_at_ms - chrono::Utc::now().timestamp_millis()).max(0) + 999) / 1000
            )
        });
        let back = self.i18n.text("session-work-back");
        let header = Rect { height: 1, ..area };
        frame.render_widget(Paragraph::new("").style(theme::status_chip_style()), header);
        let mut header_buttons = vec![(back.as_str(), PointerAction::Named("work-leave"))];
        header_buttons.push((&schedules_label, PointerAction::Named("work-schedules")));
        if state.team.is_some() || state.tab == Tab::Team {
            header_buttons.push((&team_label, PointerAction::Named("work-team")));
        }
        if has_files {
            header_buttons.push((&files_label, PointerAction::Named("work-files")));
        }
        if let Some(label) = &status_label {
            header_buttons.push((label, PointerAction::Named("work-status")));
        }
        pointer::render_buttons(frame, header, &header_buttons);
        let mut title = self.i18n.text(match state.tab {
            Tab::Schedules => "session-work-schedules",
            Tab::Team => "session-work-team",
            Tab::Files => "session-work-workspace",
            Tab::Status => "session-work-status",
        });
        if state.tab == Tab::Team
            && let Some(team) = state.team.as_ref()
        {
            title.push_str(&format!(
                " · {} ({})",
                crate::sanitize_terminal_text(&team.name),
                if team.active { "active" } else { "disbanded" }
            ));
        }
        if state.tab == Tab::Files && state.files.as_ref().is_some_and(|f| f.recording_incomplete) {
            title.push_str(" · ");
            title.push_str(&self.i18n.text("session-work-recording-incomplete"));
        }
        let refresh = self.i18n.text("plan-viewer-refresh");
        let switch = self.i18n.text("session-work-switch");
        let mut actions: Vec<(&str, PointerAction)> = Vec::new();
        if state.detail.is_some() {
            actions.insert(0, (&back, PointerAction::Named("work-back")));
        }
        let schedule = match &state.detail {
            Some(Detail::Schedule(id)) => state.schedules.iter().find(|job| &job.id == id),
            _ => None,
        };
        let pause = self.i18n.text("session-work-pause");
        let resume = self.i18n.text("session-work-resume");
        let delete = self.i18n.text("session-work-delete");
        let team_worktree = self.i18n.text("session-work-team-worktree");
        let team_apply = self.i18n.text("session-work-team-apply");
        let team_discard = self.i18n.text("session-work-team-discard");
        let team_stop = self.i18n.text("session-work-team-stop");
        let team_disband = self.i18n.text("session-work-team-disband");
        if state.schedule_request == 0
            && let Some(job) = schedule
        {
            if !job.completed {
                actions.push((
                    if job.paused { &resume } else { &pause },
                    PointerAction::Named("work-schedule-toggle"),
                ));
            }
            actions.push((&delete, PointerAction::Named("work-schedule-delete")));
        }
        if state.tab == Tab::Team
            && state.team_request == 0
            && let Some(team) = state.team.as_ref()
            && team.lead_session_id == id
        {
            if matches!(state.detail, Some(Detail::TeamWorktree(_))) {
                actions.push((&team_apply, PointerAction::Named("work-team-apply")));
                actions.push((&team_discard, PointerAction::Named("work-team-discard")));
            } else {
                if let Some(member) = team.members.get(state.selected) {
                    if !member.is_lead && member.worktree_path.is_some() {
                        actions.push((&team_worktree, PointerAction::Named("work-team-worktree")));
                    }
                    if team.active && !member.is_lead && member.status == "running" {
                        actions.push((&team_stop, PointerAction::Named("work-schedule-toggle")));
                    }
                }
                if team.active {
                    actions.push((&team_disband, PointerAction::Named("work-schedule-delete")));
                }
            }
        }
        actions.push((&switch, PointerAction::Named("work-next-tab")));
        actions.push((&refresh, PointerAction::Named("work-refresh")));
        pointer::render_buttons(
            frame,
            Rect::new(area.x, area.y + 1, area.width, 1),
            &actions,
        );
        let body = Rect::new(
            area.x + 1,
            area.y + 2,
            area.width.saturating_sub(2),
            area.height.saturating_sub(3),
        );
        pointer::register(
            body,
            Some(PointerAction::Named("work-focus")),
            Some((
                PointerAction::Named("work-up"),
                PointerAction::Named("work-down"),
            )),
        );
        let error = match state.tab {
            Tab::Schedules => state.schedule_error.as_ref(),
            Tab::Team => state.detail_error.as_ref().or(state.team_error.as_ref()),
            Tab::Files => state.detail_error.as_ref().or(state.file_error.as_ref()),
            Tab::Status => None,
        };
        let text = if let Some(error) = error {
            Some(error.clone())
        } else if let Some(job) = schedule {
            let mut text = format!("{}\n{}", schedule_summary(job, &self.i18n), job.prompt);
            if let Some(run) = &job.last_run
                && let Some(failure) = &run.failure
            {
                text.push_str(&format!("\n{}", failure.user.fallback));
            }
            Some(text)
        } else if matches!(
            state.detail,
            Some(Detail::File(_) | Detail::TeamWorktree(_))
        ) {
            Some(state.diff.clone())
        } else if state.tab == Tab::Status {
            Some(retry.map(|r| r.message).unwrap_or_default())
        } else {
            None
        };
        if let Some(text) = text {
            let key = (text.clone(), body.width, theme::accent_color());
            if state.render_key.as_ref() != Some(&key) {
                state.rendered = if matches!(
                    state.detail,
                    Some(Detail::File(..) | Detail::TeamWorktree(..))
                ) && error.is_none()
                    && !text.is_empty()
                {
                    agena_tui_transcript::render_diff_document(&text, body.width)
                        .into_iter()
                        .map(|l| l.rich_line.unwrap_or_else(|| Line::styled(l.text, l.style)))
                        .collect()
                } else {
                    crate::sanitize_terminal_text(&text)
                        .lines()
                        .map(|l| Line::from(l.to_owned()))
                        .collect()
                };
                if state.rendered.is_empty() {
                    state.rendered.push(Line::from(self.i18n.text(
                        if state.detail_task.is_some() {
                            "plan-viewer-loading"
                        } else {
                            "session-work-empty"
                        },
                    )));
                }
                state.render_key = Some(key);
            }
            let paragraph = Paragraph::new(state.rendered.clone()).wrap(Wrap { trim: false });
            state.max_scroll = paragraph
                .line_count(body.width)
                .saturating_sub(body.height as usize)
                .min(u16::MAX as usize) as u16;
            state.scroll = state.scroll.min(state.max_scroll);
            frame.render_widget(paragraph.scroll((state.scroll, 0)), body);
        } else {
            let rows: Vec<String> = if state.tab == Tab::Schedules {
                state
                    .schedules
                    .iter()
                    .map(|job| {
                        let prompt = crate::sanitize_terminal_text(&job.prompt);
                        format!(
                            "{} · {}",
                            schedule_summary(job, &self.i18n),
                            prompt.lines().next().unwrap_or_default()
                        )
                    })
                    .collect()
            } else if state.tab == Tab::Team {
                team_rows(state.team.as_ref())
            } else {
                state
                    .files
                    .as_ref()
                    .map(|page| {
                        page.files
                            .iter()
                            .map(|file| {
                                format!(
                                    "{}× {}",
                                    file.operation_count,
                                    crate::sanitize_terminal_text(&file.path)
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            state.selected = state.selected.min(rows.len().saturating_sub(1));
            let start = state
                .selected
                .saturating_sub(body.height.saturating_sub(1) as usize);
            if rows.is_empty() {
                frame.render_widget(
                    Paragraph::new(self.i18n.text(
                        if state.file_task.is_some()
                            || state.schedule_request != 0
                            || state.team_request != 0
                        {
                            "plan-viewer-loading"
                        } else if state.tab == Tab::Team {
                            "session-work-team-empty"
                        } else {
                            "session-work-empty"
                        },
                    ))
                    .style(theme::muted_style()),
                    body,
                );
            }
            for (line, (index, row)) in rows
                .iter()
                .enumerate()
                .skip(start)
                .take(body.height as usize)
                .enumerate()
            {
                let rect = Rect::new(body.x, body.y + line as u16, body.width, 1);
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} {row}",
                        if index == state.selected { "›" } else { " " }
                    ))
                    .style(if index == state.selected {
                        theme::status_chip_style()
                    } else {
                        theme::muted_style()
                    }),
                    rect,
                );
                pointer::register(
                    rect,
                    Some(PointerAction::NamedIndex("work-row", index)),
                    Some((
                        PointerAction::Named("work-up"),
                        PointerAction::Named("work-down"),
                    )),
                );
            }
        }
        let footer = Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1);
        if state.diff_truncated
            && state.diff_limit < 2 * 1024 * 1024
            && matches!(state.detail, Some(Detail::File(..)))
        {
            pointer::render_buttons(
                frame,
                footer,
                &[(
                    &self.i18n.text("session-work-more-diff"),
                    PointerAction::Named("work-more-diff"),
                )],
            );
            return;
        }
        if state.tab == Tab::Files
            && state.detail.is_none()
            && (state.page > 0 || state.files.as_ref().is_some_and(|f| f.has_more))
        {
            pointer::render_buttons(
                frame,
                footer,
                &[
                    (
                        &self.i18n.text("session-work-previous"),
                        PointerAction::Named("work-prev"),
                    ),
                    (
                        &self.i18n.text("session-work-next"),
                        PointerAction::Named("work-next"),
                    ),
                ],
            );
            return;
        }
        frame.render_widget(
            Paragraph::new(format!(
                "{title} · {}",
                self.i18n.text("session-work-footer")
            ))
            .style(theme::muted_style()),
            footer,
        );
        pointer::register(footer, Some(PointerAction::Named("work-leave")), None);
    }
}

fn team_rows(team: Option<&AgentTeamSnapshot>) -> Vec<String> {
    let Some(team) = team else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for member in &team.members {
        let mut line = format!(
            "{} · #{} · {}",
            crate::sanitize_terminal_text(&member.name),
            member.agent_id,
            crate::sanitize_terminal_text(&member.status)
        );
        if member.is_lead {
            line.push_str(" · [lead]");
        } else {
            if let Some(profile) = member.profile.as_deref() {
                line.push_str(&format!(" · {}", crate::sanitize_terminal_text(profile)));
            }
            if let Some(specialty) = member.specialty.as_deref() {
                line.push_str(&format!(" ({})", crate::sanitize_terminal_text(specialty)));
            }
        }
        if member.worktree_path.is_some() {
            line.push_str(" · [worktree]");
        }
        if member.active_tasks > 0 || member.completed_tasks > 0 {
            line.push_str(&format!(
                " · tasks {}/{}",
                member.completed_tasks,
                member.active_tasks + member.completed_tasks
            ));
        }
        rows.push(line);
    }
    if let Some(goal) = team.goal.as_deref().filter(|g| !g.trim().is_empty()) {
        rows.push(format!("── Goal: {}", crate::sanitize_terminal_text(goal)));
    }
    if let Some(budget) = team.budget.as_ref() {
        let mut parts = Vec::new();
        if let Some(max) = budget.max_active_subagents {
            parts.push(format!("active {}/{}", budget.active_subagents, max));
        }
        if let Some(max) = budget.max_tree_tokens {
            parts.push(format!("tokens {}/{}", budget.used_tokens, max));
        }
        if let Some(max) = budget.max_tree_cost_microusd {
            parts.push(format!(
                "cost ${:.4}/${:.4}",
                budget.used_cost_microusd as f64 / 1_000_000.0,
                max as f64 / 1_000_000.0
            ));
        }
        if let Some(max) = budget.max_rollout_units {
            parts.push(format!("units {:.2}/{:.2}", budget.used_rollout_units, max));
        }
        if !parts.is_empty() {
            let status = if budget.exceeded { " [EXCEEDED]" } else { "" };
            rows.push(format!("── Budget: {}{}", parts.join(" · "), status));
        }
    }
    if !team.tasks.is_empty() {
        rows.push(format!(
            "── Tasks ({}/{} done, {} ready, {} active)",
            team.task_counts.completed,
            team.task_counts.total,
            team.task_counts.ready,
            team.task_counts.in_progress
        ));
        for task in &team.tasks {
            let status = format!("{:?}", task.task.status).to_lowercase();
            let mut line = format!(
                "  [{}] {} · {}",
                crate::sanitize_terminal_text(&task.task.id),
                status,
                crate::sanitize_terminal_text(&task.task.title)
            );
            if let Some(owner) = task.task.owner.as_deref() {
                line.push_str(&format!(" · @{}", crate::sanitize_terminal_text(owner)));
            }
            if !task.open_blockers.is_empty() {
                line.push_str(&format!(" · blocked by {}", task.open_blockers.join(", ")));
            }
            if let Some(summary) = task.task.result_summary.as_deref() {
                line.push_str(&format!(
                    " · {}",
                    crate::sanitize_terminal_text(summary)
                        .lines()
                        .next()
                        .unwrap_or_default()
                ));
            }
            rows.push(line);
        }
    }
    rows
}

fn schedule_summary(job: &ScheduledJobResource, i18n: &agena_tui::i18n::I18n) -> String {
    use agena_api::resource::ScheduledJobRunStatus;
    let status = if job.completed {
        match job.last_run.as_ref().map(|run| run.status) {
            Some(ScheduledJobRunStatus::Failed) => "session-work-status-failed",
            _ => "session-work-status-succeeded",
        }
    } else if job.paused {
        "session-work-status-paused"
    } else {
        "session-work-status-waiting"
    };
    let mut summary = i18n.text(status);
    if let Some(expression) = &job.expression {
        summary.push_str(&format!(
            " · {} {}",
            crate::sanitize_terminal_text(expression),
            crate::sanitize_terminal_text(job.timezone.as_deref().unwrap_or_default())
        ));
    }
    if let Some(time) = job.next_fire_at.or(job.at) {
        summary.push_str(&format!(
            " · {}",
            time.with_timezone(&chrono::Local).format("%m-%d %H:%M:%S")
        ));
    }
    summary
}
