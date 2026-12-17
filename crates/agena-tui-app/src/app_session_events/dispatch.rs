use std::time::Instant;

impl App {
    pub(crate) fn handle_message(&mut self, message: AppMessage) {
        match message {
            AppMessage::AsyncOperationCompleted(completion) => completion(self),
            AppMessage::BtwUpdated {
                session_id,
                request_id,
                answer,
            } => self.handle_btw_updated(session_id, request_id, answer),
            AppMessage::PlanViewerLoaded { request_id, result } => {
                self.handle_plan_viewer_loaded(request_id, result)
            }
            AppMessage::SessionPlanLoaded {
                session_id,
                request_id,
                result,
            } => self.handle_session_plan_loaded(session_id, request_id, result),
            AppMessage::PlanAutorunToggled { request_id, result } => {
                self.handle_plan_autorun_toggled(request_id, result)
            }
            AppMessage::SessionWorkLoaded {
                session_id,
                request_id,
                channel,
                result,
            } => self.handle_session_work_loaded(session_id, request_id, channel, result),
            AppMessage::UsageStatsLoaded { request_id, result } => {
                self.handle_usage_stats_loaded(request_id, result)
            }
            AppMessage::BotSessionReady { request_id, result } => {
                self.handle_bot_session_ready(request_id, result);
            }
            AppMessage::HubCatalogLoaded { request_id, result } => {
                self.handle_hub_catalog_loaded(request_id, result)
            }
            AppMessage::HubProjectAdded { request_id, result } => {
                self.handle_hub_project_added(request_id, result)
            }
            AppMessage::SessionsLoaded {
                requested_at,
                scope,
                subtree_root_id,
                result,
            } => {
                if self.session_load.requested_at == Some(requested_at) {
                    self.handle_sessions_loaded(scope, subtree_root_id, result);
                }
            }
            AppMessage::SessionCreated {
                submit_draft,
                model_stack,
                result,
            } => self.handle_session_created(submit_draft, model_stack, result),
            AppMessage::SessionStateLoaded {
                session_id,
                requested_at,
                result,
            } => {
                if self.transcript.state_load_in_flight_since == Some(requested_at) {
                    self.handle_session_state_loaded(session_id, result);
                }
            }
            AppMessage::TranscriptPartsLoaded {
                session_id,
                requested_at,
                result,
            } => {
                if self.transcript.transcript_older_in_flight_since == Some(requested_at) {
                    self.handle_transcript_parts_loaded(session_id, result)
                }
            }
            AppMessage::TranscriptFoldPartsLoaded {
                session_id,
                requested_at,
                run_id,
                anchor_part_id,
                expand_all,
                result,
            } => {
                if self
                    .transcript
                    .transcript_fold_loads
                    .get(&(run_id, anchor_part_id))
                    == Some(&requested_at)
                {
                    self.handle_transcript_fold_parts_loaded(
                        session_id,
                        run_id,
                        anchor_part_id,
                        expand_all,
                        result,
                    );
                }
            }
            AppMessage::ToolDetailLoaded {
                session_id,
                part_id,
                section,
                requested_at,
                result,
            } => self.handle_tool_detail_loaded(session_id, part_id, section, requested_at, result),
            AppMessage::SessionRefreshed {
                session_id,
                requested_at,
                result,
            } => {
                if self.transcript.refresh_in_flight_since == Some(requested_at) {
                    self.handle_session_refreshed(session_id, *result);
                }
            }
            AppMessage::SessionMessageSubmitted {
                session_id,
                draft,
                result,
            } => self.handle_session_turn_submitted(session_id, draft, result),
            AppMessage::SessionContinued { session_id, result } => {
                self.handle_session_continued(session_id, RunOperation::Continue, result)
            }
            AppMessage::SessionCompacted { session_id, result } => {
                self.handle_session_continued(session_id, RunOperation::Compact, result)
            }
            AppMessage::SessionRenamed { session_id, result } => {
                self.handle_session_renamed(session_id, result)
            }
            AppMessage::SessionMarkUpdated { write, result } => {
                self.handle_session_mark_updated(write, result)
            }
            AppMessage::PermissionReplied {
                session_id,
                request_id,
                kind,
                label,
                result,
            } => self.handle_permission_replied(session_id, request_id, kind, label, result),
            AppMessage::UserInputReplied {
                session_id,
                request_id,
                result,
            } => self.handle_user_input_replied(session_id, request_id, result),
            AppMessage::InteractiveRequestPresented {
                session_id,
                execution,
            } => {
                self.handle_session_execution_updated(session_id, *execution, false);
            }
            AppMessage::SessionSearchPageLoaded {
                request_id,
                mode,
                query,
                page_index,
                result,
            } => {
                self.handle_session_search_page_loaded(request_id, mode, query, page_index, result)
            }
            AppMessage::SessionSearchSubtreeLoaded {
                request_id,
                session_id,
                query,
                result,
            } => self.handle_session_search_subtree_loaded(request_id, session_id, query, result),
            AppMessage::LineageLoaded { session_id, result } => {
                self.handle_lineage_loaded(session_id, result)
            }
            AppMessage::RewindMessagesLoaded { session_id, result } => {
                self.handle_rewind_messages_loaded(session_id, result)
            }
            AppMessage::ProvidersLoaded { purpose, result } => {
                self.handle_providers_loaded(purpose, result)
            }
            AppMessage::ModelCatalogLoaded {
                query,
                offset,
                result,
            } => self.handle_model_catalog_loaded(query, offset, result),
            AppMessage::ProviderStudioCatalogMatchesLoaded { generation, result } => {
                self.handle_provider_studio_catalog_matches_loaded(generation, result)
            }
            AppMessage::ProviderStudioAdapterModelsLoaded { request_id, result } => {
                self.handle_provider_studio_adapter_models_loaded(request_id, result)
            }
            AppMessage::ProviderStudioAuthCatalogLoaded {
                request_id,
                methods,
                credentials,
            } => {
                self.handle_provider_studio_auth_catalog_loaded(request_id, methods, credentials);
            }
            AppMessage::ProviderStudioAuthFlowAdvanced { request_id, result } => {
                self.handle_provider_studio_auth_flow_advanced(request_id, result);
            }
            AppMessage::ProviderStudioAuthFlowCancelled { request_id, result } => {
                self.handle_provider_studio_auth_flow_cancelled(request_id, result);
            }
            AppMessage::ProviderStudioCredentialChanged {
                request_id,
                credential_id,
                result,
            } => {
                self.handle_provider_studio_credential_changed(request_id, credential_id, result);
            }
            AppMessage::ProviderStudioSaved {
                request_id,
                provider_id,
                result,
            } => self.handle_provider_studio_saved(request_id, provider_id, result),
            AppMessage::ModelCatalogRefreshed { result } => {
                self.handle_model_catalog_refreshed(result)
            }
            AppMessage::ChildSessionsLoaded {
                parent_session_id,
                result,
            } => self.handle_child_sessions_loaded(parent_session_id, result),
            AppMessage::TimelineLoaded { session_id, result } => {
                self.handle_timeline_loaded(session_id, result)
            }
            AppMessage::SessionRewound {
                session_id,
                message_document,
                target,
                mode,
                result,
            } => self.handle_session_rewound(session_id, message_document, target, mode, result),
            AppMessage::SessionCleared {
                session_id,
                mode,
                result,
            } => self.handle_session_cleared(session_id, mode, result),
            AppMessage::CatalogInvalidated => {
                if let crate::Route::Hub(state) = &mut self.current_route {
                    state.dirty = true;
                }
            }
            AppMessage::SessionEventArrived {
                session_id,
                generation,
                live,
            } => {
                if generation == self.subscription_generation {
                    self.handle_session_event_arrived(session_id, *live);
                }
            }
            AppMessage::SessionRunCancelled { session_id, result } => {
                self.handle_session_run_cancelled(session_id, result)
            }
            AppMessage::ExitRunCancelled {
                request_id,
                target,
                result,
            } => self.handle_exit_run_cancelled(request_id, target, result),
            AppMessage::StatusLineUpdated { output } => self.handle_status_line_updated(output),
            AppMessage::ForkCreated {
                parent_id,
                side,
                submit_draft,
                result,
            } => {
                self.handle_fork_created(parent_id, side, submit_draft, result);
            }
        }
        self.refresh_exit_menu();
    }

