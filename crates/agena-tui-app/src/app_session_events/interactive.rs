/// Whether an incoming execution carries a transcript window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExecutionTranscript {
    /// The newest bounded run window travels with the response.
    Window,
    /// An execution shell (`GET /state`): session state and status only.
    Shell,
}

impl App {
    pub(crate) fn leave_deleted_native_view(&mut self, session_id: i64) {
        self.transcript_cache.remove(&session_id);
        self.clear_draft_for_slot(DraftSlot::Session(session_id));
        if self.transcript.session_id != Some(session_id) {
            return;
        }
        if let Some(subscription) = self.active_subscription.take() {
            subscription.abort();
        }
        self.subscription_generation = self.subscription_generation.wrapping_add(1);
        self.session_controller = Default::default();
        self.transcript.clear_session();
        self.current_lineage = None;
        self.pending_refresh = None;
        self.session_plan = Default::default();
        self.run_options.clear_model_stack();
        self.clear_composer_state();
        self.restore_draft_for_slot(DraftSlot::NewSession);
        self.sync_open_pending_interactive_overlay();
        self.focus = Focus::Composer;
        self.request_sessions(false);
    }

    pub(crate) fn open_session(&mut self, session_id: i64, title: String) {
        self.bot.cancel();
        self.bot.cancel_scope();
        // Full-screen surfaces are bound to the session that opened them.
        if matches!(
            self.current_route,
            crate::Route::Btw(_) | crate::Route::SessionWork(_)
        ) {
            self.current_route = crate::Route::Main;
        }
        // Opening any other session while a side conversation is active
        // discards the ephemeral side (codex's
        // `side_thread_to_discard_after_switch` rule). Switching into the side
        // itself, or staying put, keeps it.
        if let Some(side_session_id) = self.side_session_to_discard_after_switch(session_id) {
            self.side_sessions.remove(&side_session_id);
        }
        self.sync_current_draft_slot();
        self.clear_composer_state();
        self.current_lineage = None;
        if let Some(previous_session_id) = self.transcript.session_id
            && previous_session_id != session_id
        {
            self.transcript_cache
                .insert(previous_session_id, self.transcript.cache_snapshot());
        }
        self.session_controller.current_session_id = Some(session_id);
        self.session_controller.active = false;
        self.session_controller.sequence = None;
        self.focus = Focus::Transcript;
        self.transcript.reset(session_id, title);
        self.subscription_generation = self.subscription_generation.wrapping_add(1);
        self.select_known_bot_for_session(session_id);
        // A Bot opened from the ordinary session list still needs registry
        // chrome and its own persona editor. This read never focuses a chat.
        self.refresh_bot_registry(false);
        if let Some(cache) = self.transcript_cache.get(&session_id).cloned() {
            self.transcript
                .restore_cache(cache, session_id, self.transcript.session_title.clone());
        }
        // Read durable plan state for this session, independently of the
        // plugin host's in-memory display contributions.
        self.session_plan = Default::default();
        self.request_plan_display_refresh(session_id);
        // A refresh requested for the previous session must not be re-issued
        // against the newly opened one.
        self.pending_refresh = None;
        // A model selection belongs to the session that produced it. Clear the
        // previous session's stack until this session's persisted execution
        // context arrives.
        self.run_options.clear_model_stack();
        self.seen_permission_request_ids.clear();
        self.seen_user_input_request_ids.clear();
        self.revealed_user_input_request_ids.clear();
        let _ = self.sessions.select_by_id(session_id);
        self.restore_draft_for_slot(DraftSlot::Session(session_id));
        self.persist_draft_store_with_feedback(true);
        self.subscribe_session_events(session_id);
        self.request_lineage(session_id);
        self.request_session_state(session_id);
        if self.sessions.view_mode() == SessionViewMode::Subtree {
            self.request_sessions(false);
        }
    }

