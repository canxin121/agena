use super::super::kernel::{KernelRoundOutcome, KernelRoundRequest, KernelRoundRun};
use super::super::processor::completion_terminal_error;
use super::*;
use agena_domain::text::truncate_head_tail_bytes;
use agena_domain::{PermissionAction, PermissionDecision, Role, ToolInvocation};
use agena_provider::{CompletionFinishReason, CompletionUsage, ResponsesApiRequestMetadata};
use agena_storage::kernel::RoundHandle;
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};

const CLASSIFIER_HISTORY_BYTES: usize = 16 * 1024;
const CLASSIFIER_HISTORY_OMISSION: &str = "[Earlier conversation history omitted.]\n";
const CLASSIFIER_ENTRY_OMISSION: &str = "\n[Conversation entry truncated.]\n";

struct ClassifierHistoryEntry {
    user: bool,
    text: String,
}

fn classifier_transcript(entries: Vec<ClassifierHistoryEntry>, mut omitted: bool) -> String {
    let needs_omission_space = omitted
        || entries.iter().map(|entry| entry.text.len()).sum::<usize>() > CLASSIFIER_HISTORY_BYTES;
    let mut remaining = CLASSIFIER_HISTORY_BYTES
        - if needs_omission_space {
            CLASSIFIER_HISTORY_OMISSION.len()
        } else {
            0
        };
    // Notices and checkpoints can arrive after a user message. Reserve space
    // for that instruction before admitting any of the newer entries.
    let newest_user = entries.iter().position(|entry| entry.user);
    let mut user_reserve = newest_user.map_or(0, |index| entries[index].text.len().min(remaining));
    let mut selected = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        if newest_user == Some(index) {
            user_reserve = 0;
        }
        let available = remaining - user_reserve;
        let text = if entry.text.len() <= available {
            entry.text
        } else if (index == 0 || newest_user == Some(index))
            && available > CLASSIFIER_ENTRY_OMISSION.len()
        {
            truncate_head_tail_bytes(&entry.text, available, 2, 3, CLASSIFIER_ENTRY_OMISSION).text
        } else {
            omitted = true;
            if user_reserve == 0 {
                break;
            }
            continue;
        };
        remaining -= text.len();
        selected.push(text);
    }
    let mut transcript = String::new();
    if omitted && !selected.is_empty() {
        transcript.push_str(CLASSIFIER_HISTORY_OMISSION);
    }
    for text in selected.into_iter().rev() {
        transcript.push_str(&text);
    }
    transcript
}

fn classifier_user_text(payload: &EntryPayload) -> Option<String> {
    let EntryPayload::User {
        document,
        author,
        origin,
        ..
    } = payload
    else {
        return None;
    };
    let mut text = String::new();
    if let Some(line) =
        crate::session::kernel::input::message_source_line(author.as_ref(), origin.as_ref())
    {
        text.push_str(&line);
        text.push('\n');
    }
    let mut has_user_text = false;
    for node in &document.0 {
        if let ComposerNode::Text { text: part } = node {
            has_user_text |= !part.trim().is_empty();
            text.push_str(part);
            text.push('\n');
        }
    }
    has_user_text.then_some(text)
}

fn classifier_checkpoint_text(summary: &str) -> Option<String> {
    (!summary.trim().is_empty())
        .then(|| format!("[Conversation checkpoint]\n{summary}\n[/Conversation checkpoint]\n"))
}

enum DriveExit {
    Settled,
    QueuePaused,
}