    pub(crate) fn handle_status_line_updated(&mut self, output: Option<String>) {
        if let Some(status_line) = self.status_line.as_mut() {
            status_line.apply_refresh(output);
        }
    }

    pub(crate) fn handle_side_session_opened(&mut self, session_id: i64, parent_id: i64) {
        self.side_sessions.insert(session_id, parent_id);
    }

    /// Returns the side session to close when switching to `target_session_id`
    /// (codex's `side_thread_to_discard_after_switch` rule). Switching into
    /// the side itself or staying put keeps it; switching anywhere else —
    /// including back to its parent — closes it.
    pub(crate) fn side_session_to_discard_after_switch(
        &self,
        target_session_id: i64,
    ) -> Option<i64> {
        let active_session_id = self.transcript.session_id?;
        let (&side_session_id, &parent_session_id) = self.side_sessions.iter().next()?;
        if target_session_id == side_session_id || target_session_id == active_session_id {
            return None;
        }
        (active_session_id == side_session_id || active_session_id == parent_session_id)
            .then_some(side_session_id)
    }

    /// True when the current transcript is an open side conversation.
    pub(crate) fn current_session_is_side(&self) -> bool {
        self.transcript.session_id.is_some_and(|session_id| {
            self.side_sessions.contains_key(&session_id)
                || self.transcript.execution.as_ref().is_some_and(|execution| {
                    execution
                        .execution
                        .conversation
                        .as_ref()
                        .is_some_and(|context| context.mode == agena_domain::ConversationMode::Side)
                })
        })
    }