    /// Spawn a forwarder task that pumps live `LiveEvent`s from the unified
    /// bus into [`AppMessage::SessionEventArrived`]. Aborts any previous
    /// subscription so we never accumulate stale receivers.
    pub(crate) fn subscribe_session_events(&mut self, session_id: i64) {
        if let Some(handle) = self.active_subscription.take() {
            handle.abort();
        }
        let Some(mut rx) = crate::app_backend::live_events::subscribe_session_events(
            &self.application,
            session_id,
        ) else {
            return;
        };
        let tx = self.tx.clone();
        let generation = self.subscription_generation;
        let handle = tokio::spawn(async move {
            while let Some(live) = rx.recv().await {
                if tx
                    .send(AppMessage::SessionEventArrived {
                        session_id,
                        generation,
                        live: Box::new(live),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        self.active_subscription = Some(handle);
    }

    pub(crate) fn apply_transcript_snapshot(
        &mut self,
        snapshot: crate::app_backend::SessionStateWithTranscriptPage,
    ) -> bool {
        if self.transcript.session_id == Some(snapshot.execution.session.id)
            && snapshot.needs_reconciliation
        {
            self.pending_refresh_for(snapshot.execution.session.id);
        }
        let changed_tool_parts = snapshot
            .page
            .parts
            .iter()
            .filter(|part| {
                part.kind == "tool_call"
                    && self
                        .transcript
                        .parts
                        .iter()
                        .find(|old| old.part_id == part.part_id)
                        .is_some_and(|old| {
                            (old.state.as_str(), old.revision, old.updated_at_ms)
                                != (part.state.as_str(), part.revision, part.updated_at_ms)
                        })
            })
            .map(|part| part.part_id)
            .collect::<Vec<_>>();
        if self.transcript.session_id != Some(snapshot.execution.session.id)
            || !self.apply_transcript_execution(snapshot.execution)
        {
            return false;
        }
        self.transcript.apply_recent_transcript_page(snapshot.page);
        if !changed_tool_parts.is_empty() {
            self.request_expanded_tool_details(&changed_tool_parts);
        }
        true
    }

    /// Apply an execution snapshot that carries the newest run window.
    pub(crate) fn apply_transcript_execution(
        &mut self,
        execution: SessionExecutionResource,
    ) -> bool {
        self.apply_transcript_execution_with(execution, ExecutionTranscript::Window)
    }

    /// Apply an execution shell, including any real pending-operation owners,
    /// while retaining the loaded transcript pages.
    pub(crate) fn apply_transcript_execution_shell(
        &mut self,
        execution: SessionExecutionResource,
    ) -> bool {
        self.apply_transcript_execution_with(execution, ExecutionTranscript::Shell)
    }

    fn apply_transcript_execution_with(
        &mut self,
        mut execution: SessionExecutionResource,
        transcript: ExecutionTranscript,
    ) -> bool {
        if self.transcript.session_id != Some(execution.session.id) {
            return false;
        }
        if self.transcript.execution.as_ref().is_some_and(|current| {
            current.session.id == execution.session.id
                && current.session.version > execution.session.version
        }) {
            self.transcript.merge_execution_parts(execution.parts);
            return false;
        }
        let is_terminal = execution.session.state.active_execution().is_none();
        let current_execution_absent = self.transcript.execution.is_none();
        if execution_update_is_stale_with_terminal(
            self.transcript.last_event_seq,
            execution.latest_event_seq,
            is_terminal,
            current_execution_absent,
        ) {
            self.transcript.merge_execution_parts(execution.parts);
            return false;
        }
        let was_running = self
            .transcript
            .execution
            .as_ref()
            .is_some_and(|current| current.session.state.active_execution().is_some());
        let session_id = execution.session.id;
        let sequence = execution.latest_event_seq;
        let notice = self.transcript.execution.as_ref().and_then(|prior| {
            let previous = &prior.execution.external_agent_details.notices;
            let current = &execution.execution.external_agent_details.notices;
            (previous != current)
                .then(|| current.last().cloned())
                .flatten()
        });
        let previous_commands = self
            .transcript
            .execution
            .as_ref()
            .map_or(&[][..], |current| {
                current.execution.external_agent_commands.as_slice()
            });
        let preview_ended = self
            .external_agent_command_preview
            .as_ref()
            .is_some_and(|(id, _)| {
                *id == session_id && !execution.execution.external_agent_command_preview
            });
        if preview_ended {
            self.external_agent_command_preview = None;
        }
        let commands_changed = preview_ended
            || previous_commands != execution.execution.external_agent_commands.as_slice();
        let suggestions_changed = self.transcript.execution.as_ref().map_or(
            !execution
                .execution
                .external_agent_details
                .suggestions
                .is_empty(),
            |prior| {
                prior.execution.external_agent_details.suggestions
                    != execution.execution.external_agent_details.suggestions
            },
        );
        self.session_mark_writes.project(&mut execution.session);
        match transcript {
            ExecutionTranscript::Window => self.transcript.apply_execution(execution),
            ExecutionTranscript::Shell => self.transcript.apply_execution_shell(execution),
        }
        self.refresh_external_agent_activity();
        if let Some(notice) = notice {
            match notice.severity.as_str() {
                "error" => self.flash_error(notice.title),
                "warning" => self.flash_warning(notice.title),
                _ => self.flash_info(notice.title),
            }
        }
        if commands_changed || suggestions_changed {
            self.refresh_command_palette();
        }
        if commands_changed && self.slash_command_suggestions.is_some() {
            self.refresh_slash_command_suggestions();
        }
        if is_terminal && was_running && self.is_bot_session() {
            self.refresh_bot_registry(false);
        }
        if is_terminal {
            // A terminal execution means no run is in flight for this
            // session. Clear any local run activity (submit/continue/
            // compact/rewind) whose response was lost, so the top-right
            // activity indicator agrees with the terminal title and progress
            // bar. Repeated applications are idempotent.
            self.run_activity.clear_session(session_id);
            // Safety net: a terminal execution must never leave a
            // non-terminal reply in the transcript. If the durable snapshot
            // did not converge (for example the refresh that carried it was
            // the last one before a lost response), force one refresh so the
            // reply status and inline body rendering catch up. Guarded by
            // `was_running` so repeated terminal refreshes cannot loop.
            if was_running && self.transcript.has_non_terminal_replies() {
                self.pending_refresh_for(session_id);
            }
        }
        self.session_controller
            .apply(&agena_tui_session::SessionEvent::SessionRefreshed {
                session_id,
                sequence,
            });
        self.sync_run_model_stack_from_execution();
        self.sync_seen_pending_request_ids();
        self.sync_open_pending_interactive_overlay();
        // Completion attention comes from the same plugin events as Web Push.
        // Local state projection only refreshes title/progress presentation.
        self.terminal_integration.mark_title_pending();
        true
    }

    pub(crate) fn sync_run_model_stack_from_execution(&mut self) {
        // Background refreshes may precede the response to a local selection
        // write. Retain its raw pending snapshot until that request completes.
        if self
            .pending_session_model_write
            .is_some_and(|(session_id, _)| self.transcript.session_id == Some(session_id))
        {
            return;
        }
        let Some(execution) = self.transcript.execution.as_ref() else {
            self.run_options.clear_model_stack();
            return;
        };
        let model = execution
            .execution
            .model_provider_id
            .as_deref()
            .zip(execution.execution.model_id.as_deref())
            .map(|(provider_id, model_id)| {
                execution
                    .execution
                    .model_adapter_id
                    .as_deref()
                    .map(|adapter_id| ModelRef::new_with_adapter(provider_id, adapter_id, model_id))
                    .unwrap_or_else(|| ModelRef::new(provider_id, model_id))
            });
        self.run_options.replace_model_stack(
            model,
            execution.execution.model_thinking_mode.clone(),
            execution.execution.model_speed_mode.clone(),
            execution.execution.model_verbosity.clone(),
            execution.execution.model_parallel_tool_calls,
        );
        self.run_options.raw_selection = Some(execution.execution.selected_selection.clone());
        self.run_options.mark_model_stack_resolved();
    }

    pub(crate) fn sync_open_pending_interactive_overlay(&mut self) {
        let keep_overlay = match self.overlay.as_ref() {
            Some(Overlay::Permission(dialog)) => permission_overlay_matches_pending_request(
                dialog,
                self.transcript.session_id,
                self.transcript.execution.as_ref(),
            ),
            _ => true,
        };

        if !keep_overlay {
            self.overlay = None;
        }

        // Pending user-input interactions are keyed by `request_id`; drop any
        // whose request is no longer outstanding (replied, cancelled, or
        // expired server-side). The transcript part renders the answered state
        // from its own content, so nothing else needs to be torn down.
        let outstanding = self
            .transcript
            .execution
            .as_ref()
            .map(|execution| {
                execution
                    .session
                    .state
                    .pending_interactive_requests()
                    .iter()
                    .filter_map(|request| request.request.as_user_input())
                    .map(|request| request.request_id.clone())
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        self.user_input_interactions
            .retain(|request_id, _| outstanding.contains(request_id));
        if self
            .interaction_editing
            .as_ref()
            .is_some_and(|id| !outstanding.contains(id))
        {
            self.interaction_editing = None;
        }
        self.revealed_user_input_request_ids
            .retain(|request_id| outstanding.contains(request_id));
        let mut live_acp_activities = BTreeSet::new();
        if let Some(session_id) = self.transcript.session_id {
            for (id, request) in self.transcript.pending_acp_user_inputs() {
                live_acp_activities.insert(id);
                self.user_input_interactions
                    .entry(request.request_id.clone())
                    .or_insert_with(|| {
                        Self::build_user_input_overlay(
                            session_id,
                            crate::app_session_interactive::user_input_request_from_wire(
                                request.clone(),
                            ),
                        )
                    });
            }
        }
        self.transcript.node_expansions.retain(|key, _| {
            !matches!(key.entry_id(), agena_tui_transcript::TranscriptEntryId::SessionActivity(id)
                if !live_acp_activities.contains(&id))
        });
        self.sync_interaction_documents();
    }

    pub(crate) fn sync_seen_pending_request_ids(&mut self) {
        let Some(execution) = self.transcript.execution.as_ref() else {
            self.seen_permission_request_ids.clear();
            self.seen_user_input_request_ids.clear();
            return;
        };
        self.seen_permission_request_ids.retain(|request_id| {
            execution
                .session
                .state
                .pending_interactive_requests()
                .iter()
                .any(|request| {
                    pending_interactive_request_matches_kind(
                        request,
                        PendingInteractiveKind::Permission,
                    ) && pending_interactive_request_id(request) == request_id
                })
        });
        self.seen_user_input_request_ids.retain(|request_id| {
            execution
                .session
                .state
                .pending_interactive_requests()
                .iter()
                .any(|request| {
                    pending_interactive_request_matches_kind(
                        request,
                        PendingInteractiveKind::UserInput,
                    ) && pending_interactive_request_id(request) == request_id
                })
        });
    }

    pub(crate) fn handle_session_event_arrived(&mut self, session_id: i64, live: LiveEvent) {
        if live.session_deleted {
            self.btw_sessions.remove(&session_id);
            self.session_work.remove(&session_id);
            if matches!(&self.current_route, crate::Route::Btw(id) | crate::Route::SessionWork(id) if *id == session_id)
            {
                self.current_route = crate::Route::Main;
            }
        }
        if live.session_deleted && self.transcript.session_id == Some(session_id) {
            self.session_plan = Default::default();
            self.transcript_cache.remove(&session_id);
            self.transcript.reset(session_id, String::new());
            self.transcript.session_id = None;
            self.pending_refresh = None;
            self.open_hub();
            return;
        }
        let changed = live.snapshot.is_none();
        if let Some(snapshot) = live.snapshot
            && self.transcript.session_id == Some(session_id)
        {
            let _ = self.apply_transcript_snapshot(snapshot);
        }
        // Ignore events for sessions the user has already navigated away
        // from. The forwarder is normally aborted in that case but a few
        // in-flight messages may still land.
        if self.transcript.session_id != Some(session_id) {
            return;
        }
        // The subscription snapshot also closes the gap between opening the
        // session and subscribing, and heals missed plan events on reconnect.
        if live.plan_changed || !changed || live.force_refresh {
            self.request_plan_display_refresh(session_id);
        }
        if live.schedules_changed {
            self.mark_session_schedules_changed(session_id);
            return;
        }
        if live.plan_changed && !live.state_changed && !live.force_refresh {
            return;
        }
        if let Some((origin, part)) = live.part_update {
            let id = part.part_id;
            if part.kind == "tool_call"
                && matches!(part.state.as_str(), "completed" | "failed" | "cancelled")
            {
                let name = part
                    .content
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if matches!(name, "fs.write" | "fs.replace" | "fs.apply_patch")
                    || name.starts_with("shell.")
                {
                    self.mark_session_files_changed(session_id);
                }
            }
            let known = self.transcript.parts.iter().any(|old| old.part_id == id);
            if known {
                let previous = self
                    .transcript
                    .parts
                    .iter()
                    .find(|old| old.part_id == id)
                    .expect("known part");
                if (previous.revision, previous.updated_at_ms)
                    >= (part.revision, part.updated_at_ms)
                {
                    return;
                }
                let content_only = matches!(part.kind.as_str(), "text" | "reasoning")
                    || (part.kind == "tool_call"
                        && previous.state == part.state
                        && previous.content.get("user_input") == part.content.get("user_input"));
                self.transcript.merge_part(part);
                self.request_expanded_tool_details(&[id]);
                if content_only || origin != session_id {
                    return;
                }
            } else if origin != session_id {
                return;
            }
        }
        if live.force_refresh {
            self.mark_session_files_changed(session_id);
            self.transcript.reconcile_loaded_parts = true;
        }
        if live.force_refresh || changed {
            self.pending_refresh_for(session_id);
        }
    }
}
use crate::{
    App, AppMessage, BTreeSet, DraftSlot, LiveEvent, ModelRef, Overlay, PendingInteractiveKind,
    SessionExecutionResource, execution_update_is_stale_with_terminal,
    pending_interactive_request_id, pending_interactive_request_matches_kind,
    permission_overlay_matches_pending_request,
};
use agena_tui::main_focus::Focus;
use agena_tui_session::session_view::SessionViewMode;