impl SessionManager {
    pub(super) fn reserve_execution(&self) -> Result<OwnedSemaphorePermit, AppError> {
        if self.shutdown.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        self.admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| AppError::Config("the execution queue is full".into()))
    }
    pub(super) async fn supervise(
        &self,
        execution: ExecutionView,
        options: SessionRunOptions,
        compact: bool,
        permit: OwnedSemaphorePermit,
    ) -> Result<Arc<RunControl>, AppError> {
        self.supervise_with_budget(execution, options, compact, permit, None)
            .await
    }
    pub(super) async fn supervise_with_budget(
        &self,
        execution: ExecutionView,
        options: SessionRunOptions,
        compact: bool,
        permit: OwnedSemaphorePermit,
        budget: Option<AgentBudget>,
    ) -> Result<Arc<RunControl>, AppError> {
        let state = self.state_for_session(execution.session_id).await?;
        self.supervise_with_budget_and_state(execution, options, compact, permit, budget, state)
            .await
    }

    pub(super) async fn supervise_with_budget_and_state(
        &self,
        execution: ExecutionView,
        options: SessionRunOptions,
        compact: bool,
        permit: OwnedSemaphorePermit,
        budget: Option<AgentBudget>,
        state: Arc<ExecutionState>,
    ) -> Result<Arc<RunControl>, AppError> {
        let compact = compact || execution.purpose == ExecutionPurpose::Compaction;
        let external_agent = self.external_agent(execution.session_id).await?;
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(run) = active.get(&execution.id)
            && run.generation >= execution.generation
        {
            return Ok(run.clone());
        }
        let run = Arc::new(RunControl {
            session: execution.session_id,
            execution: execution.id,
            generation: execution.generation,
            model: options.model.clone(),
            state: state.clone(),
            cancel: self.shutdown.child_token(),
            phase: StdMutex::new(agena_domain::ExecutionPhase::Starting),
            done: Notify::new(),
            budget,
            failure: Default::default(),
            settled: std::sync::atomic::AtomicBool::new(false),
            stream_preempt: std::sync::Mutex::new(None),
        });
        active.insert(execution.id, run.clone());
        let dispatch = self.session_dispatch(run.session);
        let predecessor = {
            let mut tail = dispatch.tail.lock().unwrap_or_else(|p| p.into_inner());
            let predecessor = tail.upgrade();
            *tail = Arc::downgrade(&run);
            predecessor
        };
        drop(active);
        let manager = self.clone();
        let result = run.clone();
        tokio::spawn(async move {
            let _permit = permit;
            // Register the predecessor synchronously, before spawning. Tokio
            // task polling order must not decide which queued message starts.
            if let Some(predecessor) = predecessor {
                predecessor.wait_settled().await;
            }
            let _session = dispatch.execution.lock().await;
            let result = if run.cancel.is_cancelled() {
                Err(AppError::Cancelled)
            } else {
                match std::panic::AssertUnwindSafe(manager.drive_execution(
                    run.clone(),
                    options,
                    compact,
                    state,
                    external_agent.clone(),
                ))
                .catch_unwind()
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        run.cancel.cancel();
                        let command = RequestId::new();
                        let _ = persist(|| {
                            manager
                                .kernel()
                                .sessions
                                .cancel(command, run.session, run.execution)
                        })
                        .await;
                        Err(AppError::Internal(
                            "execution supervisor caught a panic; the attempt has been fenced"
                                .into(),
                        ))
                    }
                }
            };
            // A stop/cancel fences the attempt before the driver observes its
            // token. Any later mutation on that stale scope is an expected
            // cancellation race, not a user-visible session conflict.
            let result = match result {
                Err(AppError::PersistenceConflict(message)) if run.cancel.is_cancelled() => {
                    tracing::debug!(session_id=run.session.get(),execution_id=%run.execution,%message,"attempt mutation raced with cancellation");
                    Err(AppError::Cancelled)
                }
                result => result,
            };
            if let Err(error) = &result
                && !matches!(error, AppError::Cancelled)
            {
                *run.failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(error.failure());
                tracing::error!(session_id=run.session.get(),execution_id=%run.execution,%error,"supervised execution settled with an error");
            }
            let recover_queued = matches!(result, Ok(DriveExit::QueuePaused));
            drop(_session);
            manager
                .retire_supervised_run(&run, _permit, recover_queued)
                .await;
            if external_agent.is_none() {
                manager.schedule_title(run.session);
            }
            if external_agent.is_none() && matches!(result, Ok(DriveExit::Settled)) {
                manager.schedule_memory(run.session, Some(run.execution));
            }
        });
        Ok(result)
    }
    pub(super) fn settle_supervised_run(&self, run: &Arc<RunControl>) {
        // A continuation may commit its next generation before this task has
        // finished settling. Only remove the registration owned by this task.
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if active
            .get(&run.execution)
            .is_some_and(|current| Arc::ptr_eq(current, run))
        {
            active.remove(&run.execution);
        }
        drop(active);
        run.settled
            .store(true, std::sync::atomic::Ordering::Release);
        run.done.notify_waiters();
    }
    pub(super) fn retire_supervised_run<'a>(
        &'a self,
        run: &'a Arc<RunControl>,
        permit: OwnedSemaphorePermit,
        recover_queued: bool,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        async move {
            self.settle_supervised_run(run);
            drop(permit);
            if !recover_queued || self.shutdown.is_cancelled() {
                return;
            }
            // Resume may have observed this registration after the writer
            // rejected its paused claim. Retire and release admission before
            // sharing resume's lock; either side can then register the queue.
            let dispatch = self.session_dispatch(run.session);
            let _submission = dispatch.submission.lock().await;
            if let Err(error) = self.restore_queued_executions(run.session).await {
                tracing::warn!(session_id = run.session.get(), %error,
                    "queued input recovery after paused supervision was deferred");
            }
            drop(_submission);
            if matches!(
                self.external_agent(run.session).await,
                Ok(Some(agena_domain::ExternalAgent::Antigravity))
            ) {
                let manager = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = manager.recover_background_deliveries(64).await {
                        tracing::debug!(%error, "deferred Antigravity background delivery wakeup");
                    }
                });
            }
        }
        .boxed()
    }
    /// Preserve the host-verified identity on the entry, not in the user's text.
    pub(super) async fn submit(
        &self,
        request: crate::SessionUserRunRequest,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        let author = request.author;
        let origin = request.origin;
        let permit = self.reserve_execution()?;
        let manager = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = async {
                let session = session_id(request.run.session_id)?;
                let dispatch = manager.session_dispatch(session);
                // Preparation, commit and supervisor registration form one
                // admission sequence, independently of the running provider.
                let _submission = dispatch.submission.lock().await;
                manager.require_writable_bot_history(session.get()).await?;
                manager.restore_queued_executions(session).await?;
                let state = manager.state_for_session(session).await?;
                let context = manager
                    .execution_context_for_submission(session, &state, author.as_ref())
                    .await?;
                let mut options = request.run.options;
                let external = manager.external_agent(session).await?;
                if let Some(agent) = external.clone() {
                    let config = read_with_busy_retry(session, "external_agent_relation", || {
                        manager.kernel().reader.configuration(session)
                    })
                    .await?;
                    if config.relation_kind == agena_domain::SessionRelationKind::Subagent {
                        return Err(AppError::Config(
                            "ACP subagent sessions are read-only mirrors managed by their parent session.".into(),
                        ));
                    }
                    super::external_agent::require_direct_user(author.as_ref(), origin.as_ref())?;
                    options = SessionRunOptions {
                        system: options.system,
                        ..SessionRunOptions::for_external_agent(agent)
                    };
                } else {
                    manager.prepare_options_for_selection(
                        &context.selection,
                        &mut options,
                        &state,
                    )?;
                }
                let send_id = request
                    .idempotency_key
                    .as_deref()
                    .map(|key| request_key(&format!("send:{}", session.get()), key))
                    .unwrap_or_default();
                let mut document = if external.is_some() {
                    super::external_agent::validate_document(&request.document)?;
                    request.document
                } else {
                    manager
                        .submit_hook(session, request.document, &state)
                        .await?
                };
                let model_context = if external.is_none()
                    && super::mcp_skills::has_mcp_skill_reference(&document)
                {
                    let resource_executor = state.executor.for_session_resource_context(&context);
                    super::mcp_skills::selected_mcp_skill_context(
                        &resource_executor,
                        &mut document,
                        context.owner.is_none() && context.channel_authority.is_none(),
                    )
                    .await?
                } else {
                    Vec::new()
                };
                let media_target = external.clone().map_or(
                    super::media::MediaTarget::Provider(options.model.clone()),
                    super::media::MediaTarget::ExternalAgent,
                );
                let (document, blobs) = manager
                    .prepare_user_media_with_state(
                        session,
                        media_target,
                        document,
                        send_id,
                        state,
                        Some(context),
                    )
                    .await?;
                manager
                    .persist_submission_selection(session.get(), options.clone())
                    .await?;
                let receipt = persist(|| {
                    manager.kernel().sessions.send_user_message(
                        send_id,
                        session,
                        UserMessageInput {
                            document: document.clone(),
                            author: author.clone(),
                            origin: origin.clone(),
                            model_context: model_context.clone(),
                        },
                        &blobs,
                    )
                })
                .await
                .map_err(kernel_error)?;
                let result = execution_outcome(&receipt.value);
                manager
                    .supervise(receipt.value, options, false, permit)
                    .await?;
                if external.is_none() {
                    manager.schedule_title(session);
                }
                Ok(result)
            }
            .await;
            let _ = tx.send(result);
        });
        rx.await
            .map_err(|_| AppError::Internal("submission supervisor stopped before commit".into()))?
    }
    pub(super) async fn submit_hook(
        &self,
        session: SessionId,
        mut document: ComposerDocument,
        state: &ExecutionState,
    ) -> Result<ComposerDocument, AppError> {
        let original = document
            .0
            .iter()
            .filter_map(|node| match node {
                ComposerNode::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if original.is_empty() {
            return Ok(document);
        }
        let updated = state
            .executor
            .plugin_manager()
            .dispatch_user_prompt_submit_cancellable(
                agena_plugin_host::UserPromptSubmitInput {
                    session_id: session.get(),
                    prompt: original.clone(),
                },
                Some(self.shutdown.child_token()),
            )
            .await
            .map_err(|error| {
                AppError::Internal(format!(
                    "prompt blocked by plugin: {}",
                    error.diagnostic_message()
                ))
            })?;
        if updated.prompt != original {
            if updated.prompt.len() > 256 * 1024 {
                return Err(AppError::Config(
                    "rewritten prompt exceeds the input byte budget".into(),
                ));
            }
            let mut placed = false;
            document.0.retain_mut(|node| {
                if let ComposerNode::Text { text } = node {
                    if placed {
                        return false;
                    }
                    *text = updated.prompt.clone();
                    placed = true;
                }
                true
            });
            if !placed {
                document.0.push(ComposerNode::Text {
                    text: updated.prompt,
                });
            }
        }
        Ok(document)
    }

    /// Continues an existing session run to completion using the provided execution request.
    pub fn continue_session(
        &self,
        request: SessionExecutionRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.continue_session_boxed(request))
    }

    async fn continue_session_boxed(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<Session, AppError> {
        let id = request.session_id;
        self.start_continue_session(request).await?;
        self.get_session(id).await
    }
    /// Starts continuing an existing session asynchronously and returns an accepted/completed outcome.
    pub fn start_continue_session(
        &self,
        request: SessionExecutionRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionExecutionCommandOutcome, AppError>>
    {
        Box::pin(self.start_continue_session_boxed(request))
    }

    async fn start_continue_session_boxed(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.start_existing(request, false).await
    }
    /// Runs context compaction on a session to completion.
    pub fn compact_session(
        &self,
        request: SessionExecutionRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.compact_session_boxed(request))
    }

    async fn compact_session_boxed(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<Session, AppError> {
        let session = request.session_id;
        self.start_compact_session(request).await?;
        self.wait_session_idle(session).await;
        self.get_session(session).await
    }
    /// Starts context compaction on a session asynchronously and returns an accepted/completed outcome.
    pub fn start_compact_session(
        &self,
        request: SessionExecutionRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionExecutionCommandOutcome, AppError>>
    {
        Box::pin(self.start_compact_session_boxed(request))
    }

    async fn start_compact_session_boxed(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.start_existing(request, true).await
    }
    async fn start_existing(
        &self,
        request: SessionExecutionRequest,
        compact: bool,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        let permit = self.reserve_execution()?;
        let manager = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = async {
                let session = session_id(request.session_id)?;
                let dispatch = manager.session_dispatch(session);
                let _submission = dispatch.submission.lock().await;
                manager.require_writable_bot_history(session.get()).await?;
                manager.require_writable_session(session).await?;
                if compact && manager.external_agent(session).await?.is_some() {
                    return Err(AppError::Config(
                        "External agent sessions manage their own compaction.".into(),
                    ));
                }
                if !compact {
                    manager.wait_terminal_agent_settlement(session).await?;
                }
                manager.restore_queued_executions(session).await?;
                let mut options = request.options;
                manager.prepare_options(session, &mut options).await?;
                let command = RequestId::new();
                let execution = if compact {
                    persist(|| {
                        manager.kernel().sessions.start_control_execution(
                            command,
                            session,
                            ControlExecutionPurpose::Compaction,
                        )
                    })
                    .await
                } else if let Some(message) = manager.latest_origin_message(session).await? {
                    // Keep the existing generation/retry contract for an
                    // owned request. A control input creates a new continuation
                    // at the current boundary instead of reopening an older
                    // user turn and excluding intervening control responses.
                    persist(|| {
                        manager
                            .kernel()
                            .sessions
                            .continue_execution(command, session, message)
                    })
                    .await
                } else {
                    persist(|| {
                        manager.kernel().sessions.start_control_execution(
                            command,
                            session,
                            ControlExecutionPurpose::Continuation,
                        )
                    })
                    .await
                }
                .map_err(kernel_error)?
                .value;
                let outcome = execution_outcome(&execution);
                manager
                    .supervise(execution, options, compact, permit)
                    .await?;
                Ok(outcome)
            }
            .await;
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| {
            AppError::Internal("continuation supervisor stopped before commit".into())
        })?
    }
    async fn drive_execution(
        &self,
        control: Arc<RunControl>,
        mut options: SessionRunOptions,
        compact: bool,
        state: Arc<ExecutionState>,
        external_agent: Option<agena_domain::ExternalAgent>,
    ) -> Result<DriveExit, AppError> {
        let claim = RequestId::new();
        let attempt = match persist(|| {
            self.kernel().executor.claim_next_generation(
                claim,
                control.session,
                control.execution,
                control.generation,
            )
        })
        .await
        {
            Ok(receipt) => receipt.value,
            // Pausing releases in-memory supervision/admission, but leaves the
            // durable input queued. Explicit resume or recovery registers it
            // again; a paused queue never turns into failed user turns.
            Err(KernelError::QueuePaused) => return Ok(DriveExit::QueuePaused),
            // A blocked FIFO owner still needs to settle, and a newer
            // generation owns its own supervisor. Neither should be claimed
            // or immediately rescheduled by this retiring task.
            Err(KernelError::QueueOutOfOrder | KernelError::StaleAttempt) => {
                return Ok(DriveExit::Settled);
            }
            Err(error) => return Err(kernel_error(error)),
        };
        let _running_guard = self
            .session_dispatch(control.session)
            .register_running(Arc::clone(&control));
        let execution = persist(|| {
            self.kernel()
                .reader
                .execution(control.session, control.execution)
        })
        .await
        .map_err(kernel_error)?;
        let message = execution.message_id;
        if !compact {
            self.capture_turn_checkpoint(control.session, message).await;
        }
        let run_kind = if compact {
            agena_plugin_host::RunKind::Compaction
        } else {
            agena_plugin_host::RunKind::Conversation
        };
        let execution_id = control.execution.to_string();
        state
            .executor
            .plugin_manager()
            .broadcast_pre_run(agena_plugin_host::PreRunInput {
                session_id: control.session.get(),
                model: options.model.model_id.to_string(),
                execution_id: execution_id.clone(),
                kind: run_kind,
            })
            .await;
        let mut completed = false;
        // Provider failures already carry a structured failure on their round.
        // Other stops must persist their own notice below, because the round
        // they follow succeeded.
        let mut structured_round_failure = false;
        let mut independent_agent = None;
        let mut timed_out = false;
        let result=async {
            if let Some(agent) = external_agent {
                self.run_external_agent(agent, &attempt, &execution, control.clone(), state.clone(), options.system.as_deref()).await?;
                completed = true;
                return Ok(());
            }
            if compact {self.perform_compaction(&attempt,&control,&options,&state,None,false).await?;return Ok(());}
            if control.budget.is_none() {
                independent_agent = self.begin_independent_agent_run(&control, execution.generation).await?;
            }
            let agent_budget = control.budget.clone().or_else(|| independent_agent.as_ref().map(|agent| AgentBudget {
                max_tokens: agent.limits.max_tokens,
                max_cost_microusd: agent.limits.max_cost_microusd,
            }));
            let timeout_ms = independent_agent.as_ref().and_then(|agent| agent.limits.timeout_ms);
            let work = async {
            let mut usage=agena_provider::CompletionUsage::default();
            let mut model_error_retries = 0u32;
            let mut follow_ups=0usize;let mut stop_follow_ups=0usize;let mut compactions=0usize;let mut proactive_suppressed=false;
            let mut stop_hook_active = false;
            let mut verification_reminded = false;
            let mut resume_paused_turn = false;
            let mut runaway_guard=super::runaway_guard::RunawayGuard::new();
            let max_turns=match self.execution_context_with_state(control.session, &state).await?.max_turns{Some(0)=>usize::MAX,Some(max)=>max,None=>DEFAULT_MAX_MODEL_TURNS};let mut provider_calls=0usize;let mut graceful_final=false;let mut graceful_final_used=false;
            'turns: loop {
            while provider_calls<max_turns || !graceful_final_used {
                if provider_calls >= max_turns && !graceful_final_used {
                    let budget_error=AppError::ModelTurnBudgetExhausted{max_turns};
                    if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,Some(budget_error.public_message().to_owned())).await?{
                        provider_calls=0;
                        graceful_final_used=false;
                        continue 'turns;
                    }
                    graceful_final_used = true;
                    graceful_final = true;
                    let notice_id = RequestId::new();
                    persist(|| attempt.notice(notice_id, "The model-turn limit has been reached. Do not call tools; summarize the work completed so far and return the final response now.".to_owned())).await.map_err(kernel_error)?;
                }
                if control.cancel.is_cancelled(){return Err(AppError::Cancelled);}
                // A server-tool continuation must end at the paused assistant
                // turn, so defer new deliveries and model changes until it resumes.
                if !resume_paused_turn {
                    self.flush_hook_runs(&attempt,control.session,&state).await?;
                    self.consume_boundary_deliveries(control.session,control.execution,message).await?;
                }
                control.phase(agena_domain::ExecutionPhase::PreparingModel);
                // Configuration changes are read only at a provider boundary;
                // the request's frozen facts and route then stay fixed.
                if !resume_paused_turn {
                    self.prepare_options_with_state(control.session,&mut options,&state).await?;
                }
                if let Some(max)=agent_budget.as_ref().and_then(|b|b.max_tokens){
                    let remaining=max.saturating_sub(usage.total_tokens());if remaining==0{return Err(AppError::AgentBudgetExceeded("the delegated run reached its token budget".into()));}
                    let output=options.max_output_tokens.unwrap_or(u32::MAX).min(remaining.min(u32::MAX as u64) as u32);options.max_output_tokens=Some(output);crate::prompt_budget::align_output_token_overrides(&mut options.request_override,output);
                }
                match self.check_session_tree_budget(control.session, &state.config).await {
                    super::tree_budget::SessionTreeBudgetDecision::Allow => {}
                    super::tree_budget::SessionTreeBudgetDecision::Block(reason) => {
                        return Err(AppError::AgentBudgetExceeded(reason));
                    }
                    super::tree_budget::SessionTreeBudgetDecision::Pause { kind, title, reason } => {
                        tracing::info!(session_id = control.session.get(), kind, %reason, "pausing execution at session tree budget");
                        let executor = state.executor.clone();
                        let input = agena_plugin_host::NotificationInput {
                            kind: kind.into(),
                            session_id: Some(control.session.get()),
                            title: title.into(),
                            message: reason.clone(),
                            payload: serde_json::Value::Null,
                        };
                        executor.plugin_manager().broadcast_notification(input).await;
                        return Err(AppError::AgentBudgetExceeded(reason));
                    }
                }
                let effective_compaction = effective_compaction_policy(&options, &state);
                let round_id=RequestId::new();
                let round=match persist(||attempt.begin_current_round(round_id)).await{
                    Ok(receipt)=>receipt.value,
                    Err(KernelError::Invalid(message)) if !resume_paused_turn&&effective_compaction.enabled&&compactions<4&&(message.contains("prompt exceeds input identity budget")||message.contains("current prompt scan exceeds"))=>{
                        compactions+=1;if self.perform_compaction(&attempt,&control,&options,&state,None,true).await?{continue;}return Err(AppError::Config(message));
                    },Err(error)=>return Err(kernel_error(error)),
                };
                let facts=read_with_busy_retry(control.session,"round_prompt",||round.prompt()).await?;
                let context=self.execution_context_for_execution(control.session,&state,Some(control.execution)).await?;
                let executor=state.executor.for_session_context_async(&context).await.with_cancellation_token(Some(control.cancel.clone()));
                let native=state.providers.native_compaction_enabled(&options.model)?;
                let media_route=state.providers.media_route_binding(&options.model).ok();
                let mut prompt=match self.prompt_hydrator.hydrate_with_route(&self.kernel().reader,facts,&options.model,native,(&executor,media_route.as_deref()),context.conversation.as_ref()).await{
                    Ok(prompt)=>prompt,
                    Err(error @ KernelError::Invalid(_)) if !resume_paused_turn&&effective_compaction.enabled&&compactions<4&&compaction_window_budget_error(&error)=>{
                        let finish=RequestId::new();persist(||round.finish(finish,None,false)).await.map_err(kernel_error)?;
                        compactions+=1;
                        if self.perform_compaction(&attempt,&control,&options,&state,None,true).await?{continue;}
                        return Err(kernel_error(error));
                    }
                    Err(error)=>return Err(kernel_error(error)),
                };
                let bindings=if graceful_final||state.providers.agena_tool_mode(&options.model)?.is_disabled(){Vec::new()}else{agena_tool_api::ToolApiRegistry.definitions()};
                let tools_enabled=!bindings.is_empty();
                let status=read_with_busy_retry(control.session,"prompt_window_status",||self.kernel().reader.prompt_window_status(control.session)).await?;
                let model_scope = options.model.to_string();
                let scope_hash = super::prefix_cache::compute_scope_hash(
                    &model_scope,
                    tools_enabled,
                    options.system.as_deref(),
                );
                let snapshot = if let Some(snapshot) = self
                    .prefix_cache
                    .snapshot_for(control.session, status.generation, scope_hash)
                {
                    snapshot
                } else {
                    let request_layer=super::session_prompt::request_system_layer(options.system.as_deref());
                    let bot_prompt=self.bot_prompt_layer(&context).await?;
                    let prompt_inputs=super::session_prompt::PromptInputs{profile:&context.profile_prompts,project_instructions_on_demand:context.project_instructions_on_demand,preload_skills:&context.preload_skills,assignment:&context.agent_assignment,profile_from_bot:context.profile_from_bot,session:&context.prompts,bot:bot_prompt.as_ref(),request_layer:request_layer.as_ref(),model:&options.model,session_id:control.session.get(),workspace:context.effective_workspace_root.as_ref().map(|path|path.to_string_lossy().into_owned()).unwrap_or_default(),global:context.global,tools_enabled};
                    let resolution=self.session_system_prompt(&executor,&state,&prompt_inputs,context.profile.as_deref()).await?;
                    let mut system_text=resolution.text;
                    state.processor.transform_model_system(
                        control.session.get(),
                        &mut system_text,
                        &resolution.fragments,
                    ).await?;
                    let snapshot = super::prefix_cache::WindowPrefixSnapshot::new(
                        status.generation,
                        scope_hash,
                        system_text,
                        resolution.fragments,
                    );
                    self.prefix_cache
                        .store_snapshot(control.session, snapshot.clone());
                    snapshot
                };
                state.processor.transform_model_messages(
                    control.session.get(),
                    context.effective_workspace_root.as_deref(),
                    prompt.turns_mut(),
                ).await?;
                if let Some(reminder)=self.mcp_app_catalog_reminder(&executor,&control){
                    let already_present=prompt.turns().iter().any(|turn|{
                        turn.parts.iter().any(|part|{
                            matches!(
                                part,
                                agena_provider::CompletionInputPart::Text { text } if text.contains(&reminder)
                            )
                        })
                    });
                    if !self
                        .prefix_cache
                        .mcp_app_catalog_reminded(control.session, status.generation)
                        && !already_present
                    {
                        let notice_id = RequestId::new();
                        if let Err(error) =
                            persist(|| attempt.notice(notice_id, reminder.clone())).await
                        {
                            tracing::warn!(
                                session_id = control.session.get(),
                                execution_id = %control.execution,
                                %error,
                                "could not persist MCP app catalog reminder notice"
                            );
                        }
                        self.prefix_cache
                            .mark_mcp_app_catalog_reminded(control.session, status.generation);
                        prompt.turns_mut().push(agena_provider::CompletionInputRun{
                            role:Role::User,
                            parts:vec![agena_provider::CompletionInputPart::Text{text:reminder}],
                            provider_state:agena_provider::CompletionInputProviderState::default(),
                        });
                    }
                }
                let system=Some(snapshot.system_text.clone());
                let token_estimate=prompt.estimate_tokens(system.as_deref(),&bindings).map_err(kernel_error)?;
                let metadata=state.providers.model_metadata(&options.model).unwrap_or_default();
                let hard_limit=crate::prompt_budget::prompt_token_budget(metadata.limits.context_window_tokens,metadata.limits.max_input_tokens,options.max_output_tokens).map(u64::from);
                if let Some(limit)=hard_limit{
                    let layer_tokens=system.as_deref().map(|text|crate::estimate_prompt_tokens_from_chars(text.chars().count())).unwrap_or(0);
                    if layer_tokens>limit{
                        let contributors=super::session_prompt::prompt_layer_contributors(&snapshot.fragments);
                        let detail=if contributors.is_empty(){String::new()}else{format!("; largest fragments: {}",contributors.join(", "))};
                        return Err(AppError::Config(format!("additional system instructions alone need about {layer_tokens} tokens, but this model's prompt budget is {limit} tokens. Shorten the Bot's instructions, disable some prompt fragments, or choose a model with a larger context window{detail}")));
                    }
                }
                let budget=crate::estimate_auto_compaction_limit_tokens_for_policy(metadata.limits.context_window_tokens,metadata.limits.max_input_tokens,options.max_output_tokens,effective_compaction).unwrap_or_else(||crate::estimate_prompt_tokens_from_chars(state.governor.max_prompt_chars()));
                let policy=compaction_policy_key(&options,&state)?;
                let disabled=status.policy_key.as_deref()==Some(policy.as_str())&&status.auto_compaction_disabled;
                let hard_exceeded=hard_limit.is_some_and(|limit|token_estimate>limit);
                let proactive=effective_compaction.enabled&&!disabled&&!proactive_suppressed&&!resume_paused_turn&&compactions<4&&token_estimate>budget;
                if hard_exceeded||proactive{
                    // The captured round has had no provider effect. End it
                    // before a separate compaction so failed summaries cannot
                    // move its input boundary.
                    let finish=RequestId::new();persist(||round.finish(finish,None,false)).await.map_err(kernel_error)?;
                    if !resume_paused_turn&&effective_compaction.enabled&&!disabled&&compactions<4 {
                        compactions+=1;match self.perform_compaction(&attempt,&control,&options,&state,Some(token_estimate),true).await{
                            Ok(true)=>continue,Ok(false)=>{},Err(AppError::Cancelled)=>return Err(AppError::Cancelled),Err(error)=>tracing::warn!(%error,"automatic compaction did not produce a usable checkpoint"),
                        }
                    }
                    if hard_exceeded{return Err(AppError::PromptBudgetExceeded{session_id:control.session.get(),estimated_tokens:token_estimate,limit_tokens:hard_limit.unwrap_or_default()});}
                    proactive_suppressed=true;continue;
                }
                if let Some(drift)=self.prefix_cache.audit_round(control.session,status.generation,&bindings,system.as_deref(),prompt.turns()){
                    tracing::warn!(session_id=control.session.get(),window_generation=status.generation,?drift,"prompt cache prefix drift detected");
                }
                let mut completion=completion_request(&options,system,Vec::new(),bindings);
                if graceful_final { completion.disable_tools = true; }
                configure_session_completion(&mut completion, &self.kernel_runtime.instance_id, control.session, control.execution, status.generation);
                let (round_cancel, preempt_guard) = control.arm_stream_preempt();
                let request=KernelRoundRequest::new(round,prompt,completion,Some(round_cancel.clone())).map_err(kernel_error)?;
                // Managed image artifacts use the owning workspace root: the
                // session-media download route resolves this same workspace
                // regardless of a child session's effective working directory.
                let workspace_root=self.session_workspace_root_optional(control.session.get()).await?;
                let mut run=state.processor.kernel_round(request,self.kernel().reader.clone(),state.providers.clone(),workspace_root).map_err(kernel_error)?;
                provider_calls+=1;
                control.phase(agena_domain::ExecutionPhase::StreamingModel);
                let model_started = std::time::Instant::now();
                let outcome=self.drive_round(
                    &mut run,
                    state.processor.request_header_hook(control.session.get()),
                    round_cancel.clone(),
                ).await;
                drop(preempt_guard);
                let retry_is_safe = run.retry_is_safe();
                let model_status = match &outcome {
                    Ok(round) if round.cancelled => "cancelled",
                    Ok(round) if round.failure.is_some() => "error",
                    Ok(_) => "completed",
                    Err(_) => "error",
                };
                state.processor.after_model_request(
                    control.session.get(),
                    &options.model,
                    round_id.to_string(),
                    model_status.to_owned(),
                    model_started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    outcome.as_ref().ok()
                        .and_then(|round| round.usage.as_ref())
                        .and_then(|usage| serde_json::to_value(usage).ok()),
                ).await;
                let outcome=outcome.map_err(kernel_error)?;
                // The owned outcome survives the runner. Release its modeled
                // prompt/stream allocations before tools can wait on agents.
                drop(run);
                if outcome.cancelled && !control.cancel.is_cancelled() && round_cancel.is_cancelled() {
                    provider_calls = provider_calls.saturating_sub(1);
                    if graceful_final { graceful_final_used = false; }
                    tracing::info!(
                        session_id = control.session.get(),
                        round_id = %round_id,
                        "in-flight provider stream preempted by steering input; restarting round"
                    );
                    continue;
                }
                if outcome.cancelled || control.cancel.is_cancelled(){return Err(AppError::Cancelled);}
                if let Some(observed)=&outcome.usage {usage.add_assign(observed);}
                self.record_session_tree_usage(control.session, &state.config, outcome.usage.as_ref()).await;
                if let Some(failure)=outcome.failure {
                    match failure.code.as_str() {
                        "provider.context_overflow" => {
                            if !resume_paused_turn && effective_compaction.enabled && !disabled && compactions < 4 {
                                compactions += 1;
                                match self.perform_compaction(&attempt,&control,&options,&state,Some(token_estimate),true).await {
                                    Ok(true) => continue,
                                    Ok(false) => {}
                                    Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                                    Err(error) => tracing::warn!(%error, "context overflow compaction did not produce a usable checkpoint"),
                                }
                            }
                        }
                        "provider.refused" | "provider.authentication_required" => {}
                        _ => {
                            if retry_is_safe && model_error_retries < 2
                                && state.processor.recover_model_request(
                                    control.session.get(),
                                    &options.model,
                                    round_id.to_string(),
                                    failure.user.fallback.clone(),
                                    model_error_retries + 1,
                                ).await
                            {
                                model_error_retries += 1;
                                continue;
                            }
                            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,Some(failure.user.fallback.clone())).await?{continue;}
                        }
                    }
                    structured_round_failure=true;
                    return Err(AppError::ProviderRoundFailed(Box::new(failure)));
                }
                model_error_retries = 0;
                let forced_final = std::mem::take(&mut graceful_final);
                resume_paused_turn = outcome.provider_finish_reason == Some(CompletionFinishReason::PauseTurn);
                if let Some(budget)=&agent_budget
                    && (budget.max_tokens.is_some_and(|max|usage.total_tokens()>=max)||budget.max_cost_microusd.is_some_and(|max|usage.effective_cost_usd()*1_000_000.0>=max as f64)){
                        return Err(AppError::AgentBudgetExceeded("the delegated run reached its token or cost budget".into()));
                }
                if forced_final {
                    let finish=RequestId::new();
                    match persist(||attempt.finish(finish,ExecutionPhase::Succeeded)).await {
                        Ok(_)=>{completed=true;return Ok(());}
                        Err(KernelError::PendingDelivery(execution)) if execution==control.execution=>continue,
                        Err(error)=>return Err(kernel_error(error)),
                    }
                }
                if !outcome.tools.is_empty(){
                    runaway_guard
                        .check_before_batch(outcome.tools.iter().map(|tool| {
                            let label = tool
                                .call
                                .arguments
                                .fields
                                .iter()
                                .find(|field| field.name == "tool")
                                .and_then(|field| match &field.value {
                                    agena_domain::StructuredValue::Text { value } => Some(value.as_str()),
                                    _ => None,
                                })
                                .unwrap_or(super::runaway_guard::protocol_fn_label(tool.call.function));
                            (label, tool.signature.as_str())
                        }))
                        .map_err(|reason| AppError::Config(reason.into()))?;
                    follow_ups=0;
                    control.phase(agena_domain::ExecutionPhase::ExecutingTools);
                    let max=state.config.max_concurrent_tools.max(1);
                    let tools=stream::iter(outcome.tools.into_iter().map(|tool|{
                        let executor=executor.clone();let control=control.clone();let state=state.clone();let model=options.model.clone();
                        async move {self.dispatch_tool_api(tool,executor,control,state,model).await}
                    })).buffer_unordered(max).collect::<Vec<_>>().await;
                    let mut step_outcomes = Vec::with_capacity(tools.len());
                    for result in tools {
                        step_outcomes.push(result?);
                    }
                    if let Some(reminder) = runaway_guard.observe_batch(&step_outcomes) {
                        let notice_id = RequestId::new();
                        persist(|| attempt.notice(notice_id, reminder.clone()))
                            .await
                            .map_err(kernel_error)?;
                    }
                    continue;
                }
                if !outcome.follow_up_requested && outcome.finish_reason!=agena_domain::FinishReason::MaxTokens {
                    let conditions=self.stop_conditions(control.session,&state).await?;
                    let stop=RequestId::new();
                    let decision=persist(||attempt.prepare_stop(stop,conditions.clone())).await.map_err(kernel_error)?.value;
                    match decision {
                        agena_storage::kernel::StopDecision::Continue=>continue,
                        agena_storage::kernel::StopDecision::AwaitingBackground=>{},
                        agena_storage::kernel::StopDecision::Ready=>{
                            if !verification_reminded && tools_enabled && !context.agent_assignment.verification_commands.is_empty() {
                                verification_reminded = true;
                                let can_run_checks = executor.available_execution_tools_async().await
                                    .iter().any(|tool| tool.canonical_name() == "agena.shell.exec");
                                if can_run_checks && self.remind_agent_verification(&attempt,&control,&context.agent_assignment).await? {continue;}
                            }
                            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,None).await?{continue;}
                            self.flush_hook_runs(&attempt,control.session,&state).await?;
                        },
                    }
                    let finish=RequestId::new();
                    match persist(||attempt.finish(finish,ExecutionPhase::Succeeded)).await {
                        Ok(_)=>{completed=true;return Ok(());},
                        Err(KernelError::PendingDelivery(execution)) if execution==control.execution=>continue,
                        Err(error)=>return Err(kernel_error(error)),
                    }
                }
                if outcome.finish_reason == agena_domain::FinishReason::MaxTokens {
                    match crate::session::processor::decide_output_limit_recovery(follow_ups, outcome.incomplete_tool_batch) {
                        crate::session::processor::OutputLimitDecision::Continue(hint) => {
                            let notice_id = RequestId::new();
                            persist(|| attempt.notice(notice_id, hint.to_owned()))
                                .await
                                .map_err(kernel_error)?;
                        }
                        crate::session::processor::OutputLimitDecision::Exhausted => {
                            return Err(AppError::Config(
                                "the model reached the output-limit continuation budget".into(),
                            ));
                        }
                    }
                }
                follow_ups+=1;if follow_ups>=4{return Err(AppError::Config("the model reached the continuation limit".into()));}
            }
            let budget_error=AppError::ModelTurnBudgetExhausted{max_turns};
            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,Some(budget_error.public_message().to_owned())).await?{
                provider_calls=0;
                graceful_final=false;
                graceful_final_used=false;
                continue 'turns;
            }
            return Err(budget_error);
            }
            };
            // Keep the direct-agent settlement identity outside plugin and
            // provider unwind boundaries, so a panic cannot strand Running.
            let work = std::panic::AssertUnwindSafe(work).catch_unwind();
            tokio::pin!(work);
            let outcome = match timeout_ms {
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), &mut work).await {
                    Ok(result) => result,
                    Err(_) => {
                        timed_out = true;
                        // Fence and cancel, then let the provider/tool driver
                        // release its live capabilities before settlement.
                        control.cancel.cancel();
                        self.cancel_execution_with_outcome(control.session.get(), control.execution).await?;
                        work.await
                    }
                },
                None => work.await,
            };
            match outcome {
                Ok(result) => result,
                Err(_) => {
                    control.cancel.cancel();
                    let fence = RequestId::new();
                    persist(|| self.kernel().sessions.cancel(fence, control.session, control.execution)).await.map_err(kernel_error)?;
                    Err(AppError::Internal("execution supervisor caught a panic; the attempt has been fenced".into()))
                }
            }
        }.await;
        let settlement = async {
            if completed {
                self.finish_independent_agent_run(&control, independent_agent, timed_out, &result)
                    .await?;
                return result.map(|()| DriveExit::Settled);
            }
            let phase =
                if control.cancel.is_cancelled() || matches!(result, Err(AppError::Cancelled)) {
                    ExecutionPhase::Cancelled
                } else if result.is_ok() {
                    ExecutionPhase::Succeeded
                } else {
                    ExecutionPhase::Failed
                };
            // Keep manager-level failure reasons durable and user-visible. The
            // notice is written while the attempt is still running, then projected
            // as an `error` part on read. Provider-round failures already have a
            // structured failure and are projected from that round instead.
            if phase == ExecutionPhase::Failed
                && !structured_round_failure
                && let Err(error) = &result
            {
                match agena_runtime_contracts::part_content::failure_notice_text(&error.failure()) {
                    Ok(text) => {
                        if let Err(error) =
                            persist(|| attempt.notice(RequestId::new(), text.clone())).await
                        {
                            tracing::warn!(
                                session_id = control.session.get(),
                                execution_id = %control.execution,
                                %error,
                                "could not persist the execution failure notice"
                            );
                        }
                    }
                    Err(error) => tracing::warn!(
                        session_id = control.session.get(),
                        execution_id = %control.execution,
                        %error,
                        "could not encode the execution failure notice"
                    ),
                }
            }
            let finish = RequestId::new();
            match persist(|| attempt.finish(finish, phase)).await {
                Ok(_) => {}
                Err(KernelError::StaleAttempt | KernelError::Conflict(_)) => {
                    let stored = self
                        .kernel()
                        .reader
                        .execution(control.session, control.execution)
                        .await
                        .map_err(kernel_error)?;
                    if !stored.phase.is_terminal() {
                        return Err(AppError::Internal(
                            "attempt was fenced without a terminal execution decision".into(),
                        ));
                    }
                }
                Err(error) => return Err(kernel_error(error)),
            }
            self.finish_independent_agent_run(&control, independent_agent, timed_out, &result)
                .await?;
            result.map(|()| DriveExit::Settled)
        }
        .await;
        let status = match &settlement {
            Ok(_) => agena_plugin_host::RunStatus::Succeeded,
            Err(AppError::Cancelled) => agena_plugin_host::RunStatus::Cancelled,
            Err(_) if control.cancel.is_cancelled() => agena_plugin_host::RunStatus::Cancelled,
            Err(_) => agena_plugin_host::RunStatus::Failed,
        };
        state
            .executor
            .plugin_manager()
            .broadcast_post_run(agena_plugin_host::PostRunInput {
                session_id: control.session.get(),
                model: options.model.model_id.to_string(),
                execution_id,
                kind: run_kind,
                status,
            })
            .await;
        settlement
    }
    async fn drive_round(
        &self,
        run: &mut KernelRoundRun,
        header_hook: Arc<dyn crate::provider::ProviderRequestHeaderHook>,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> agena_storage::kernel::Result<KernelRoundOutcome> {
        crate::provider::with_request_header_hook(
            header_hook,
            crate::provider::with_request_cancellation(Some(cancellation), async {
                let mut delay = Duration::from_millis(25);
                loop {
                    match run.drive().await {
                        Ok(value) => return Ok(value.clone()),
                        Err(error) if transient(&error) => {
                            tracing::warn!(%error,"provider round awaits persistence; retaining its pending operation");
                            tokio::time::sleep(delay).await;
                            delay = (delay * 2).min(Duration::from_secs(1));
                        }
                        Err(error) => return Err(error),
                    }
                }
            }),
        ).await
    }
    pub(super) async fn execute_tool(
        &self,
        tool: ToolHandle,
        invocation: ToolInvocation,
        executor: ToolExecutor,
        control: Arc<RunControl>,
        state: Arc<ExecutionState>,
        media_target: super::media::MediaTarget,
        tool_cancel: Option<CancellationToken>,
    ) -> Result<ToolResult, AppError> {
        let key = (control.session.get(), tool.id().get());
        let cancel = tool_cancel.unwrap_or_else(|| control.cancel.clone());
        let permit_slot: ToolPermitSlot = Arc::new(tokio::sync::Mutex::new(None));
        let media_input_binder =
            super::media::tool_media_input_binder(media_target.clone(), state.providers.clone());
        self.tools.lock().unwrap_or_else(|p| p.into_inner()).insert(
            key,
            LiveTool {
                tool: tool.clone(),
                control: control.clone(),
                cancel: cancel.clone(),
                permit: permit_slot.clone(),
                permissions: Default::default(),
                media_input_binder: Some(media_input_binder.clone()),
            },
        );
        let mut applied_invocation = invocation.clone();
        let runtime = tokio::runtime::Handle::current();
        let manager = self.clone();
        let executor = executor.with_cancellation_token(Some(cancel.clone()));
        let authorizer = executor.clone();
        let authority_tool = tool.clone();
        let authority_control = control.clone();
        let authority_state = state.clone();
        let executor = executor.with_media_input_binder(media_input_binder);
        let executor = executor.with_path_effect_authorizer(Arc::new(move |access, path| {
            let check = authorizer.path_permission_check(access, &path.to_string_lossy());
            runtime.block_on(agena_async::permission_wait::scope(
                Some(key),
                agena_async::permission_wait::waiting(manager.authorize_checks(
                    &authority_tool,
                    vec![check],
                    &authorizer,
                    &authority_control,
                    &authority_state,
                )),
            ))
        }));
        let bridge = self.live_shell_tool_bridge(key.0, key.1, executor.clone());
        let executor = executor.with_shell_tool_bridge(bridge);
        let effect=async {
            let prepared=executor.prepare_invocation(&invocation,key.0,key.1).await?;
            let (invocation,shell)=executor.prepare_shell_invocation(&prepared.invocation,key.0,key.1).await?;
            applied_invocation=invocation.clone();
            self.authorize_tool(&tool,&invocation,&executor,&control,&state,shell.as_ref()).await?;
            let executor = self.sandbox_executor_for_session(&executor, key.0).await?;
            if cancel.is_cancelled(){return Err(ToolError::Cancelled);}
            let kind=executor.streaming_content_kind(&invocation)?;
            let output=match kind {Some(kind)=>Some(crate::tool::ToolOutputStreams::open(&tool,kind).await.map_err(|e|ToolError::invalid_input(e.to_string()))?),None=>None};
            let permit=tokio::select!{_ = cancel.cancelled()=>return Err(ToolError::Cancelled),permit=state.tools.clone().acquire_owned()=>permit.map_err(|_|ToolError::Cancelled)?};
            *permit_slot.lock().await = Some(permit);
            let mut execution=executor.execute_invocation(&invocation,crate::tool::ToolRuntimeContext{
                session_id:Some(key.0),call_id:Some(key.1),prepared_shell_command:shell,launch_provenance:None,
                output,tool:Some(tool.clone()),
            }).await?;
            if let Some(title)=prepared.title_override{execution.view.set_title(title);}execution.view.metadata.extend(prepared.metadata);
            Ok(execution)
        }.await;
        permit_slot.lock().await.take();
        // The effect is now over. Everything below only retries persistence of
        // this exact observed value, never invocation preparation or execution.
        let effect = match effect {
            Err(ToolError::UserInputRequired(input)) => {
                match self.request_host_user_input(key.0, key.1, *input).await {
                    Ok(_) if cancel.is_cancelled() => Err(ToolError::Cancelled),
                    Ok(response) => Ok(super::host::input_execution(response)),
                    Err(AppError::Cancelled) => Err(ToolError::Cancelled),
                    Err(error) => Err(ToolError::invalid_input(error.to_string())),
                }
            }
            other => other,
        };
        let (phase, value, blobs) = match effect {
            Ok(execution) => match self
                .prepare_tool_result(
                    &tool,
                    control.session,
                    &media_target,
                    &state.providers,
                    &executor,
                    &applied_invocation,
                    execution,
                )
                .await
            {
                Ok((value, blobs)) => (ToolPhase::Succeeded, value, blobs),
                Err(error) => {
                    let failure = error.failure();
                    let mut value = failure_result_value(&failure, &applied_invocation, true, None);
                    value["capture_error"] = json!(
                        "the external effect completed, but its result could not be prepared"
                    );
                    (ToolPhase::Failed, value, Vec::new())
                }
            },
            Err(error) => {
                let cancelled = matches!(error, ToolError::Cancelled);
                let error = tool_error(error);
                let failure = error.failure();
                (
                    if cancelled {
                        ToolPhase::Cancelled
                    } else {
                        ToolPhase::Failed
                    },
                    failure_result_value(
                        &failure,
                        &applied_invocation,
                        false,
                        error.tool_availability(),
                    ),
                    Vec::new(),
                )
            }
        };
        let result = ToolResult { phase, value };
        let command = RequestId::new();
        let committed = persist(|| tool.complete_with_blobs(command, result.clone(), &blobs)).await;
        self.tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        self.host_sequences
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        match committed {
            Ok(_) => Ok(result),
            Err(KernelError::StaleAttempt | KernelError::Conflict(_))
                if control.cancel.is_cancelled() =>
            {
                Ok(result)
            }
            Err(error) => Err(kernel_error(error)),
        }
    }
    /// Bind current stored resource decisions before launching any direct or
    /// delegated tool. Ownership follows the session, not the command cwd.
    pub(super) async fn sandbox_executor_for_session(
        &self,
        executor: &ToolExecutor,
        session: i64,
    ) -> Result<ToolExecutor, ToolError> {
        let session_key =
            session_id(session).map_err(|error| ToolError::invalid_input(error.to_string()))?;
        let workspace = self
            .kernel()
            .reader
            .metadata(session_key)
            .await
            .map_err(|error| ToolError::invalid_input(error.to_string()))?
            .workspace_id;
        let rules = self
            .permission_rule_rows(None, Some(session), workspace)
            .await
            .map_err(|error| ToolError::invalid_input(error.to_string()))?;
        executor.clone().with_sandbox_persisted_rules(rules)
    }

    pub(super) async fn authorize_tool(
        &self,
        tool: &ToolHandle,
        invocation: &ToolInvocation,
        executor: &ToolExecutor,
        control: &Arc<RunControl>,
        state: &ExecutionState,
        shell: Option<&agena_runtime_tools::tool::PreparedShellCommand>,
    ) -> Result<(), ToolError> {
        let checks = executor
            .collect_permission_checks_for_prepared_invocation(invocation, shell)
            .await?;
        self.authorize_checks(tool, checks, executor, control, state)
            .await
    }

    pub(super) async fn authorize_checks(
        &self,
        tool: &ToolHandle,
        checks: Vec<agena_tool::ToolPermissionCheck>,
        executor: &ToolExecutor,
        control: &Arc<RunControl>,
        state: &ExecutionState,
    ) -> Result<(), ToolError> {
        let (permissions, cancel) = self
            .tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(control.session.get(), tool.id().get()))
            .map(|live| (live.permissions.clone(), live.cancel.clone()))
            .ok_or(ToolError::Cancelled)?;
        let mut granted = tokio::select! {
            _ = cancel.cancelled() => return Err(ToolError::Cancelled),
            granted = permissions.lock() => granted,
        };
        // Persisted workspace rules follow the owning session, independently
        // of the server's default workspace or this tool's effective cwd.
        let workspace = {
            let _admission = super::host::HOST_POLICY_READS
                .acquire()
                .await
                .expect("host policy admission is never closed");
            self.kernel()
                .reader
                .metadata(control.session)
                .await
                .map_err(|e| ToolError::invalid_input(e.to_string()))?
                .workspace_id
        };
        for check in checks {
            if cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            let action_key = permission_key(&check.action)
                .map_err(|e| ToolError::invalid_input(e.to_string()))?;
            let rules = self
                .permission_rule_rows(Some(&action_key), Some(control.session.get()), workspace)
                .await
                .map_err(|e| ToolError::invalid_input(e.to_string()))?;
            let rules = rules
                .into_iter()
                .map(|r| agena_permission::RuleEntry {
                    id: r.id,
                    revision_ms: r.updated_at_ms.or(r.created_at_ms),
                    scope: r.scope,
                    source: r.source,
                    reason: r.reason,
                    operator: r.operator,
                    mode: r.mode,
                })
                .collect::<Vec<_>>();
            let resolution = agena_permission::apply_rules(&check.decision, &rules);
            let decision = resolution.decision.clone();
            let grant_key = match &check.action {
                PermissionAction::NetworkAccess { host, port, .. } => {
                    serde_json::to_string(&("network", host, port))
                        .map_err(|e| ToolError::invalid_input(e.to_string()))?
                }
                _ => action_key.clone(),
            };
            // Re-read policy/rules even for a grant made earlier in this call:
            // a newly effective deny always wins over a remembered grant.
            if !matches!(decision, PermissionDecision::Deny { .. }) && granted.contains(&grant_key)
            {
                continue;
            }
            let automatic = matches!(decision, PermissionDecision::Auto { .. });
            let decision = if matches!(decision, PermissionDecision::Auto { .. }) {
                match tokio::select! {
                    _ = cancel.cancelled() => return Err(ToolError::Cancelled),
                    verdict = self.classify_permission(&check.action, &decision, control.session, state, executor) => verdict,
                } {
                    Some(true) => PermissionDecision::Allow,
                    Some(false) => PermissionDecision::Deny {
                        reason: "automatic review rejected this action".into(),
                    },
                    None => PermissionDecision::Ask {
                        reason: "automatic review could not decide this action".into(),
                    },
                }
            } else {
                decision
            };
            match decision {
                PermissionDecision::Allow => {}
                PermissionDecision::Deny { reason } => {
                    let (source, scope, operator, rule_id, revision, authority) =
                        match &resolution.source {
                            agena_domain::PermissionResolutionSource::PersistedRule {
                                source,
                                scope,
                                operator,
                                rule_id,
                                revision_ms,
                                ..
                            } => (
                                Some(source.clone()),
                                Some(*scope),
                                operator.clone(),
                                *rule_id,
                                *revision_ms,
                                agena_domain::PermissionAuthorityKind::PersistedRule,
                            ),
                            _ => (
                                Some("static_policy".into()),
                                None,
                                None,
                                None,
                                None,
                                if automatic {
                                    agena_domain::PermissionAuthorityKind::AutoApprovalModel
                                } else {
                                    agena_domain::PermissionAuthorityKind::StaticPolicy
                                },
                            ),
                        };
                    return Err(ToolError::PolicyDenied(Box::new(
                        agena_domain::PolicyDeniedResult {
                            action: check.action.clone(),
                            related_actions: Vec::new(),
                            denied_actions: vec![check.action.clone()],
                            reason,
                            explanation: resolution.explanation,
                            source,
                            scope,
                            operator,
                            authority,
                            rule_id,
                            rule_revision_ms: revision,
                            trace: resolution.trace,
                        },
                    )));
                }
                PermissionDecision::Ask { reason } | PermissionDecision::Auto { reason } => {
                    if executor.session_relation_kind().is_subagent() {
                        return Err(ToolError::CapabilityUnavailable(
                            super::host::parent_interaction_required(&reason),
                        ));
                    }
                    let tool_name = match &check.action {
                        PermissionAction::Tool { tool_name, .. } => tool_name.clone(),
                        _ => "resource".to_owned(),
                    };
                    let notify_plugin = state
                        .executor
                        .plugin_manager()
                        .dispatch_permission_request(agena_plugin_host::PermissionRequestInput {
                            session_id: control.session.get(),
                            tool_name,
                            action: action_key.clone(),
                            description: reason.clone(),
                        });
                    let notified = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(ToolError::Cancelled),
                        result = notify_plugin => result,
                    };
                    if let Err(error) = notified {
                        return Err(ToolError::PolicyDenied(Box::new(
                            agena_domain::PolicyDeniedResult {
                                action: check.action.clone(),
                                related_actions: Vec::new(),
                                denied_actions: vec![check.action.clone()],
                                reason: error.diagnostic_message().to_owned(),
                                explanation: resolution.explanation.clone(),
                                source: Some("plugin_hook".into()),
                                scope: None,
                                operator: None,
                                authority: agena_domain::PermissionAuthorityKind::StaticPolicy,
                                rule_id: None,
                                rule_revision_ms: None,
                                trace: resolution.trace.clone(),
                            },
                        )));
                    }
                    let command = RequestId::new();
                    let request = InteractionRequest::Permission {
                        action_key: action_key.clone(),
                        description: reason,
                    };
                    let interaction =
                        persist(|| tool.request_interaction(command, request.clone()))
                            .await
                            .map_err(|e| ToolError::invalid_input(e.to_string()))?
                            .value;
                    control.phase(agena_domain::ExecutionPhase::AwaitingInteraction);
                    let decision = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(AppError::Cancelled),
                        decision = self.wait_interaction(control.session, interaction, None) => decision,
                    };
                    control.phase(agena_domain::ExecutionPhase::ExecutingTools);
                    let decision = match decision {
                        Err(AppError::Cancelled) if !control.cancel.is_cancelled() => {
                            let command = RequestId::new();
                            match persist(|| {
                                self.kernel().sessions.reply(
                                    command,
                                    control.session,
                                    interaction,
                                    InteractionDecision::Cancel,
                                    None,
                                )
                            })
                            .await
                            {
                                Ok(_) | Err(KernelError::Conflict(_)) => {
                                    return Err(ToolError::Cancelled);
                                }
                                Err(error) => {
                                    return Err(ToolError::invalid_input(error.to_string()));
                                }
                            }
                        }
                        Err(AppError::Cancelled) => return Err(ToolError::Cancelled),
                        Err(error) => return Err(ToolError::invalid_input(error.to_string())),
                        Ok(_) if cancel.is_cancelled() => return Err(ToolError::Cancelled),
                        Ok(decision) => decision,
                    };
                    if !matches!(
                        &decision,
                        InteractionDecision::Permission { allowed: true, .. }
                    ) {
                        return Err(ToolError::UserDeclined(Box::new(
                            agena_domain::UserDeclinedResult {
                                request_id: interaction.get().to_string(),
                                action: check.action.clone(),
                                related_actions: Vec::new(),
                                reason: match &decision {
                                    InteractionDecision::Permission { reply, .. } => {
                                        reply.reason.clone()
                                    }
                                    _ => Some("permission request was declined".into()),
                                },
                                persisted_scope: match &decision {
                                    InteractionDecision::Permission { reply, .. }
                                        if matches!(
                                            reply.kind,
                                            agena_domain::PermissionReplyKind::DenyAlways
                                        ) =>
                                    {
                                        Some(
                                            reply
                                                .scope
                                                .unwrap_or(agena_domain::PermissionScope::Session),
                                        )
                                    }
                                    _ => None,
                                },
                            },
                        )));
                    }
                }
            }
            granted.insert(grant_key);
        }
        Ok(())
    }
    async fn stop_hook_followup(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        state: &ExecutionState,
        count: &mut usize,
        stop_hook_active: &mut bool,
        error: Option<String>,
    ) -> Result<bool, AppError> {
        Ok(self
            .stop_hook_followup_message(attempt, control, state, count, stop_hook_active, error)
            .await?
            .is_some())
    }

    pub(super) async fn stop_hook_followup_message(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        state: &ExecutionState,
        count: &mut usize,
        stop_hook_active: &mut bool,
        error: Option<String>,
    ) -> Result<Option<String>, AppError> {
        if control.cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let last = self
            .final_text_for(control.session, Some(control.execution), 64 * 1024)
            .await?;
        let result = state
            .executor
            .plugin_manager()
            .dispatch_agent_stop_cancellable(
                agena_plugin_host::AgentStopInput {
                    session_id: control.session.get(),
                    // A previous stop hook already forced this execution to
                    // continue. Plugins can prevent accidental recursive vetoes.
                    stop_hook_active: *stop_hook_active,
                    last_assistant_message: last,
                    run_error: error,
                },
                Some(control.cancel.clone()),
            )
            .await;
        let dispatch = match result {
            Ok(dispatch) => dispatch,
            Err(error) => {
                if control.cancel.is_cancelled() {
                    return Err(AppError::Cancelled);
                }
                tracing::warn!(%error,"agent.stop hook failed");
                return Ok(None);
            }
        };
        self.flush_hook_runs(attempt, control.session, state)
            .await?;
        let plan_autorun = dispatch.patch.reason.as_deref() == Some("workflow plan autorun");
        let Some(continuation) = dispatch.patch.continue_with_message else {
            return Ok(None);
        };
        // Plan autorun is bounded by the model-turn budget instead: it is
        // expected to continue across multiple steps, while other stop hooks
        // keep the tighter guard against repeatedly vetoing a stop.
        if !plan_autorun && *count >= 4 {
            return Err(AppError::Config(
                "plugin stop hooks reached their continuation limit".into(),
            ));
        }
        if !plan_autorun {
            *count += 1;
        }
        *stop_hook_active = true;
        // The hook run recorded by `flush_hook_runs` already carries the
        // continuation in its `message` field. The next prompt projects that
        // message from the hook part, so writing a second plain-text notice
        // here would duplicate the continuation and surface it as text.
        Ok(Some(continuation))
    }
    pub(super) async fn wait_interaction(
        &self,
        session: SessionId,
        interaction: InteractionId,
        cancel: Option<&CancellationToken>,
    ) -> Result<InteractionDecision, AppError> {
        let mut watch = self
            .kernel()
            .reader
            .watch(session, None)
            .map_err(kernel_error)?;
        loop {
            let view = read_with_busy_retry(session, "wait_interaction", || {
                self.kernel().reader.interaction(session, interaction)
            })
            .await?;
            if let Some(decision) = view.decision.clone() {
                return Ok(decision);
            }
            drop(view);
            let cancellation = async {
                match cancel {
                    Some(cancel) => cancel.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {_ = cancellation=>return Err(AppError::Cancelled),result=watch.recv()=>{
                if result.is_err(){watch=self.kernel().reader.watch(session,None).map_err(kernel_error)?;}
            },_=tokio::time::sleep(Duration::from_secs(1))=>{}}
        }
    }
    pub(super) async fn wait_session_idle(&self, session: i64) {
        loop {
            let run = self
                .active
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .values()
                .find(|r| r.session.get() == session)
                .cloned();
            let Some(run) = run else {
                return;
            };
            let notified = run.done.notified();
            if !run.settled.load(std::sync::atomic::Ordering::Acquire) {
                notified.await;
            }
        }
    }
    pub(super) async fn prepare_options(
        &self,
        session: SessionId,
        options: &mut SessionRunOptions,
    ) -> Result<(), AppError> {
        let state = self.state_for_session(session).await?;
        self.prepare_options_with_state(session, options, &state)
            .await
    }
    pub(super) async fn prepare_options_with_state(
        &self,
        session: SessionId,
        options: &mut SessionRunOptions,
        state: &ExecutionState,
    ) -> Result<(), AppError> {
        if let Some(agent) = self.external_agent(session).await? {
            *options = SessionRunOptions {
                system: options.system.take(),
                ..SessionRunOptions::for_external_agent(agent)
            };
            return Ok(());
        }
        let context = self.execution_context_with_state(session, state).await?;
        self.prepare_options_for_selection(&context.selection, options, state)
    }

    fn prepare_options_for_selection(
        &self,
        selection: &ExecutionSelection,
        options: &mut SessionRunOptions,
        state: &ExecutionState,
    ) -> Result<(), AppError> {
        let selection = state
            .config
            .default_selection
            .overlay_with_cascade(selection);
        if selection.model_ref().ok().flatten().as_ref() == Some(&options.model) {
            if options.thinking_mode.is_none() {
                options.thinking_mode = selection.thinking_mode;
            }
            if options.speed_mode.is_none() {
                options.speed_mode = selection.speed_mode;
            }
            if options.verbosity.is_none() {
                options.verbosity = selection.verbosity;
            }
            if let Some(parallel) = selection.parallel_tool_calls {
                options.model_supports_parallel_tool_calls = Some(parallel);
            }
        }
        self.apply_model_modes_with_state(options, state)?;
        let metadata = state
            .providers
            .model_metadata(&options.model)
            .unwrap_or_default();
        if options.temperature.is_none() {
            options.temperature = metadata.parsed_default_temperature();
        }
        let requested =
            crate::prompt_budget::requested_output_tokens_from_override(&options.request_override)
                .or(options.max_output_tokens);
        let output = crate::session_output_token_budget(
            metadata.limits.context_window_tokens,
            metadata.limits.max_output_tokens,
            requested,
        );
        options.max_output_tokens = Some(output);
        crate::prompt_budget::align_output_token_overrides(&mut options.request_override, output);
        Ok(())
    }
    pub(super) async fn options_for_session(
        &self,
        session: SessionId,
        selection: &ExecutionSelection,
    ) -> Result<SessionRunOptions, AppError> {
        let state = self.state_for_session(session).await?;
        let configuration = read_with_busy_retry(session, "configuration", || {
            self.kernel().reader.configuration(session)
        })
        .await?;
        if let Some(agent) = configuration.external_agent.clone() {
            return Ok(SessionRunOptions::for_external_agent(agent));
        }
        let profile = self.conversation_profile(&configuration, &state).await?;
        let selection =
            state
                .config
                .selection_with_profile(&configuration, selection, &profile.definition);
        self.options_for_selection_with_state(&selection, &state)
    }

    /// Run options for a session's own persisted selection.
    ///
    /// Host callbacks that must act inside an existing session (compact, reply,
    /// queue promotion) resolve options exactly as the interactive transports
    /// do, instead of inventing a model or falling back to a global default.
    pub fn session_run_options(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<SessionRunOptions, AppError>> {
        Box::pin(self.session_run_options_boxed(id))
    }

    async fn session_run_options_boxed(&self, id: i64) -> Result<SessionRunOptions, AppError> {
        if let Some(agent) = self.external_agent(session_id(id)?).await? {
            return Ok(SessionRunOptions::for_external_agent(agent));
        }
        let session = self.get_session(id).await?;
        let state = self.state_for_session(session_id(id)?).await?;
        self.options_for_selection_with_state(&session.execution.selection, &state)
    }

    pub(super) fn options_for_selection(
        &self,
        selection: &ExecutionSelection,
    ) -> Result<SessionRunOptions, AppError> {
        self.options_for_selection_with_state(selection, &self.state.load_full())
    }
    pub(super) fn options_for_selection_with_state(
        &self,
        selection: &ExecutionSelection,
        state: &ExecutionState,
    ) -> Result<SessionRunOptions, AppError> {
        let selection = state
            .config
            .default_selection
            .overlay_with_cascade(selection);
        let model = state
            .providers
            .resolve_default_model_selection(&selection)?
            .ok_or_else(|| {
                AppError::Config("select a provider and model before continuing".into())
            })?;
        Ok(SessionRunOptions {
            selection_override: Some(ExecutionSelection::default()),
            model,
            thinking_mode: selection.thinking_mode,
            speed_mode: selection.speed_mode,
            verbosity: selection.verbosity,
            model_supports_parallel_tool_calls: selection.parallel_tool_calls,
            thinking: None,
            request_override: Default::default(),
            system: None,
            temperature: None,
            max_output_tokens: None,
        })
    }
}

pub(super) fn execution_outcome(
    execution: &ExecutionView,
) -> crate::SessionExecutionCommandOutcome {
    let turn = agena_domain::TurnId(execution.id.0);
    let reply = agena_domain::AssistantReplyId(execution.id.0);
    crate::SessionExecutionCommandOutcome::accepted(
        execution.session_id.get(),
        execution.id,
        execution.message_id,
        execution.generation,
        turn,
        reply,
    )
}
pub(super) fn session_prompt_cache_key(session: SessionId) -> String {
    format!("agena-session-{}", session.get())
}

fn configure_session_completion(
    request: &mut agena_provider::CompletionRequest,
    instance_id: &str,
    session: SessionId,
    execution: ExecutionId,
    window_generation: u64,
) {
    request.prompt_cache_key = Some(session_prompt_cache_key(session));
    request.prompt_window_generation = Some(window_generation);
    // Session numbers are local to a database. Include its stable identity so
    // separate installations using the same provider account cannot collide.
    let session_id = format!("{instance_id}:{}", session.get());
    request.responses_api_metadata = Some(ResponsesApiRequestMetadata {
        installation_id: instance_id.to_owned(),
        thread_id: session_id.clone(),
        turn_id: execution.to_string(),
        window_id: format!("{session_id}:{window_generation}"),
        session_id,
        parent_thread_id: None,
        subagent_header: None,
        subagent_kind: None,
        request_kind: None,
        turn_started_at_unix_ms: None,
        extra: Default::default(),
    });
}

pub(super) fn completion_request(
    options: &SessionRunOptions,
    system: Option<String>,
    turns: Vec<agena_provider::CompletionInputRun>,
    bindings: Vec<agena_provider::ToolApiDefinition>,
) -> agena_provider::CompletionRequest {
    agena_provider::CompletionRequest {
        model_supports_parallel_tool_calls: options.model_supports_parallel_tool_calls,
        model: options.model.model_id.clone(),
        system,
        turns,
        tool_api_functions: bindings,
        provider_native_tools: Default::default(),
        disable_tools: false,
        temperature: options.temperature,
        max_output_tokens: options.max_output_tokens,
        prompt_cache_key: None,
        previous_response_id: None,
        prompt_window_generation: None,
        provider_compaction: None,
        stop_sequences: Vec::new(),
        top_p: None,
        top_k: None,
        seed: None,
        thinking: options.thinking.clone(),
        verbosity: options.verbosity.clone(),
        response_format: None,
        responses_api_metadata: None,
        request_override: options.request_override.clone(),
    }
}
pub(super) fn permission_key(action: &PermissionAction) -> Result<String, serde_json::Error> {
    let mut action = action.clone();
    if let PermissionAction::Tool { tool_name, .. } = &mut action
        && let Some(name) =
            agena_domain::ToolPermissionConfig::canonical_command_policy_tool_name(tool_name)
    {
        *tool_name = name.into();
    }
    serde_json::to_string(&action)
}
fn effective_compaction_policy(
    options: &SessionRunOptions,
    state: &ExecutionState,
) -> agena_domain::ResolvedAutoCompactionPolicy {
    state
        .providers
        .compaction_config(&options.model)
        .unwrap_or_default()
        .resolve_with(state.config.auto_compaction)
}

fn compaction_policy_key(
    options: &SessionRunOptions,
    state: &ExecutionState,
) -> Result<String, AppError> {
    use sha2::{Digest, Sha256};
    let route = state.providers.media_route_binding(&options.model)?;
    let effective_compaction = effective_compaction_policy(options, state);
    let facts = serde_json::to_vec(&(
        crate::COMPACTION_POLICY_VERSION,
        &options.model,
        route,
        options.max_output_tokens,
        &options.thinking_mode,
        &options.speed_mode,
        effective_compaction,
        state.governor.max_prompt_chars(),
    ))?;
    Ok(hex::encode(Sha256::digest(facts)))
}

impl SessionManager {
    pub(super) fn apply_model_mode_requests(
        &self,
        options: &mut SessionRunOptions,
    ) -> Result<(), AppError> {
        let execution = self.state.load_full();
        self.apply_model_modes_with_state(options, &execution)
    }
    pub(super) fn apply_model_modes_with_state(
        &self,
        options: &mut SessionRunOptions,
        execution: &ExecutionState,
    ) -> Result<(), AppError> {
        let provider_registry = &execution.providers;
        let resolved_adapter_id = options.model.adapter_id.clone();

        let mut merged_override = options.request_override.clone();
        merged_override.remove_reserved_parallel_tool_calls_patch();
        let thinking_modes = provider_registry.model_thinking_modes(&options.model)?;
        let default_thinking_mode = || {
            thinking_modes.iter().find_map(|mode| {
                mode.is_default
                    .then(|| mode.selector().map(|selector| selector.into_owned()))
                    .flatten()
            })
        };
        if options.thinking_mode.is_none() {
            options.thinking_mode = default_thinking_mode();
        }
        // A persisted selection can outlive the catalog entry it named: the
        // model was switched, or a provider redefined its modes. The stored
        // mode must not make the session unusable — fall back to the model's
        // default instead. Explicit requests are validated by the application
        // layer before they reach this point.
        if let Some(thinking_mode_name) = options.thinking_mode.as_deref()
            && !thinking_modes
                .iter()
                .any(|mode| mode.selector().as_deref() == Some(thinking_mode_name))
        {
            tracing::warn!(
                model = %options.model,
                thinking_mode = thinking_mode_name,
                "selected think mode is no longer available; using the model default"
            );
            options.thinking_mode = default_thinking_mode();
        }
        if let Some(thinking_mode_name) = options.thinking_mode.as_deref() {
            let thinking_mode = thinking_modes
                .iter()
                .find(|mode| mode.selector().as_deref() == Some(thinking_mode_name))
                .ok_or_else(|| {
                    AppError::Config(format!(
                        "model `{}` has no think mode `{thinking_mode_name}`",
                        options.model
                    ))
                })?;
            options.thinking = thinking_mode.thinking.clone();
            merged_override = merged_override.merged_with(&mode_request_override_for_adapter(
                &thinking_mode.request_override,
                &thinking_mode.adapter_overrides,
                resolved_adapter_id.as_ref(),
            ));
        }
        let speed_modes = provider_registry.model_speed_modes(&options.model)?;
        let default_speed_mode = || {
            speed_modes
                .iter()
                .find(|(_, mode)| mode.is_default)
                .map(|(name, _)| name.clone())
        };
        if options.speed_mode.is_none() {
            options.speed_mode = default_speed_mode();
        }
        if let Some(speed_mode_name) = options.speed_mode.as_deref()
            && !speed_modes.contains_key(speed_mode_name)
        {
            tracing::warn!(
                model = %options.model,
                speed_mode = speed_mode_name,
                "selected speed mode is no longer available; using the model default"
            );
            options.speed_mode = default_speed_mode();
        }
        if let Some(speed_mode_name) = options.speed_mode.as_deref() {
            let speed_mode = speed_modes.get(speed_mode_name).ok_or_else(|| {
                AppError::Config(format!(
                    "model `{}` has no speed mode `{speed_mode_name}`",
                    options.model
                ))
            })?;
            merged_override = merged_override.merged_with(&mode_request_override_for_adapter(
                &speed_mode.request_override,
                &speed_mode.adapter_overrides,
                resolved_adapter_id.as_ref(),
            ));
        }
        merged_override.remove_reserved_parallel_tool_calls_patch();
        options.model_supports_parallel_tool_calls = Some(
            provider_registry
                .model_metadata(&options.model)
                .unwrap_or_default()
                .supports_parallel_tool_calls_for_model()
                && options.model_supports_parallel_tool_calls.unwrap_or(true),
        );
        options.request_override = merged_override;
        Ok(())
    }
}

fn mode_request_override_for_adapter(
    request_override: &agena_domain::ModelSpeedModeRequestOverride,
    adapter_overrides: &std::collections::BTreeMap<
        String,
        agena_domain::ModelSpeedModeRequestOverride,
    >,
    resolved_adapter_id: Option<&agena_domain::AdapterId>,
) -> agena_domain::ModelSpeedModeRequestOverride {
    let mut merged = request_override.clone();
    if let Some(adapter_id) = resolved_adapter_id.map(AsRef::<str>::as_ref)
        && let Some(adapter_override) = adapter_overrides.get(adapter_id)
    {
        merged = merged.merged_with(adapter_override);
    }
    merged
}

impl SessionManager {
    /// Returns the current compaction eligibility and token-budget status for a session.
    pub fn compaction_status(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<PromptWindowStatus, AppError>> {
        Box::pin(self.compaction_status_boxed(id))
    }

    async fn compaction_status_boxed(&self, id: i64) -> Result<PromptWindowStatus, AppError> {
        let session = session_id(id)?;
        let mut status = (*self
            .kernel()
            .reader
            .prompt_window_status(session)
            .await
            .map_err(kernel_error)?)
        .clone();
        let state = self.state_for_session(session).await?;
        let context = self.execution_context_with_state(session, &state).await?;
        let mut options = self.options_for_selection_with_state(&context.selection, &state)?;
        self.prepare_options_with_state(session, &mut options, &state)
            .await?;
        let policy = compaction_policy_key(&options, &state)?;
        if status.policy_key.as_deref() != Some(policy.as_str()) {
            status.policy_key = Some(policy);
            status.consecutive_compaction_failures = 0;
            status.auto_compaction_disabled = false;
            status.native_compaction_unavailable = false;
            status.last_before_tokens = None;
            status.last_after_tokens = None;
        }
        Ok(status)
    }
    async fn perform_compaction(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        options: &SessionRunOptions,
        state: &ExecutionState,
        before_tokens: Option<u64>,
        automatic: bool,
    ) -> Result<bool, AppError> {
        let hooks = state.executor.plugin_manager();
        hooks
            .dispatch_compaction_before(agena_plugin_host::CompactionBeforeInput {
                session_id: control.session.get(),
                model: options.model.model_id.to_string(),
                automatic,
                estimated_tokens: before_tokens,
            })
            .await
            .map_err(|error| AppError::Config(error.diagnostic_message().to_owned()))?;
        let mut outcome = self
            .perform_compaction_inner(attempt, control, options, state, before_tokens)
            .await;
        if control.cancel.is_cancelled()
            && matches!(&outcome, Err(AppError::PersistenceConflict(_)))
        {
            tracing::debug!(
                session_id = control.session.get(),
                execution_id = %control.execution,
                "compaction mutation raced with cancellation"
            );
            outcome = Err(AppError::Cancelled);
        }
        hooks
            .broadcast_compaction_after(agena_plugin_host::CompactionAfterInput {
                session_id: control.session.get(),
                model: options.model.model_id.to_string(),
                automatic,
                status: match &outcome {
                    Ok(true) => "committed",
                    Ok(false) => "unchanged",
                    Err(AppError::Cancelled) => "cancelled",
                    Err(_) => "error",
                }
                .to_owned(),
            })
            .await;
        outcome
    }

    async fn perform_compaction_inner(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        options: &SessionRunOptions,
        state: &ExecutionState,
        before_tokens: Option<u64>,
    ) -> Result<bool, AppError> {
        control.phase(agena_domain::ExecutionPhase::PreparingModel);
        let policy = compaction_policy_key(options, state)?;
        let status = self
            .kernel()
            .reader
            .prompt_window_status(control.session)
            .await
            .map_err(kernel_error)?;
        let native_unavailable = status.policy_key.as_deref() == Some(policy.as_str())
            && status.native_compaction_unavailable;
        let context = self
            .execution_context_with_state(control.session, state)
            .await?;
        let executor = state.executor.for_session_context_async(&context).await;
        const COMPACTION_PROMPT: &str = "Summarize the conversation for the next assistant continuation. Preserve user instructions, decisions, implementation state, exact paths and identifiers, unfinished work, and tool outcomes. Omit repetition. Return only the compact checkpoint text. Do not perform work or call tools.";
        let native = state.providers.native_compaction_enabled(&options.model)?;
        let bindings = if state
            .providers
            .agena_tool_mode(&options.model)?
            .is_disabled()
        {
            Vec::new()
        } else {
            agena_tool_api::ToolApiRegistry.definitions()
        };
        let tools_enabled = !bindings.is_empty();
        let scope_hash = super::prefix_cache::compute_scope_hash(
            &options.model.to_string(),
            tools_enabled,
            options.system.as_deref(),
        );
        let frozen_system_text = if let Some(snapshot) =
            self.prefix_cache
                .snapshot_for(control.session, status.generation, scope_hash)
        {
            snapshot.system_text
        } else {
            let request_layer =
                super::session_prompt::request_system_layer(options.system.as_deref());
            let bot_prompt = self.bot_prompt_layer(&context).await?;
            let prompt_inputs = super::session_prompt::PromptInputs {
                profile: &context.profile_prompts,
                project_instructions_on_demand: context.project_instructions_on_demand,
                preload_skills: &context.preload_skills,
                assignment: &context.agent_assignment,
                profile_from_bot: context.profile_from_bot,
                session: &context.prompts,
                bot: bot_prompt.as_ref(),
                request_layer: request_layer.as_ref(),
                model: &options.model,
                session_id: control.session.get(),
                global: context.global,
                workspace: context
                    .effective_workspace_root
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                tools_enabled,
            };
            let resolution = self
                .session_system_prompt(&executor, state, &prompt_inputs, context.profile.as_deref())
                .await?;
            let mut system_text = resolution.text;
            state
                .processor
                .transform_model_system(
                    control.session.get(),
                    &mut system_text,
                    &resolution.fragments,
                )
                .await?;
            self.prefix_cache.store_snapshot(
                control.session,
                super::prefix_cache::WindowPrefixSnapshot::new(
                    status.generation,
                    scope_hash,
                    system_text.clone(),
                    resolution.fragments,
                ),
            );
            system_text
        };
        let compaction_instruction_tokens =
            crate::estimate_prompt_tokens_from_chars(COMPACTION_PROMPT.chars().count());
        let metadata = state
            .providers
            .model_metadata(&options.model)
            .unwrap_or_default();
        let hard_limit = crate::prompt_token_budget(
            metadata.limits.context_window_tokens,
            metadata.limits.max_input_tokens,
            options.max_output_tokens,
        )
        .map(u64::from);
        let mut limit = 128usize;
        // The kernel reserves room for a checkpoint and at least one new
        // entry. Every shrink step must respect that lower bound, including
        // the first compaction before a checkpoint exists.
        let minimum = 2;
        let (round, mut prompt, system_text, through, prefix_tokens) = loop {
            let command = RequestId::new();
            let round = match persist(|| attempt.begin_compaction(command, limit)).await {
                Ok(receipt) => receipt.value,
                Err(error) if compaction_window_budget_error(&error) => {
                    if limit > minimum {
                        limit = (limit / 2).max(minimum);
                        continue;
                    }
                    record_compaction_failure(attempt, &policy).await?;
                    return Err(kernel_error(error));
                }
                Err(error) => return Err(kernel_error(error)),
            };
            let hydrated = async {
                let facts = round.prompt().await?;
                // A cleared-context marker is a boundary, not compactable content.
                let through = facts
                    .entries
                    .iter()
                    .rev()
                    .find(|entry| {
                        !matches!(
                            entry.entry.payload,
                            EntryPayload::Compaction { .. } | EntryPayload::ContextCleared { .. }
                        )
                    })
                    .map(|entry| entry.entry.id);
                let Some(through) = through else {
                    return Ok(None);
                };
                let media_route = state.providers.media_route_binding(&options.model).ok();
                let prompt = self
                    .prompt_hydrator
                    .hydrate_with_route(
                        &self.kernel().reader,
                        facts,
                        &options.model,
                        native,
                        (&executor, media_route.as_deref()),
                        context.conversation.as_ref(),
                    )
                    .await?;
                Ok(Some((prompt, through)))
            }
            .await;
            let (mut prompt, through) = match hydrated {
                Ok(Some(window)) => window,
                Ok(None) => {
                    let unchanged = status.checkpoint_entry_id.is_some();
                    if unchanged {
                        // Publish the already-covered outcome without another model request.
                        let open = RequestId::new();
                        persist(|| round.begin_text(open, false))
                            .await
                            .map_err(kernel_error)?;
                    }
                    let finish = RequestId::new();
                    persist(|| round.finish(finish, None, unchanged))
                        .await
                        .map_err(kernel_error)?;
                    if !unchanged {
                        return Err(AppError::Config("there is no history to compact".into()));
                    }
                    let command = RequestId::new();
                    persist(|| {
                        attempt.record_compaction(
                            command,
                            policy.clone(),
                            CompactionPolicyOutcome::Unchanged,
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                    return Ok(false);
                }
                Err(error) => {
                    let finish = RequestId::new();
                    persist(|| round.finish(finish, None, false))
                        .await
                        .map_err(kernel_error)?;
                    if compaction_window_budget_error(&error) {
                        if limit > minimum {
                            limit = (limit / 2).max(minimum);
                            continue;
                        }
                        if error != KernelError::Busy {
                            record_compaction_failure(attempt, &policy).await?;
                        }
                    }
                    return Err(kernel_error(error));
                }
            };
            let system_text = frozen_system_text.clone();
            let estimated = async {
                state
                    .processor
                    .transform_model_messages(
                        control.session.get(),
                        context.effective_workspace_root.as_deref(),
                        prompt.turns_mut(),
                    )
                    .await?;
                prompt
                    .estimate_tokens(Some(system_text.as_str()), &bindings)
                    .map_err(kernel_error)
            }
            .await;
            let estimate = match estimated {
                Ok(estimate) => estimate.saturating_add(compaction_instruction_tokens),
                Err(error) => {
                    close_failed_compaction_round(&round).await;
                    return Err(error);
                }
            };
            if hard_limit.is_none_or(|hard| estimate <= hard) {
                break (round, prompt, system_text, through, estimate);
            }
            let finish = RequestId::new();
            persist(|| round.finish(finish, None, false))
                .await
                .map_err(kernel_error)?;
            if limit == minimum {
                record_compaction_failure(attempt, &policy).await?;
                return Err(AppError::PromptBudgetExceeded {
                    session_id: control.session.get(),
                    estimated_tokens: estimate,
                    limit_tokens: hard_limit.unwrap_or_default(),
                });
            }
            limit = (limit / 2).max(minimum);
        };
        let mut completion =
            completion_request(options, Some(system_text), Vec::new(), bindings.clone());
        configure_session_completion(
            &mut completion,
            &self.kernel_runtime.instance_id,
            control.session,
            control.execution,
            status.generation,
        );
        prompt.install(&mut completion);
        // Publish an owned compaction part before awaiting the provider. Its
        // empty text stream carries the running lifecycle, and is reused for
        // the eventual checkpoint rather than exposed as an assistant answer.
        let open = RequestId::new();
        let output = match persist(|| round.begin_text(open, false)).await {
            Ok(receipt) => receipt.value,
            Err(error) => {
                close_failed_compaction_round(&round).await;
                return Err(kernel_error(error));
            }
        };
        let mut usage = None;
        let effect=async {
            let mut native_context=None;
            if native&&!native_unavailable {
                let mut native_request = completion.clone();
                native_request.disable_tools = true;
                let future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.compact_conversation(&options.model,native_request));
                let output=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=future=>result};
                match output {
                    Ok(Some(output)) => {
                        // Native compaction currently exposes only output items.
                        // Account for the request with unknown token and cost data.
                        usage = Some(CompletionUsage {
                            requests: 1,
                            cost_estimate_incomplete: true,
                            ..CompletionUsage::default()
                        });
                        if !output.has_checkpoint() { return Ok(None); }
                        let summary=native_portable_summary(&output)?;
                        let context=match output{agena_provider::ProviderCompactionOutput::OpenAiResponses{items}=>agena_provider::ProviderCompactionContext::OpenAiResponses{items}};
                        if let Some(summary)=summary{return Ok(Some((summary,Some(context))));}
                        native_context=Some(context);
                    },
                    unavailable=>{
                        if let Err(error)=unavailable{tracing::warn!(%error,"native compaction unavailable; using local summarization");}
                        let command=RequestId::new();persist(||attempt.record_compaction(command,policy.clone(),CompactionPolicyOutcome::NativeUnavailable)).await.map_err(kernel_error)?;
                    },
                }
            }
            // Preserve the exact system prompt, tool declarations, and message
            // history prefix from the preceding turn so compaction hits the warm
            // provider prompt cache instead of paying uncached input on the whole
            // conversation. Append the summarization request as a trailing user
            // message; only fall back to strict disabled-tools summarization if
            // the model returns no summary text (for example, emits only a tool call).
            let model_max_output_tokens = metadata.limits.max_output_tokens.filter(|&tokens| tokens > 0);
            let max_output = completion.max_output_tokens.unwrap_or(8192)
                .min(8192)
                .min(model_max_output_tokens.unwrap_or(u32::MAX));
            let mut warm_request = completion.clone();
            warm_request.disable_tools = bindings.is_empty();
            warm_request.turns.push(agena_provider::CompletionInputRun {
                role: agena_domain::Role::User,
                parts: vec![agena_provider::CompletionInputPart::Text {
                    text: COMPACTION_PROMPT.to_owned(),
                }],
                provider_state: Default::default(),
            });
            warm_request.max_output_tokens = Some(max_output);
            crate::prompt_budget::align_output_token_overrides(&mut warm_request.request_override, max_output);
            state.processor.apply_chat_params_hook(&options.model, control.session.get(), &mut warm_request, model_max_output_tokens, Some(control.cancel.clone())).await;
            let future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.complete(&options.model,warm_request));
            let mut response=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=future=>result?};
            record_compaction_summary_usage(&mut usage, response.usage.take());
            if let Some(error) = completion_terminal_error(&response.provider_id, response.finish_reason.as_ref()) {
                return Err(error);
            }
            if response.text.trim().is_empty() && !bindings.is_empty() {
                tracing::debug!("warm-cache compaction returned no summary text; retrying with tools disabled");
                let mut strict_request = completion;
                strict_request.disable_tools = true;
                strict_request.system = Some(COMPACTION_PROMPT.into());
                strict_request.max_output_tokens = Some(max_output);
                crate::prompt_budget::align_output_token_overrides(&mut strict_request.request_override, max_output);
                state.processor.apply_chat_params_hook(&options.model, control.session.get(), &mut strict_request, model_max_output_tokens, Some(control.cancel.clone())).await;
                let retry_future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.complete(&options.model,strict_request));
                response=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=retry_future=>result?};
                record_compaction_summary_usage(&mut usage, response.usage.take());
                if let Some(error) = completion_terminal_error(&response.provider_id, response.finish_reason.as_ref()) {
                    return Err(error);
                }
            }
            if response.finish_reason == Some(CompletionFinishReason::PauseTurn) {
                return Err(AppError::Provider("the provider paused before completing the compaction summary".into()));
            }
            validate_local_compaction_summary(&response)?;
            Ok(Some((response.text,native_context)))
        }.await;
        if usage.is_some() {
            self.record_session_tree_usage(control.session, &state.config, usage.as_ref())
                .await;
        }
        let mut provider =
            super::super::kernel::KernelProviderState::new(options.model.clone(), Value::Null);
        provider.usage = usage;
        let (summary, compaction) = match effect {
            Ok(Some(value)) => value,
            Ok(None) => {
                let value = match provider
                    .usage
                    .is_some()
                    .then(|| serde_json::to_value(&provider))
                    .transpose()
                {
                    Ok(value) => value,
                    Err(error) => {
                        close_failed_compaction_round(&round).await;
                        return Err(error.into());
                    }
                };
                let finish = RequestId::new();
                persist(|| round.finish(finish, value.clone(), true))
                    .await
                    .map_err(kernel_error)?;
                let command = RequestId::new();
                persist(|| {
                    attempt.record_compaction(
                        command,
                        policy.clone(),
                        CompactionPolicyOutcome::Unchanged,
                    )
                })
                .await
                .map_err(kernel_error)?;
                return Ok(false);
            }
            Err(error) => {
                let finish = RequestId::new();
                if !matches!(error, AppError::Cancelled) {
                    provider.failure = Some(error.failure());
                }
                let value = match serde_json::to_value(provider) {
                    Ok(value) => value,
                    Err(serialize_error) => {
                        close_failed_compaction_round(&round).await;
                        return Err(serialize_error.into());
                    }
                };
                persist(|| round.finish(finish, Some(value.clone()), false))
                    .await
                    .map_err(kernel_error)?;
                if !matches!(error, AppError::Cancelled) {
                    record_compaction_failure(attempt, &policy).await?;
                }
                return Err(error);
            }
        };
        // The provider result is retained from this point. Storage retries
        // below only persist that result, including its exact native replay.
        if let Err(error) = super::results::append_text_chunks(&output, &summary).await {
            close_failed_compaction_round(&round).await;
            return Err(kernel_error(error));
        }
        let native = compaction.is_some();
        let compaction_bytes = match compaction.as_ref().map(serde_json::to_vec).transpose() {
            Ok(bytes) => bytes.map(|value| value.len()).unwrap_or_default(),
            Err(error) => {
                close_failed_compaction_round(&round).await;
                return Err(error.into());
            }
        };
        let replacement_tokens = crate::estimate_prompt_tokens_from_chars(
            summary.len().saturating_add(compaction_bytes),
        );
        let after_tokens = before_tokens.map(|before| {
            before
                .saturating_sub(prefix_tokens)
                .saturating_add(replacement_tokens)
        });
        provider.compaction = compaction;
        let provider = match serde_json::to_value(provider) {
            Ok(provider) => provider,
            Err(error) => {
                close_failed_compaction_round(&round).await;
                return Err(error.into());
            }
        };
        let commit = RequestId::new();
        if let Err(error) = persist(|| {
            round.commit_compaction(commit, output.id(), through, Some(provider.clone()))
        })
        .await
        {
            close_failed_compaction_round(&round).await;
            return Err(kernel_error(error));
        }
        let command = RequestId::new();
        persist(|| {
            attempt.record_compaction(
                command,
                policy.clone(),
                CompactionPolicyOutcome::Succeeded {
                    native,
                    before_tokens,
                    after_tokens,
                },
            )
        })
        .await
        .map_err(kernel_error)?;
        self.schedule_memory(control.session, Some(control.execution));
        Ok(true)
    }
    pub(super) async fn classify_permission(
        &self,
        action: &PermissionAction,
        decision: &PermissionDecision,
        session: SessionId,
        state: &ExecutionState,
        executor: &ToolExecutor,
    ) -> Option<bool> {
        let context = self.execution_context_value(session).await.ok()?;
        let model = if let Some(selection) = &context.effective_permission.approval_model {
            selection.model_ref().ok()?
        } else {
            state
                .providers
                .resolve_default_model_selection(&context.selection)
                .ok()??
        };
        let options = SessionRunOptions {
            selection_override: None,
            model: model.clone(),
            thinking_mode: None,
            speed_mode: None,
            verbosity: None,
            model_supports_parallel_tool_calls: None,
            thinking: None,
            request_override: Default::default(),
            system: None,
            temperature: Some(0.0),
            max_output_tokens: Some(4096),
        };
        let reason = match decision {
            PermissionDecision::Auto { reason } | PermissionDecision::Ask { reason } => {
                reason.as_str()
            }
            _ => "review this action",
        };
        let action = serde_json::to_string(action).ok()?;
        if action.len() > 64 * 1024 {
            return None;
        }
        let transcript = self.classifier_history(session).await.ok()?;
        let context = agena_permission::build_classifier_context_message(Some(&transcript), &[]);
        let action = agena_permission::build_classifier_action_message(&action, reason);
        let mut turns = Vec::new();
        if let Some(context) = context {
            turns.push(agena_provider::CompletionInputRun {
                role: Role::User,
                parts: vec![agena_provider::CompletionInputPart::Text { text: context }],
                provider_state: Default::default(),
            });
        }
        turns.push(agena_provider::CompletionInputRun {
            role: Role::User,
            parts: vec![agena_provider::CompletionInputPart::Text { text: action }],
            provider_state: Default::default(),
        });
        let mut request = completion_request(
            &options,
            Some(agena_permission::auto_approval_system_prompt(
                &executor.path_class_prompt_flags(),
            )),
            turns,
            Vec::new(),
        );
        request.tool_api_functions = agena_permission::auto_approval_decision_tools()
            .into_iter()
            .map(
                |(name, description, input_schema)| agena_provider::ToolApiDefinition {
                    name: name.into(),
                    description: description.into(),
                    input_schema,
                    output_schema: serde_json::json!({}),
                },
            )
            .collect();
        let response = tokio::time::timeout(
            agena_permission::AUTO_APPROVAL_CLASSIFY_TIMEOUT,
            state.providers.complete(&model, request),
        )
        .await
        .ok()?
        .ok()?;
        let verdict = response
            .tool_calls
            .iter()
            .find_map(|call| {
                let agena_provider::CompletionToolCall::Function {
                    name,
                    arguments_json,
                    ..
                } = call;
                agena_permission::ClassifierVerdict::from_tool_call(name, arguments_json)
            })
            .or_else(|| agena_permission::ClassifierVerdict::parse(&response.text))
            .or_else(|| {
                response
                    .reasoning_text
                    .as_deref()
                    .and_then(agena_permission::ClassifierVerdict::parse)
            })?;
        if verdict.allowed {
            Some(true)
        } else if verdict.cites_block_rule() {
            Some(false)
        } else {
            None
        }
    }

    /// Evaluate `PermissionDecision::Auto` for a session-free operator call
    /// (such as MCP server execution) using the configured approval model or
    /// the runtime's default model, without requiring a session transcript.
    pub(super) async fn classify_operator_permission(
        &self,
        action: &PermissionAction,
        decision: &PermissionDecision,
        approval_model: Option<&agena_domain::ApprovalModelSelection>,
        state: &ExecutionState,
        executor: &ToolExecutor,
    ) -> Option<bool> {
        let model = if let Some(selection) =
            approval_model.or(state.config.permission.approval_model.as_ref())
        {
            selection.model_ref().ok()?
        } else {
            state
                .providers
                .resolve_default_model_selection(&state.config.default_selection)
                .ok()??
        };
        let options = SessionRunOptions {
            selection_override: None,
            model: model.clone(),
            thinking_mode: None,
            speed_mode: None,
            verbosity: None,
            model_supports_parallel_tool_calls: None,
            thinking: None,
            request_override: Default::default(),
            system: None,
            temperature: Some(0.0),
            max_output_tokens: Some(4096),
        };
        let reason = match decision {
            PermissionDecision::Auto { reason } | PermissionDecision::Ask { reason } => {
                reason.as_str()
            }
            _ => "review this action",
        };
        let action = serde_json::to_string(action).ok()?;
        if action.len() > 64 * 1024 {
            return None;
        }
        let action = agena_permission::build_classifier_action_message(&action, reason);
        let turns = vec![agena_provider::CompletionInputRun {
            role: Role::User,
            parts: vec![agena_provider::CompletionInputPart::Text { text: action }],
            provider_state: Default::default(),
        }];
        let mut request = completion_request(
            &options,
            Some(agena_permission::auto_approval_system_prompt(
                &executor.path_class_prompt_flags(),
            )),
            turns,
            Vec::new(),
        );
        request.tool_api_functions = agena_permission::auto_approval_decision_tools()
            .into_iter()
            .map(
                |(name, description, input_schema)| agena_provider::ToolApiDefinition {
                    name: name.into(),
                    description: description.into(),
                    input_schema,
                    output_schema: serde_json::json!({}),
                },
            )
            .collect();
        let response = tokio::time::timeout(
            agena_permission::AUTO_APPROVAL_CLASSIFY_TIMEOUT,
            state.providers.complete(&model, request),
        )
        .await
        .ok()?
        .ok()?;
        let verdict = response
            .tool_calls
            .iter()
            .find_map(|call| {
                let agena_provider::CompletionToolCall::Function {
                    name,
                    arguments_json,
                    ..
                } = call;
                agena_permission::ClassifierVerdict::from_tool_call(name, arguments_json)
            })
            .or_else(|| agena_permission::ClassifierVerdict::parse(&response.text))
            .or_else(|| {
                response
                    .reasoning_text
                    .as_deref()
                    .and_then(agena_permission::ClassifierVerdict::parse)
            })?;
        if verdict.allowed {
            Some(true)
        } else {
            // On non-interactive MCP calls there is no interactive `ask`
            // fallback, so any non-allowed verdict fails closed as denied.
            Some(false)
        }
    }

    async fn classifier_history(&self, session: SessionId) -> Result<String, AppError> {
        let reader = &self.kernel().reader;
        let history = reader
            .history(session, None, 64)
            .await
            .map_err(kernel_error)?;
        let mut entries = Vec::new();
        for entry in history.entries.iter().rev() {
            let text = match &entry.payload {
                EntryPayload::User { .. } => classifier_user_text(&entry.payload),
                EntryPayload::Notice { text } => {
                    use agena_runtime_contracts::part_content::DecodedNotice;
                    let decoded = agena_runtime_contracts::part_content::decode_notice(text);
                    match &decoded {
                        DecodedNotice::Hook(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode plugin hook notice for permission context",
                                error,
                            ),
                            "plugin hook notice could not be decoded; omitting it from permission context"
                        ),
                        DecodedNotice::SystemNotification(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode background notification for permission context",
                                error,
                            ),
                            "background notification could not be decoded; omitting it from permission context"
                        ),
                        DecodedNotice::Compaction(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode compaction notice for permission context",
                                error,
                            ),
                            "compaction notice could not be decoded; omitting it from permission context"
                        ),
                        DecodedNotice::Failure(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode execution failure notice for permission context",
                                error,
                            ),
                            "execution failure notice could not be decoded; omitting it from permission context"
                        ),
                        DecodedNotice::UserSteer(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode user steering notice for permission context",
                                error,
                            ),
                            "user steering notice could not be decoded; omitting it from permission context"
                        ),
                        _ => {}
                    }
                    match decoded {
                        DecodedNotice::UserSteer(Ok(steer)) => {
                            let summary = steer.summary_text();
                            (!summary.trim().is_empty()).then(|| format!("{summary}\n"))
                        }
                        _ => decoded.model_text().map(|message| format!("{message}\n")),
                    }
                }
                EntryPayload::Compaction { summary, .. } => {
                    // Only the newest projected entry can need both ends of an
                    // oversized checkpoint. A preview of any older one
                    // already exceeds the budget and cannot be admitted whole.
                    let max = if entries.is_empty() {
                        1024 * 1024
                    } else {
                        CLASSIFIER_HISTORY_BYTES
                    };
                    classifier_checkpoint_text(&self.assistant_text(session, *summary, max).await?)
                }
                _ => None,
            };
            if let Some(text) = text {
                entries.push(ClassifierHistoryEntry {
                    user: matches!(entry.payload, EntryPayload::User { .. }),
                    text,
                });
            }
        }
        let omitted = history.has_more;
        let mut before = history.next;
        drop(history);
        // A long-running turn can generate a whole page of tool records
        // after its input. Find the latest user text using bounded pages.
        if !entries.iter().any(|entry| entry.user) {
            while let Some(cursor) = before {
                let page = reader
                    .history(session, Some(cursor), 64)
                    .await
                    .map_err(kernel_error)?;
                if let Some(text) = page
                    .entries
                    .iter()
                    .rev()
                    .find_map(|entry| classifier_user_text(&entry.payload))
                {
                    entries.push(ClassifierHistoryEntry { user: true, text });
                    break;
                }
                before = page.next;
            }
        }
        Ok(classifier_transcript(entries, omitted))
    }
}

