//! Session lifecycle, transcript paging, interactive turns, and live event subscriptions.

use agena_api::{
    commands::{
        Command, CommandResult, ForkSessionParams, RewindSessionParams, UpdateSessionParams,
    },
    pagination::PaginatedResponse,
    queries::{GetSessionParams, ListSessionsParams, Query, QueryResult},
    resource::{
        PermissionReply, RunOptions, SessionExecutionResource, SessionOverviewResource,
        SessionResource, UserInputReply,
    },
};
use agena_client::SubscriptionEvent;
use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;

use super::{
    LiveEvent, SESSION_TRANSCRIPT_PAGE_SIZE, SessionRefresh, SessionStateWithTranscriptPage,
    SessionTranscriptPage, TRANSCRIPT_PART_PAGE_SIZE, TuiBackend,
    image_localization::strip_server_localization_metadata,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSubscriptionDispatch {
    Ignore,
    RefreshPluginRuntime,
    Emit { refresh_plugin_presentation: bool },
}

fn classify_session_subscription_event(
    event: &SubscriptionEvent,
    session_id: i64,
) -> SessionSubscriptionDispatch {
    match event {
        SubscriptionEvent::Content(_) => SessionSubscriptionDispatch::Ignore,
        SubscriptionEvent::SessionChanged(change) => {
            if change.session_id() != session_id {
                return SessionSubscriptionDispatch::Ignore;
            }
            let refresh_plugin_presentation = matches!(
                change,
                agena_api::live::SessionChangeResource::PartAdded { part, .. }
                    | agena_api::live::SessionChangeResource::PartUpdated { part, .. }
                    if part.is_message_boundary()
            );
            SessionSubscriptionDispatch::Emit {
                refresh_plugin_presentation,
            }
        }
        SubscriptionEvent::RuntimeSignal(signal) => match signal.session_id {
            None if signal.kind == "tool_registry_changed" => {
                SessionSubscriptionDispatch::RefreshPluginRuntime
            }
            None if signal.kind == "plugin"
                && signal
                    .payload
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    == Some("attention.changed") =>
            {
                // Attention can belong to any session. Refresh the shared
                // plugin queue and wake the TUI after the producer published it.
                SessionSubscriptionDispatch::Emit {
                    refresh_plugin_presentation: true,
                }
            }
            None => SessionSubscriptionDispatch::Ignore,
            Some(signal_session_id) if signal_session_id != session_id => {
                SessionSubscriptionDispatch::Ignore
            }
            Some(_) => SessionSubscriptionDispatch::Emit {
                refresh_plugin_presentation: signal.kind == "plugin",
            },
        },
        SubscriptionEvent::Lagged(_) => SessionSubscriptionDispatch::Emit {
            refresh_plugin_presentation: true,
        },
    }
}

#[cfg(test)]
mod notification_dispatch_tests {
    use super::*;

    #[test]
    fn retained_notification_history_does_not_realert_after_more_than_sixty_four_events() {
        let mut state = crate::app_types::TerminalIntegrationState::default();
        for index in 0..1024 {
            assert!(
                state.notify_consumed_once(&format!("agena.notifications:execution:{index}:1"))
            );
        }
        // A reloaded host replays its bounded recent history, including
        // identical summaries from many distinct completed executions.
        for index in 512..1024 {
            assert!(
                !state.notify_consumed_once(&format!("agena.notifications:execution:{index}:1"))
            );
        }
    }

    #[test]
    fn global_attention_invalidation_refreshes_the_plugin_queue_for_any_open_session() {
        let event = SubscriptionEvent::RuntimeSignal(agena_api::live::RuntimeSignalResource {
            kind: "plugin".into(),
            session_id: None,
            payload: serde_json::json!({"kind": "attention.changed"}),
        });
        assert_eq!(
            classify_session_subscription_event(&event, 7),
            SessionSubscriptionDispatch::Emit {
                refresh_plugin_presentation: true
            }
        );
    }

    #[test]
    fn unrelated_global_plugin_signals_do_not_refresh_the_session() {
        let event = SubscriptionEvent::RuntimeSignal(agena_api::live::RuntimeSignalResource {
            kind: "plugin".into(),
            session_id: None,
            payload: serde_json::json!({"kind": "unrelated"}),
        });
        assert_eq!(
            classify_session_subscription_event(&event, 7),
            SessionSubscriptionDispatch::Ignore
        );
    }
}

impl TuiBackend {
    pub async fn session_overview(
        &self,
        workspace_id: Option<i64>,
        recent_limit: u64,
    ) -> Result<SessionOverviewResource> {
        Ok(self
            .client()
            .session_overview(workspace_id.or(Some(self.inner.workspace_id)), recent_limit)
            .await?)
    }

    pub async fn list_workspace_sessions(&self, roots_only: bool) -> Result<Vec<SessionResource>> {
        let page = self
            .list_sessions(ListSessionsParams {
                workspace_id: Some(self.inner.workspace_id),
                roots: roots_only,
                exclude_subagents: true,
                limit: Some(200),
                ..Default::default()
            })
            .await?;
        Ok(page.items)
    }

    pub async fn list_workspace_sessions_page(
        &self,
        roots_only: bool,
        exclude_subagents: bool,
        search: Option<&str>,
        cursor: Option<String>,
        limit: u64,
    ) -> Result<PaginatedResponse<SessionResource>> {
        self.list_sessions(ListSessionsParams {
            workspace_id: Some(self.inner.workspace_id),
            roots: roots_only,
            exclude_subagents,
            search: search.map(str::to_owned),
            cursor,
            limit: Some(limit),
            ..Default::default()
        })
        .await
    }

    pub async fn list_child_sessions(&self, parent_id: i64) -> Result<Vec<SessionResource>> {
        Ok(self
            .list_sessions(ListSessionsParams {
                parent_id: Some(parent_id),
                limit: Some(200),
                ..Default::default()
            })
            .await?
            .items)
    }

    pub async fn list_session_subtree(&self, session_id: i64) -> Result<Vec<SessionResource>> {
        let mut cursor = self.get_session(session_id).await?;
        while let Some(parent_id) = cursor.parent_id {
            cursor = self.get_session(parent_id).await?;
        }
        let result = self
            .client()
            .command(Command::ListSessionTree(
                agena_api::commands::ListSessionTreeParams { root_id: cursor.id },
            ))
            .await?;
        let CommandResult::SessionTree(items) = result else {
            bail!("server returned the wrong session-tree result");
        };
        Ok(items)
    }

    pub async fn rename_session(&self, session_id: i64, title: String) -> Result<SessionResource> {
        let result = self
            .client()
            .command(Command::UpdateSession(UpdateSessionParams {
                session_id,
                title,
                expected_version: None,
            }))
            .await?;
        let CommandResult::Session(session) = result else {
            bail!("server returned the wrong session-update result");
        };
        Ok(session)
    }

    pub async fn set_session_prompts(
        &self,
        session_id: i64,
        prompts: Option<agena_prompt_layers::PromptLayer>,
    ) -> Result<SessionResource> {
        Ok(self
            .client()
            .set_session_prompts(session_id, prompts)
            .await?)
    }

    pub async fn session_prompt_preview(
        &self,
        session_id: i64,
    ) -> Result<agena_prompt_layers::PromptResolution> {
        Ok(self.client().session_prompt_preview(session_id).await?)
    }

    pub async fn set_session_favorite(
        &self,
        session_id: i64,
        favorite: bool,
    ) -> Result<SessionResource> {
        Ok(self
            .client()
            .set_session_favorite(session_id, favorite)
            .await?)
    }

    pub async fn create_session(
        &self,
        title: String,
        parent_id: Option<i64>,
    ) -> Result<SessionResource> {
        Ok(self
            .client()
            .create_session_with_auto_title(self.inner.workspace_id, title, parent_id, true)
            .await?)
    }

    pub async fn get_session_state(&self, session_id: i64) -> Result<SessionExecutionResource> {
        Ok(self
            .get_session_state_with_transcript_page(session_id)
            .await?
            .execution)
    }

    pub(crate) async fn get_session_state_with_transcript_page(
        &self,
        session_id: i64,
    ) -> Result<SessionStateWithTranscriptPage> {
        self.transcript_page_with_execution(session_id, None)
            .await
            .context("failed to load session state")
    }

    async fn transcript_page_with_execution(
        &self,
        session_id: i64,
        mut initial: Option<SessionExecutionResource>,
    ) -> Result<SessionStateWithTranscriptPage> {
        // `/state` is an execution shell. Load only the newest bounded
        // run windows separately. Disclosure and role grouping are local.
        let mut attempts = 0;
        let mut retained_parts = std::collections::BTreeMap::new();
        let (mut execution, page_resource, needs_reconciliation) = loop {
            let (execution, page) = tokio::try_join!(
                async {
                    if let Some(execution) = initial.take() {
                        Ok(execution)
                    } else {
                        self.client()
                            .get_session_state_validated(session_id, attempts > 0)
                            .await
                    }
                },
                self.client().session_run_window(
                    session_id,
                    SESSION_TRANSCRIPT_PAGE_SIZE,
                    TRANSCRIPT_PART_PAGE_SIZE,
                    None
                ),
            )?;
            for part in execution.parts.iter().chain(&page.parts) {
                let mut part = part.clone();
                // Merge logic reads local preview provenance, so discard any
                // server claim before the first merge, not only before render.
                strip_server_localization_metadata(&mut part.content);
                if let Some(previous) = retained_parts.get(&part.part_id) {
                    crate::transcript_state::merge_part_snapshot(previous, &mut part);
                }
                retained_parts.insert(part.part_id, part);
            }
            if execution.session.version == page.version {
                break (execution, page, false);
            }
            attempts += 1;
            if attempts >= 3 {
                // Streaming can advance on every read. The returned parts
                // remain useful by identity and revision; show them now and
                // request another bounded refresh for the state/page boundary.
                break (execution, page, true);
            }
        };
        // Queued input is outside the conversational run window. Read the
        // backend queue head explicitly for the footer, without paging past
        // the active reply or loading the whole queue's documents.
        if let Some(head) = execution.queued_messages.first()
            && !retained_parts.contains_key(&head.message_id)
        {
            let queued = self
                .client()
                .session_parts_by_ids(session_id, &[head.message_id])
                .await?;
            for part in queued.parts {
                retained_parts.insert(part.part_id, part);
            }
        }
        let folds = agena_tui_transcript::folds_from_run_window(&page_resource);
        let mut page = SessionTranscriptPage {
            parts: page_resource.parts,
            folds,
            next_cursor: page_resource.page.next_cursor,
            has_more: page_resource.page.has_more,
        };
        // The shell can carry pending owners outside the paged tail; command
        // responses can also contain useful committed parts. Preserve both.
        execution.parts = retained_parts.into_values().collect();
        self.localize_workspace_images(&mut execution).await;
        page.parts = execution.parts.clone();
        Ok(SessionStateWithTranscriptPage {
            execution,
            page,
            needs_reconciliation,
        })
    }

    pub(crate) async fn list_session_transcript_page(
        &self,
        session_id: i64,
        limit: u64,
        cursor: &str,
    ) -> Result<SessionTranscriptPage> {
        self.list_session_transcript_page_until(session_id, limit, cursor, None, None)
            .await
    }

    pub(crate) async fn list_session_transcript_page_until(
        &self,
        session_id: i64,
        limit: u64,
        cursor: &str,
        until_part_id: Option<i64>,
        until_user_message_ordinal: Option<u64>,
    ) -> Result<SessionTranscriptPage> {
        let page_resource = self
            .client()
            .session_run_window_until(
                session_id,
                limit,
                TRANSCRIPT_PART_PAGE_SIZE,
                Some(cursor),
                until_part_id,
                until_user_message_ordinal,
            )
            .await?;
        let folds = agena_tui_transcript::folds_from_run_window(&page_resource);
        let mut page = SessionTranscriptPage {
            parts: page_resource.parts,
            folds,
            next_cursor: page_resource.page.next_cursor,
            has_more: page_resource.page.has_more,
        };
        self.localize_workspace_image_parts(session_id, &mut page.parts)
            .await;
        Ok(page)
    }

    pub(crate) async fn list_session_transcript_fold_page(
        &self,
        session_id: i64,
        run_ids: &[i64],
        limit: u64,
        cursor: &str,
    ) -> Result<SessionTranscriptPage> {
        let page_resource = self
            .client()
            .session_run_parts_window(session_id, run_ids, limit, Some(cursor))
            .await?;
        let folds = agena_tui_transcript::folds_from_run_window(&page_resource);
        let mut page = SessionTranscriptPage {
            parts: page_resource.parts,
            folds,
            next_cursor: page_resource.page.next_cursor,
            has_more: page_resource.page.has_more,
        };
        self.localize_workspace_image_parts(session_id, &mut page.parts)
            .await;
        Ok(page)
    }

    pub async fn list_session_parts(
        &self,
        session_id: i64,
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource> {
        let mut page = self
            .client()
            .session_parts_page(session_id, limit, cursor)
            .await?;
        for part in &mut page.parts {
            strip_server_localization_metadata(&mut part.content);
        }
        Ok(page)
    }

    pub(crate) async fn get_tool_detail(
        &self,
        session_id: i64,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
    ) -> Result<agena_api::live::ToolDetailResource> {
        let mut detail = self
            .client()
            .session_tool_detail(session_id, part_id, section)
            .await
            .context("failed to load tool detail")?;
        anyhow::ensure!(
            detail.part_id == part_id && detail.section == section,
            "the server returned a different tool detail section"
        );
        self.localize_tool_detail_images(session_id, &mut detail)
            .await;
        Ok(detail)
    }

    pub async fn refresh_session(
        &self,
        session_id: i64,
        after_seq: Option<i64>,
        force: bool,
    ) -> Result<SessionRefresh> {
        let mut execution = self
            .client()
            .get_session_state_validated(session_id, force)
            .await?;
        for part in &mut execution.parts {
            strip_server_localization_metadata(&mut part.content);
        }
        if !force && after_seq.is_some() && execution.latest_event_seq == after_seq {
            return Ok(SessionRefresh {
                execution_only: Some(execution),
                reconciled_parts: None,
                reconciliation_error: None,
                latest_event_seq: after_seq,
                event_count: 0,
                snapshot: None,
            });
        }
        let snapshot = self
            .transcript_page_with_execution(session_id, Some(execution))
            .await?;
        let latest_event_seq = snapshot.execution.latest_event_seq;
        let event_count = after_seq
            .zip(latest_event_seq)
            .map(|(after, current)| current.saturating_sub(after).clamp(0, 256) as usize)
            .unwrap_or(0);
        Ok(SessionRefresh {
            execution_only: None,
            reconciled_parts: None,
            reconciliation_error: None,
            latest_event_seq,
            event_count,
            snapshot: Some(snapshot),
        })
    }

    pub async fn submit_document(
        &self,
        session_id: i64,
        document: agena_domain::ComposerDocument,
        options: RunOptions,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .submit_message(agena_api::commands::SubmitRunParams {
                session_id,
                options,
                document,
            })
            .await
            .context("failed to submit user message")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn steer_document(
        &self,
        session_id: i64,
        document: agena_domain::ComposerDocument,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .steer_input(session_id, document)
            .await
            .context("failed to steer active session")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn continue_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .continue_run(session_id, options)
            .await
            .context("failed to continue session")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn compact_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .compact_session(session_id, options)
            .await
            .context("failed to compact session")?;
        Ok(self.localized_execution(execution).await)
    }

    /// Start a conversation over without deleting its stored history.
    pub async fn clear_session(
        &self,
        session_id: i64,
        context_only: bool,
    ) -> Result<agena_api::resource::SessionResource> {
        self.client()
            .clear_session(session_id, context_only)
            .await
            .context("failed to clear session")
    }

    pub async fn update_session_selection(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .update_session_selection(session_id, options)
            .await
            .context("failed to update session model selection")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn cancel_run(
        &self,
        session_id: i64,
        execution_id: Option<agena_domain::ExecutionId>,
    ) -> Result<agena_domain::CancellationOutcome> {
        self.client()
            .cancel_run(session_id, execution_id)
            .await
            .context("failed to cancel active run")
    }

    pub async fn rewind_session_to_message(
        &self,
        session_id: i64,
        at_message_id: i64,
        mode: agena_domain::RewindMode,
    ) -> Result<SessionExecutionResource> {
        let result = self
            .client()
            .command(Command::RewindSession(RewindSessionParams {
                session_id,
                at_message_id,
                mode,
                expected_version: None,
            }))
            .await?;
        let execution = execution_result(result, "session rewind")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn fork_session(
        &self,
        session_id: i64,
        title: Option<String>,
        conversation_mode: Option<agena_domain::ConversationMode>,
    ) -> Result<SessionExecutionResource> {
        let result = self
            .client()
            .command(Command::ForkSession(ForkSessionParams {
                conversation_mode,
                session_id,
                at_message_id: None,
                title,
                expected_version: None,
            }))
            .await
            .context("failed to fork session")?;
        let execution = execution_result(result, "session fork")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn reply_permission(
        &self,
        session_id: i64,
        options: RunOptions,
        reply: PermissionReply,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .reply_permission(agena_api::commands::ReplyPermissionParams {
                session_id,
                options,
                reply,
            })
            .await
            .context("failed to reply to permission request")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn reply_user_input(
        &self,
        session_id: i64,
        options: RunOptions,
        reply: UserInputReply,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .reply_user_input(agena_api::commands::ReplyUserInputParams {
                session_id,
                options,
                reply,
            })
            .await
            .context("failed to submit user input reply")?;
        Ok(self.localized_execution(execution).await)
    }

    pub async fn mark_interactive_request_presented(
        &self,
        session_id: i64,
        request_id: String,
    ) -> Result<SessionExecutionResource> {
        let execution = self
            .client()
            .mark_interactive_request_presented(session_id, request_id.as_str())
            .await
            .context("failed to mark interactive request presented")?;
        Ok(self.localized_execution(execution).await)
    }

    /// Start a session-scoped invalidation stream. Establishing the remote SSE
    /// stream happens inside the spawned task so the synchronous TUI event
    /// handler never blocks. Any event causes snapshot convergence; lag and
    /// transport closure are also surfaced as forced refreshes.
    pub fn subscribe_session_events(&self, session_id: i64) -> mpsc::Receiver<LiveEvent> {
        let backend = self.clone();
        let client = self.client().clone();
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                // The global feed is a project-list feed: it deliberately
                // excludes workspace-free Bot conversations. Subscribe to the
                // actual conversation before reading its snapshot. The server
                // also forwards global attention/tool-registry invalidations.
                let mut subscription = match tokio::select! {
                    _ = tx.closed() => return,
                    result = client.stream_changes(agena_api::Scope::Session { session_id }) => result,
                } {
                    Ok(subscription) => subscription,
                    Err(error) => {
                        tracing::warn!(
                            session_id,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to establish the TUI session event subscription",
                                &error,
                            ),
                            "TUI session event subscription failed; scheduling convergence retry"
                        );
                        if tx
                            .send(LiveEvent {
                                part_update: None,
                                session_deleted: false,
                                snapshot: None,
                                force_refresh: true,
                                ..crate::LiveEvent::default()
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                        tokio::select! {
                            _ = tx.closed() => return,
                            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                        }
                        continue;
                    }
                };
                let snapshot = match tokio::select! {
                    _ = tx.closed() => return,
                    result = backend.get_session_state_with_transcript_page(session_id) => result,
                } {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        if error
                            .downcast_ref::<agena_client::ClientError>()
                            .and_then(|error| error.problem())
                            .is_some_and(|problem| {
                                problem.category == agena_failure::FailureCategory::NotFound
                            })
                        {
                            let _ = tx
                                .send(LiveEvent {
                                    part_update: None,
                                    session_deleted: true,
                                    snapshot: None,
                                    force_refresh: false,
                                    ..crate::LiveEvent::default()
                                })
                                .await;
                            return;
                        }
                        tracing::warn!(
                            session_id,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to load the TUI session snapshot after subscribing",
                                error.as_ref(),
                            ),
                            "TUI session snapshot load failed; scheduling convergence retry"
                        );
                        drop(subscription);
                        if tx
                            .send(LiveEvent {
                                part_update: None,
                                session_deleted: false,
                                snapshot: None,
                                force_refresh: true,
                                ..crate::LiveEvent::default()
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                        tokio::select! {
                            _ = tx.closed() => return,
                            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                        }
                        continue;
                    }
                };
                if tx
                    .send(LiveEvent {
                        part_update: None,
                        session_deleted: false,
                        snapshot: Some(snapshot),
                        force_refresh: false,
                        ..crate::LiveEvent::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                while let Some(item) = tokio::select! {
                    _ = tx.closed() => None,
                    item = subscription.recv() => item,
                } {
                    if let Ok(SubscriptionEvent::RuntimeSignal(signal)) = &item
                        && signal.session_id == Some(session_id)
                    {
                        if signal.kind == "schedule_changed" {
                            if tx
                                .send(LiveEvent {
                                    schedules_changed: true,
                                    ..LiveEvent::default()
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                            continue;
                        }
                        let incremental = if signal.kind == "external_agent_state_changed" {
                            Some(LiveEvent {
                                plan_changed: true,
                                state_changed: true,
                                ..LiveEvent::default()
                            })
                        } else if signal.kind == "plugin"
                            && signal
                                .payload
                                .get("kind")
                                .and_then(serde_json::Value::as_str)
                                == Some("plan.changed")
                        {
                            Some(LiveEvent {
                                plan_changed: true,
                                ..LiveEvent::default()
                            })
                        } else {
                            None
                        };
                        if let Some(live) = incremental {
                            if tx.send(live).await.is_err() {
                                return;
                            }
                            continue;
                        }
                    }
                    let reconnect = item
                        .as_ref()
                        .map_or(true, |event| matches!(event, SubscriptionEvent::Lagged(_)));
                    if matches!(&item, Ok(SubscriptionEvent::SessionChanged(agena_api::live::SessionChangeResource::SessionDeleted { session_id: deleted_id, .. })) if *deleted_id == session_id)
                    {
                        let _ = tx
                            .send(LiveEvent {
                                part_update: None,
                                session_deleted: true,
                                snapshot: None,
                                force_refresh: false,
                                ..crate::LiveEvent::default()
                            })
                            .await;
                        return;
                    }
                    if let Ok(SubscriptionEvent::SessionChanged(
                        agena_api::live::SessionChangeResource::PartUpdated {
                            session_id: origin,
                            part,
                        },
                    )) = &item
                        && (!part.is_message_boundary() || *origin != session_id)
                    {
                        let mut part = *part.clone();
                        // Even a forwarded event for another session must
                        // never carry server-asserted client provenance.
                        strip_server_localization_metadata(&mut part.content);
                        if *origin == session_id {
                            // A completed tool arrives as an incremental part,
                            // without a snapshot reload. Resolve its server
                            // attachments through the same authenticated API
                            // used when opening history.
                            tokio::select! {
                                _ = tx.closed() => return,
                                _ = backend.localize_workspace_image_parts(
                                    session_id,
                                    std::slice::from_mut(&mut part),
                                ) => {},
                            }
                        }
                        if tx
                            .send(LiveEvent {
                                part_update: Some((*origin, part)),
                                session_deleted: false,
                                snapshot: None,
                                force_refresh: false,
                                ..crate::LiveEvent::default()
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    let (force_refresh, refresh_plugin_presentation) = match item.as_ref() {
                        Err(error) => {
                            tracing::warn!(
                                session_id,
                                diagnostic = %error.operator_diagnostic(),
                                "TUI session event stream yielded a transport failure; reconnecting"
                            );
                            (true, true)
                        }
                        Ok(event) => match classify_session_subscription_event(event, session_id) {
                            SessionSubscriptionDispatch::Ignore => continue,
                            SessionSubscriptionDispatch::RefreshPluginRuntime => {
                                if let Err(error) = backend.refresh_plugin_runtime_snapshot().await
                                {
                                    tracing::warn!(
                                        diagnostic = %agena_failure::diagnostic::format_error_chain(error.as_ref()),
                                        "failed to refresh the TUI plugin runtime snapshot after a runtime signal"
                                    );
                                }
                                continue;
                            }
                            SessionSubscriptionDispatch::Emit {
                                refresh_plugin_presentation,
                            } => (
                                matches!(
                                    event,
                                    SubscriptionEvent::Lagged(_)
                                        | SubscriptionEvent::SessionChanged(
                                            agena_api::live::SessionChangeResource::PartRemoved { .. }
                                        )
                                ),
                                refresh_plugin_presentation,
                            ),
                        },
                    };
                    if refresh_plugin_presentation
                        && let Err(error) = backend.refresh_plugin_presentation_snapshot().await
                    {
                        tracing::warn!(
                            diagnostic = %agena_failure::diagnostic::format_error_chain(error.as_ref()),
                            "failed to refresh the TUI plugin presentation snapshot after a session event"
                        );
                    }
                    if tx
                        .send(LiveEvent {
                            part_update: None,
                            session_deleted: false,
                            snapshot: None,
                            force_refresh,
                            ..LiveEvent::default()
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if reconnect {
                        break;
                    }
                }
                // A closed/lagged stream is not replayable. Invalidate,
                // then establish a fresh subscribe-before-snapshot pair.
                if tx
                    .send(LiveEvent {
                        part_update: None,
                        session_deleted: false,
                        snapshot: None,
                        force_refresh: true,
                        ..crate::LiveEvent::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {}
                }
            }
        });
        rx
    }

    pub(crate) async fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> Result<PaginatedResponse<SessionResource>> {
        let result = self
            .client()
            .query_revalidated(Query::ListSessions(params))
            .await?;
        let QueryResult::Sessions(page) = result else {
            bail!("server returned the wrong session-list result");
        };
        Ok(page)
    }

    pub(super) async fn get_session(&self, session_id: i64) -> Result<SessionResource> {
        let result = self
            .client()
            .query(Query::GetSession(GetSessionParams { session_id }))
            .await?;
        let QueryResult::Session(session) = result else {
            bail!("server returned the wrong session result");
        };
        Ok(session)
    }
}

fn execution_result(result: CommandResult, operation: &str) -> Result<SessionExecutionResource> {
    let CommandResult::Execution(execution) = result else {
        bail!("server returned the wrong result for {operation}");
    };
    Ok(execution)
}