    /// True when the current transcript is the parent of an open side
    /// conversation (a hint to return into it from the main thread).
    pub(crate) fn current_session_is_side_parent(&self) -> bool {
        let Some(session_id) = self.transcript.session_id else {
            return false;
        };
        self.side_sessions
            .values()
            .any(|parent_session_id| *parent_session_id == session_id)
    }

    pub(crate) fn handle_sessions_loaded(
        &mut self,
        scope: SessionLoadScope,
        subtree_root_id: Option<i64>,
        result: UiResult<Vec<SessionResource>>,
    ) {
        if self.session_load.pending_scope.as_ref() != Some(&scope) {
            return;
        }

        self.session_load.pending_scope = None;
        self.session_load.loading = false;
        self.session_load.requested_at = None;

        let selected_id = self
            .sessions
            .current_selected_id()
            .or(self.transcript.session_id)
            .or(self.launch.initial_session_id);

        match result {
            Ok(items) => {
                self.sessions.replace_items(
                    items
                        .into_iter()
                        // Explicit subtree reads also serve Bot navigation;
                        // use the same project scope as the backend lists.
                        .filter(|session| {
                            agena_domain::SessionKind::from_scope(
                                session.workspace_id,
                                session.owner_bot_id.is_some(),
                            ) == agena_domain::SessionKind::Project
                        })
                        .map(|mut session| {
                            self.session_mark_writes.project(&mut session);
                            agena_tui_session::session_list::SessionListItem {
                                session_id: session.id,
                                parent_session_id: session.parent_id,
                                title: session.title,
                                favorite: session.favorite,
                                updated_at_millis: session.updated_at.timestamp_millis(),
                            }
                        })
                        .collect(),
                    subtree_root_id,
                    selected_id,
                );
                self.session_load.initialized = true;

                // Launch with no session at all: when nothing was explicitly
                // opened, selected, or requested on the command line, drop the
                // implicit highlight of the newest row so the transcript stays
                // empty and the next submit creates a fresh session instead of
                // silently targeting the most recent one.
                if selected_id.is_none() {
                    self.sessions.clear_selection();
                }
            }
            Err(error) => {
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn handle_session_created(
        &mut self,
        submit_draft: Option<ComposerDraft>,
        model_stack: Option<RunOptionsState>,
        result: UiResult<SessionResource>,
    ) {
        if submit_draft.is_some() {
            self.finish_run_operation(RunActivityTarget::NewSession, RunOperation::CreateSession);
        }
        match result {
            Ok(session) => {
                self.request_sessions(false);
                if submit_draft.is_some() {
                    self.clear_draft_for_slot(DraftSlot::NewSession);
                }
                self.open_session(session.id, session.title.clone());
                // `open_session` clears the model stack because a selection
                // belongs to the session that produced it. When this session
                // was auto-created from a send with no session open, restore
                // the stack captured at create time so the first submit (and
                // the post-send sync) uses the switched model, not the
                // default. A subsequent session reload still reconciles to
                // the persisted execution selection.
                if let Some(model_stack) = model_stack {
                    self.run_options = model_stack;
                }
                self.focus = Focus::Composer;

                if let Some(draft) = submit_draft {
                    self.request_submit_message(session.id, draft);
                } else {
                    self.flash_success(self.i18n.text_args(
                        "flash-created-session",
                        &agena_tui::fl_args!("title" => session.title.clone()),
                    ));
                }
            }
            Err(error) => {
                if let Some(draft) =
                    submit_draft.or_else(|| self.session_composer.pending_restore_draft.take())
                {
                    self.session_composer.pending_restore_draft = None;
                    self.restore_composer_draft(draft);
                }
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn handle_session_state_loaded(
        &mut self,
        session_id: i64,
        result: UiResult<crate::app_backend::SessionStateWithTranscriptPage>,
    ) {
        if self.transcript.session_id != Some(session_id) {
            return;
        }

        self.transcript.state_loading = false;
        self.transcript.state_load_in_flight_since = None;
        match result {
            Ok(load) => {
                let session_id = load.execution.session.id;
                if self.apply_transcript_snapshot(load) {
                    self.sync_pending_interactive_after_execution(session_id);
                    self.sync_session_list_selection_to_current_execution();
                }
            }
            Err(error) => self.flash_error(error),
        }
    }

    pub(crate) fn handle_transcript_parts_loaded(
        &mut self,
        session_id: i64,
        result: UiResult<crate::app_backend::SessionTranscriptPage>,
    ) {
        if self.transcript.session_id != Some(session_id) {
            return;
        }

        self.transcript.transcript_older_loading = false;
        self.transcript.transcript_older_in_flight_since = None;
        match result {
            Ok(page) => {
                self.transcript.transcript_older_error = None;
                let previous_cursor = self.transcript.transcript_next_cursor.clone();
                if page.has_more
                    && (page.next_cursor.is_none() || page.next_cursor == previous_cursor)
                {
                    self.transcript.pending_nav_target = None;
                    self.transcript.transcript_older_error =
                        Some(self.i18n.text("transcript-history-stalled"));
                    return;
                }
                self.transcript.prepend_transcript_parts(
                    page.parts,
                    page.folds,
                    self.layout.transcript_body.width,
                    self.layout.transcript_body.height,
                );
                self.transcript.pending_nav_target = None;
                self.transcript
                    .set_transcript_page(page.next_cursor, page.has_more);
                self.transcript.transcript_older_pages_loaded = true;
                if let Some(execution) = self.transcript.execution.as_mut() {
                    execution.parts = self.transcript.parts.clone();
                }
            }
            Err(error) => {
                self.transcript.pending_nav_target = None;
                self.transcript.transcript_older_error = Some(error.to_string());
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn handle_transcript_fold_parts_loaded(
        &mut self,
        session_id: i64,
        run_id: i64,
        anchor_part_id: i64,
        expand_all: bool,
        result: UiResult<crate::app_backend::SessionTranscriptPage>,
    ) {
        if self.transcript.session_id != Some(session_id) {
            return;
        }
        self.transcript
            .transcript_fold_loads
            .remove(&(run_id, anchor_part_id));
        match result {
            Ok(page) => {
                let next_cursor = page.next_cursor.clone();
                let has_more = page.has_more;
                let requested_cursor = self
                    .transcript
                    .pending_fold_expand_all
                    .get(&run_id)
                    .and_then(|pending| pending.next_cursor.clone())
                    .or_else(|| {
                        self.transcript
                            .transcript_folds
                            .iter()
                            .find(|fold| {
                                fold.run_id == run_id && fold.anchor_part_id == anchor_part_id
                            })
                            .and_then(|fold| fold.next_cursor.clone())
                    });
                let seen = self
                    .transcript
                    .transcript_fold_seen_cursors
                    .entry(run_id)
                    .or_default();
                if let Some(cursor) = requested_cursor {
                    seen.insert(cursor);
                }
                if has_more
                    && next_cursor
                        .as_ref()
                        .is_none_or(|cursor| seen.contains(cursor))
                {
                    if let Some(pending) = self.transcript.pending_fold_expand_all.remove(&run_id) {
                        self.transcript.capture_stable_fold_anchor();
                        if self.transcript.merge_fold_parts(
                            run_id,
                            pending.anchor_part_id,
                            pending.parts,
                            pending.next_cursor,
                            pending.has_more,
                        ) && let Some(execution) = self.transcript.execution.as_mut()
                        {
                            execution.parts = self.transcript.parts.clone();
                        }
                    }
                    self.transcript
                        .transcript_fold_errors
                        .insert(run_id, self.i18n.text("transcript-history-stalled"));
                    self.transcript.invalidate_render();
                    return;
                }
                if expand_all {
                    let entry = self
                        .transcript
                        .pending_fold_expand_all
                        .entry(run_id)
                        .or_insert_with(|| crate::PendingFoldExpandAll {
                            anchor_part_id,
                            parts: Vec::new(),
                            next_cursor: None,
                            has_more: false,
                        });
                    entry.parts.extend(page.parts);
                    entry.next_cursor = next_cursor.clone();
                    entry.has_more = has_more;

                    if has_more
                        && let Some(cursor) = next_cursor
                        && let Some(mut next_fold) = self
                            .transcript
                            .transcript_folds
                            .iter()
                            .find(|fold| fold.run_id == run_id || fold.run_ids.contains(&run_id))
                            .cloned()
                    {
                        next_fold.next_cursor = Some(cursor);
                        self.request_transcript_fold_parts(next_fold, true, 1024);
                        return;
                    }

                    if let Some(pending) = self.transcript.pending_fold_expand_all.remove(&run_id) {
                        self.transcript.capture_stable_fold_anchor();
                        let loaded = self.transcript.merge_fold_parts(
                            run_id,
                            pending.anchor_part_id,
                            pending.parts,
                            pending.next_cursor,
                            pending.has_more,
                        );
                        if loaded {
                            if let Some(execution) = self.transcript.execution.as_mut() {
                                execution.parts = self.transcript.parts.clone();
                            }
                        } else {
                            self.transcript.invalidate_render();
                        }
                    }
                    return;
                }

                let entry_id = self
                    .transcript
                    .fold_entry_id(self.layout.transcript_body.width, run_id);
                self.transcript.capture_stable_fold_anchor();
                let loaded = self.transcript.merge_fold_parts(
                    run_id,
                    anchor_part_id,
                    page.parts,
                    next_cursor,
                    has_more,
                );
                if loaded {
                    if let Some(execution) = self.transcript.execution.as_mut() {
                        execution.parts = self.transcript.parts.clone();
                    }
                    if let Some(entry_id) = entry_id {
                        let requests = self
                            .transcript
                            .fold_requests_in_window(self.layout.transcript_body.width, entry_id);
                        for (fold, count) in requests {
                            self.request_transcript_fold_parts(fold, false, count);
                        }
                    }
                } else {
                    self.transcript.invalidate_render();
                }
            }
            Err(error) => {
                if let Some(pending) = self.transcript.pending_fold_expand_all.remove(&run_id) {
                    self.transcript.capture_stable_fold_anchor();
                    if self.transcript.merge_fold_parts(
                        run_id,
                        pending.anchor_part_id,
                        pending.parts,
                        pending.next_cursor,
                        pending.has_more,
                    ) && let Some(execution) = self.transcript.execution.as_mut()
                    {
                        execution.parts = self.transcript.parts.clone();
                    }
                }
                self.transcript
                    .transcript_fold_errors
                    .insert(run_id, error.to_string());
                self.transcript.invalidate_render();
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn handle_tool_detail_loaded(
        &mut self,
        session_id: i64,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
        requested_at: Instant,
        result: UiResult<agena_api::live::ToolDetailResource>,
    ) {
        if self.transcript.session_id != Some(session_id)
            || !self
                .transcript
                .accept_tool_detail_load(part_id, section, requested_at)
        {
            return;
        }
        let key = (part_id, section);
        self.transcript
            .tool_detail_allowed_at
            .insert(key, Instant::now() + std::time::Duration::from_millis(750));
        match result {
            Ok(resource) => {
                if resource.part_id != part_id || resource.section != section {
                    return;
                }
                self.transcript.tool_detail_failures.remove(&key);
                self.transcript.finish_tool_detail_load(resource);
                if let Some(execution) = self.transcript.execution.as_mut() {
                    execution.parts = self.transcript.parts.clone();
                }
                // An update may have arrived during this request. Catch up
                // only the still-expanded section, preserving its old value.
                self.request_expanded_tool_details(&[part_id]);
            }
            Err(error) => {
                let failures = self.transcript.tool_detail_failures.entry(key).or_default();
                *failures = failures.saturating_add(1).min(6);
                let delay = (5000_u64 * 2_u64.pow(*failures - 1)).min(60_000);
                self.transcript.tool_detail_allowed_at.insert(
                    key,
                    Instant::now() + std::time::Duration::from_millis(delay),
                );
                self.transcript.tool_detail_pending.insert(key);
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn handle_session_refreshed(
        &mut self,
        session_id: i64,
        result: UiResult<SessionRefresh>,
    ) {
        if self.transcript.session_id != Some(session_id) {
            // A refresh for a session the user navigated away from is ignored.
            // `open_session` resets the transcript (including `refreshing`),
            // so there is nothing to restore here; clearing state would
            // instead drop a pending refresh that belongs to the *current*
            // session.
            return;
        }

        self.transcript.refreshing = false;
        self.transcript.refresh_in_flight_since = None;

        match result {
            Ok(refresh) => {
                if let Some(error) = refresh.reconciliation_error {
                    self.transcript.reconcile_loaded_parts = true;
                    self.transcript.refresh_failures =
                        self.transcript.refresh_failures.saturating_add(1).min(7);
                    self.pending_refresh_for(session_id);
                    self.flash_error(crate::UiFailure::internal(error));
                } else {
                    self.transcript.refresh_failures = 0;
                }
                if let Some((requested, current)) = refresh.reconciled_parts {
                    let present = current
                        .iter()
                        .map(|part| part.part_id)
                        .collect::<std::collections::BTreeSet<_>>();
                    for id in requested {
                        if !present.contains(&id) {
                            self.transcript.removed_part_ids.insert(id);
                        }
                    }
                    let mut merged = self
                        .transcript
                        .parts
                        .iter()
                        .filter(|part| !present.contains(&part.part_id))
                        .cloned()
                        .collect::<Vec<_>>();
                    merged.extend(current);
                    merged.sort_by_key(|part| (part.created_at_ms, part.part_id));
                    self.transcript.merge_parts(merged);
                    if let Some(execution) = &mut self.transcript.execution {
                        execution.parts = self.transcript.parts.clone();
                    }
                }
                if execution_update_is_stale(
                    self.transcript.last_event_seq,
                    refresh.latest_event_seq,
                ) {
                    // A late read cannot lower the durable watermark. The
                    // parts may still add previously unloaded factual content.
                    if let Some(snapshot) = refresh.snapshot {
                        self.transcript
                            .merge_execution_parts(snapshot.execution.parts);
                    } else if let Some(execution) = refresh.execution_only {
                        self.transcript.merge_execution_parts(execution.parts);
                    }
                    return;
                }
                if let Some(snapshot) = refresh.snapshot {
                    let session_id = snapshot.execution.session.id;
                    if self.apply_transcript_snapshot(snapshot) {
                        self.sync_pending_interactive_after_execution(session_id);
                        self.sync_session_list_selection_to_current_execution();
                    }
                } else if let Some(execution) = refresh.execution_only {
                    // Shells can supplement pending-operation owners without
                    // replacing the transcript pages the user is reading.
                    self.apply_transcript_execution_shell(execution);
                }
                if refresh.event_count > 0 {
                    self.sync_session_list_selection_to_current_execution();
                }
            }
            Err(error) => {
                self.transcript.reconcile_loaded_parts = true;
                self.transcript.refresh_failures =
                    self.transcript.refresh_failures.saturating_add(1).min(7);
                self.flash_error(error);
            }
        }

        // Keep a coalesced refresh for on_tick. Completing a fast request
        // must not bypass the interval gate during a stream of updates.
    }

    pub(crate) fn handle_session_turn_submitted(
        &mut self,
        session_id: i64,
        draft: ComposerDraft,
        result: UiResult<SessionExecutionResource>,
    ) {
        self.finish_run_operation(
            RunActivityTarget::Session(session_id),
            RunOperation::SubmitMessage,
        );
        match result {
            Ok(execution) => {
                if !agena_domain::is_acp_session_id(session_id) {
                    self.record_prompt_history_from_draft(&draft);
                }
                self.session_composer.pending_restore_draft = None;
                let slot = DraftSlot::Session(session_id);
                if self.draft_store.get(slot) == Some(&draft) {
                    self.clear_draft_for_slot(slot);
                }
                // A queued send does not own the editor. Persist any newer
                // draft the user wrote while this request was in flight.
                self.sync_current_draft_slot();
                // Never pull the user out of the session they are reading: a
                // background submit only opens its session when nothing is displayed
                // (the session list is refreshed above either way).
                if self.transcript.session_id.is_none() {
                    self.open_session(session_id, execution.session.title.clone());
                }
                if self.apply_transcript_execution(execution) {
                    self.sync_pending_interactive_after_execution(session_id);
                    self.sync_session_list_selection_to_current_execution();
                }
                self.request_refresh(session_id, true);
                self.request_sessions(false);
            }
            Err(error) => {
                self.session_composer.pending_restore_draft = None;
                if self.transcript.session_id == Some(session_id) {
                    self.restore_failed_composer_draft(draft);
                    self.sync_current_draft_slot();
                    self.persist_draft_store_with_feedback(true);
                }
                self.flash_error(error);
            }
        }
    }

    pub(crate) fn restore_cancelled_input(
        &mut self,
        session_id: i64,
        outcome: agena_domain::CancellationOutcome,
    ) {
        let current = self.transcript.session_id == Some(session_id);
        if current && let Some(run_id) = outcome.restored_user_run_id {
            self.transcript.remove_run_parts(run_id);
        }
        let Some(document) = outcome.restored_user_message else {
            return;
        };
        let mut draft = ComposerDraft { document };
        let slot = DraftSlot::Session(session_id);
        if current {
            let previous = self.current_composer_draft();
            // The global pending_restore_draft has no session identity and
            // may belong to a different session that was opened meanwhile.
            // Only the target session's own in-flight slot is evidence here.
            let later_submit = self
                .run_activity
                .has_operation(
                    RunActivityTarget::Session(session_id),
                    RunOperation::SubmitMessage,
                )
                .then(|| self.draft_store.get(slot).cloned())
                .flatten();
            if let Some(later) = later_submit
                && !later.is_empty()
                && later != draft
                && later != previous
            {
                // A newer send may have cleared the editor while its receipt
                // is still pending. Preserve that recovery copy on disk too.
                draft.document.0.push(agena_domain::ComposerNode::Text {
                    text: "\n\n".to_owned(),
                });
                draft.document.0.extend(later.document.0);
            }
            if previous.is_empty() {
                self.restore_composer_draft(draft);
                self.focus = Focus::Composer;
            } else if previous != draft {
                self.restore_failed_composer_draft(draft);
            }
            draft = self.current_composer_draft();
        } else if let Some(saved) = self.draft_store.get(slot)
            && !saved.is_empty()
            && *saved != draft
        {
            // Switching sessions while the request is pending must neither
            // overwrite the new composer nor discard the old session's draft.
            draft.document.0.push(agena_domain::ComposerNode::Text {
                text: "\n\n".to_owned(),
            });
            draft.document.0.extend(saved.document.0.iter().cloned());
        }
        self.set_draft_for_slot(slot, draft);
        self.persist_draft_store_with_feedback(true);
    }

    pub(crate) fn handle_session_execution_updated(
        &mut self,
        session_id: i64,
        execution: SessionExecutionResource,
        refresh: bool,
    ) {
        let transcript_is_target = self.transcript.session_id == Some(session_id);
        if transcript_is_target && self.apply_transcript_execution(execution) {
            self.sync_pending_interactive_after_execution(session_id);
            self.sync_session_list_selection_to_current_execution();
        }
        if refresh && transcript_is_target {
            self.request_refresh(session_id, true);
        }
        self.request_sessions(false);
    }

    pub(crate) fn handle_session_continued(
        &mut self,
        session_id: i64,
        operation: RunOperation,
        result: UiResult<SessionExecutionResource>,
    ) {
        self.finish_run_operation(RunActivityTarget::Session(session_id), operation);
        match result {
            Ok(execution) => {
                self.handle_session_execution_updated(session_id, execution, true);
            }
            Err(error) => self.flash_error(error),
        }
    }

    pub(crate) fn handle_session_renamed(
        &mut self,
        session_id: i64,
        result: UiResult<SessionResource>,
    ) {
        match result {
            Ok(mut session) => {
                self.session_mark_writes.project(&mut session);
                self.sessions
                    .replace_item(agena_tui_session::session_list::SessionListItem {
                        session_id: session.id,
                        parent_session_id: session.parent_id,
                        title: session.title.clone(),
                        favorite: session.favorite,
                        updated_at_millis: session.updated_at.timestamp_millis(),
                    });
                if self.transcript.session_id == Some(session_id) {
                    self.transcript.session_title = session.title.clone();
                    if let Some(execution) = self.transcript.execution.as_mut() {
                        execution.session.title = session.title.clone();
                    }
                }
                self.request_sessions(false);
                self.flash_success(self.i18n.text_args(
                    "flash-session-renamed",
                    &agena_tui::fl_args!("title" => session.title),
                ));
                self.overlay = None;
            }
            Err(error) => self.flash_error(error),
        }
    }
}
use crate::{
    App, AppMessage, ComposerDraft, DraftSlot, RunActivityTarget, RunOperation, RunOptionsState,
    SessionExecutionResource, SessionLoadScope, SessionRefresh, SessionResource, UiResult,
    execution_update_is_stale,
};
use agena_tui::main_focus::Focus;