fn record_compaction_summary_usage(
    total: &mut Option<CompletionUsage>,
    usage: Option<CompletionUsage>,
) {
    let Some(usage) = usage else {
        return;
    };
    if let Some(total) = total {
        total.capture_attempt_cost();
        total.add_assign(&usage);
        total.request_usage = Some(usage.request_usage_snapshot());
        total.request_performance = usage.request_performance;
    } else {
        *total = Some(usage);
    }
}

fn compaction_window_budget_error(error: &KernelError) -> bool {
    match error {
        KernelError::Busy => true,
        KernelError::Invalid(message) => matches!(
            message.as_str(),
            "provider input facts exceed 8 MiB; compact or select a smaller input window"
                | "provider input identity/source budget exceeded"
                | "provider input source/byte budget exceeded"
                | "hydrated provider input exceeds its byte budget; compact a smaller prefix"
                | "rendered tool inputs exceed the provider input budget"
                | "provider JSON exceeds byte budget"
        ),
        _ => false,
    }
}

async fn record_compaction_failure(attempt: &AttemptHandle, policy: &str) -> Result<(), AppError> {
    let command = RequestId::new();
    persist(|| {
        attempt.record_compaction(command, policy.to_owned(), CompactionPolicyOutcome::Failed)
    })
    .await
    .map_err(kernel_error)?;
    Ok(())
}

/// A failed compaction must not leave its provider round `running`: the run
/// loop may continue after an automatic compaction error, and `begin_round`
/// would then reject the next model round with a session conflict.
async fn close_failed_compaction_round(round: &RoundHandle) {
    let command = RequestId::new();
    if let Err(error) = persist(|| round.finish(command, None, false)).await {
        tracing::warn!(%error, "could not finish failed compaction round");
    }
}

fn validate_local_compaction_summary(
    response: &agena_provider::CompletionResponse,
) -> Result<(), AppError> {
    if matches!(
        response.finish_reason,
        Some(
            agena_provider::CompletionFinishReason::Length
                | agena_provider::CompletionFinishReason::ContextWindowExceeded
        )
    ) {
        return Err(AppError::Provider(
            "the provider truncated the compaction summary".into(),
        ));
    }
    if response.text.trim().is_empty() {
        return Err(AppError::EmptyResponse);
    }
    if response.text.len() > 1024 * 1024 {
        return Err(AppError::Config(
            "compaction summary exceeds its byte budget".into(),
        ));
    }
    Ok(())
}

fn native_portable_summary(
    output: &agena_provider::ProviderCompactionOutput,
) -> Result<Option<String>, AppError> {
    let agena_provider::ProviderCompactionOutput::OpenAiResponses { items } = output;
    let mut text = String::new();
    let mut append = |value: &str| -> Result<(), AppError> {
        if text.len().saturating_add(value.len()).saturating_add(1) > 1024 * 1024 {
            return Err(AppError::Config(
                "native compaction summary exceeds its byte budget".into(),
            ));
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(value);
        Ok(())
    };
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("compaction") {
            if let Some(summary) = item.get("summary").and_then(Value::as_str) {
                append(summary)?;
            }
            if let Some(parts) = item.get("summary").and_then(Value::as_array) {
                for part in parts {
                    if let Some(value) = part.get("text").and_then(Value::as_str) {
                        append(value)?;
                    }
                }
            }
        }
        if matches!(
            item.get("type").and_then(Value::as_str),
            Some("summary" | "summary_text")
        ) && let Some(value) = item.get("text").and_then(Value::as_str)
        {
            append(value)?;
        }
    }
    Ok((!text.trim().is_empty()).then_some(text))
}

fn failure_result_value(
    failure: &agena_failure::Failure,
    invocation: &ToolInvocation,
    effect_completed: bool,
    availability: Option<crate::error::ToolAvailability<'_>>,
) -> Value {
    let mut public_invocation = invocation.clone();
    let provider_tool = agena_tool::provider_tools::cloud_tool(&invocation.name).is_some()
        || invocation.plugin_name.as_ref().is_some_and(|plugin| {
            agena_tool::provider_tools::cloud_tool(&format!("{plugin}.{}", invocation.name))
                .is_some()
        });
    if provider_tool {
        // Provider query maps can contain opaque pagination data or credentials
        // rejected by input validation. Keep them out of the public failure
        // envelope; the actual invocation and its wire input stay unchanged.
        public_invocation
            .input
            .fields
            .retain(|field| field.name != "query");
    }
    json!({
        "error": agena_failure::UserProblem::from(failure),
        "failure": failure,
        "model_failure": crate::error::tool_model_failure(failure, effect_completed, availability),
        "invocation": public_invocation,
        "metadata": {},
    })
}

#[cfg(test)]
mod classifier_tests;
#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod failure_result_tests;
#[cfg(test)]
mod stop_hook_tests;
