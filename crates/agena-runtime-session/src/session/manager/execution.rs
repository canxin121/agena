use super::super::kernel::{KernelRoundOutcome, KernelRoundRequest, KernelRoundRun, MessageDisplayHooks};
use super::super::model::SessionExecutionContext as ToolContext;
use super::session_start::SessionStartPreparation;
use super::*;
use agena_domain::{
    PermissionAction, PermissionDecision, PermissionResolution, Role, ToolInvocation,
};
use agena_plugin_host::host::ImportedPromptScope;
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};

mod imported_permissions;
mod imported_prompt;
pub(super) mod imported_sampling;
mod imported_turn;

#[derive(Clone, Copy)]
pub(super) struct PermissionInvocation<'a> {
    pub tool: &'a ToolInvocation,
    pub run_mod_check: bool,
    pub hook_ask: Option<&'a str>,
}

enum DriveExit {
    Settled,
    QueuePaused,
}

fn message_display_hooks(executor: &ToolExecutor) -> Option<MessageDisplayHooks> {
    let host = executor.plugin_manager();
    let event = agena_plugin_host::HookSubscription::IMPORTED_MESSAGE_DISPLAY;
    if executor.is_global() || !host.has_subscription(event) {
        return None;
    }
    let enabled = host.plugins().iter()
        .filter(|plugin| plugin.subscribes(event) && executor.plugin_is_enabled(&plugin.key()))
        .map(|plugin| plugin.key())
        .collect::<std::collections::BTreeSet<_>>();
    (!enabled.is_empty()).then(|| MessageDisplayHooks {
        host: host.clone(),
        enabled: Arc::new(enabled),
    })
}

#[derive(Debug)]
enum CompactionProgress {
    Unchanged,
    Committed,
    Stopped,
}

enum StopHookCause<'a> {
    Completed,
    AwaitingBackground(&'a ToolExecutor),
    ProviderFailure {
        category: agena_failure::FailureCategory,
        message: String,
    },
    LocalFailure(String),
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
        Ok(self.supervise_with_budget_and_state(execution, options, compact, permit, budget, state))
    }

    pub(super) fn supervise_with_budget_and_state(
        &self,
        execution: ExecutionView,
        options: SessionRunOptions,
        compact: bool,
        permit: OwnedSemaphorePermit,
        budget: Option<AgentBudget>,
        state: Arc<ExecutionState>,
    ) -> Arc<RunControl> {
        let compact = compact || execution.purpose == ExecutionPurpose::Compaction;
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(run) = active.get(&execution.id)
            && run.generation >= execution.generation
        {
            return run.clone();
        }
        let cancel = self.shutdown.child_token();
        let run = Arc::new(RunControl {
            session: execution.session_id,
            execution: execution.id,
            generation: execution.generation,
            model: options.model.clone(),
            state: state.clone(),
            cordis_child_jobs: cordis_workflows::ChildCordisJobs::new(cancel.child_token()),
            cancel,
            phase: StdMutex::new(agena_domain::ExecutionPhase::Starting),
            done: Notify::new(),
            budget,
            failure: Default::default(),
            settled: std::sync::atomic::AtomicBool::new(false),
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
            let (external_agent, result) = if run.cancel.is_cancelled() {
                (None, Err(AppError::Cancelled))
            } else {
                match manager.external_agent(run.session).await {
                    Ok(external_agent) => {
                        let result = match std::panic::AssertUnwindSafe(manager.drive_execution(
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
                        };
                        (external_agent, result)
                    }
                    Err(error) => (None, Err(error)),
                }
            };
            if let Err(error) = &result {
                *run.failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(error.failure());
                tracing::error!(session_id=run.session.get(),execution_id=%run.execution,%error,"supervised execution settled with an error");
            }
            run.cordis_child_jobs.finish().await;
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
        result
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
        }
        .boxed()
    }
    /// Preserve the host-verified identity on the entry, not in the user's text.
    pub(super) async fn submit(
        &self,
        request: crate::SessionUserRunRequest,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        let author = request.author.clone();
        let origin = request.origin.clone();
        self.submit_with_identity(request, author, origin).await
    }

    /// Submit with the host-verified identity of the input, so it is recorded
    /// on the entry rather than embedded in the user's own text.
    pub(super) async fn submit_with_identity(
        &self,
        request: crate::SessionUserRunRequest,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.submit_with_snapshots(request, author, origin, Default::default())
            .await
    }

    pub(super) async fn submit_with_snapshots(
        &self,
        request: crate::SessionUserRunRequest,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
        snapshots: super::media::UserMediaSnapshots,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.admit_user_message(request, author, origin, None, snapshots)
            .await?
            .execution
            .ok_or_else(|| AppError::Internal("User submission did not return an execution".into()))
    }

    async fn admit_user_message(
        &self,
        request: crate::SessionUserRunRequest,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
        plugin: Option<imported_prompt::PluginSubmission>,
        snapshots: super::media::UserMediaSnapshots,
    ) -> Result<imported_prompt::PromptAdmission, AppError> {
        let permit = self.reserve_execution()?;
        let manager = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let scope = ImportedPromptScope::current();
        tokio::spawn(async move {
            let result = async {
                let session = session_id(request.run.session_id)?;
                let dispatch = manager.session_dispatch(session);
                // Preparation, commit and supervisor registration form one
                // admission sequence. A nested plugin submission can run
                // within its enclosing submission's lock.
                let scope = scope.acquire(&dispatch.submission).await;
                scope
                    .run(async {
                        manager.require_writable_bot_history(session.get()).await?;
                        manager.restore_queued_executions(session).await?;
                        let state = manager.state_for_session(session).await?;
                        let context = manager
                            .execution_context_for_submission(session, &state, author.as_ref())
                            .await?;
                        let mut options = request.run.options;
                        let external = manager.external_agent(session).await?;
                        let send_id = request
                            .idempotency_key
                            .as_deref()
                            .map(|key| request_key(&format!("send:{}", session.get()), key))
                            .unwrap_or_default();
                        if let Some(agent) = external {
                            let effective_author = author.or(request.author);
                            let effective_origin = origin.or(request.origin);
                            super::external_agent::require_direct_user(
                                effective_author.as_ref(),
                                effective_origin.as_ref(),
                            )?;
                            if plugin.is_some() || request.prompt_command.is_some() {
                                return Err(AppError::Config(
                                    "External agent sessions do not support plugin commands or plugin prompt submission.".into(),
                                ));
                            }
                            options = SessionRunOptions {
                                system: options.system,
                                ..SessionRunOptions::for_external_agent(agent.clone())
                            };
                            super::external_agent::validate_document(&request.document)?;
                            let (document, blobs) = manager
                                .prepare_user_media_with_state(
                                    session,
                                    super::media::MediaTarget::ExternalAgent(agent),
                                    request.document,
                                    send_id,
                                    state,
                                    Some(context),
                                    Some(&snapshots),
                                )
                                .await?;
                            manager
                                .persist_submission_selection(session.get(), options.clone())
                                .await?;
                            let receipt = persist(|| {
                                manager.kernel().sessions.send_with_blobs_as(
                                    send_id,
                                    session,
                                    document.clone(),
                                    &blobs,
                                    effective_author.clone(),
                                    effective_origin.clone(),
                                )
                            })
                            .await
                            .map_err(kernel_error)?;
                            let result = execution_outcome(&receipt.value);
                            manager
                                .supervise(receipt.value, options, false, permit)
                                .await?;
                            return Ok(imported_prompt::PromptAdmission {
                                execution: Some(result),
                                answer: serde_json::Value::Null,
                            });
                        }
                        manager.prepare_options_for_context(
                            &context,
                            &mut options,
                            &state,
                        )?;
                        manager
                            .submit_prompt(imported_prompt::PendingSubmission {
                                session,
                                state,
                                context,
                                options,
                                message: UserMessageInput {
                                    document: request.document,
                                    author,
                                    origin,
                                    model_context: Vec::new(),
                                },
                                plugin,
                                turn: None,
                                command: request.prompt_command,
                                literal_leading_slash: request.literal_leading_slash,
                                snapshots,
                                wait: request.wait_for_turn,
                                ingress_author: request.author,
                                ingress_origin: request.origin,
                                send_id,
                                permit,
                            })
                            .await
                    })
                    .await
            }
            .await;
            let _ = tx.send(result);
        });
        rx.await
            .map_err(|_| AppError::Internal("submission supervisor stopped before commit".into()))?
    }
    pub async fn continue_session(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<Session, AppError> {
        let id = request.session_id;
        self.start_continue_session(request).await?;
        self.get_session(id).await
    }
    pub async fn start_continue_session(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.start_existing(request, false).await
    }
    pub async fn compact_session(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<Session, AppError> {
        let session = request.session_id;
        self.start_compact_session(request).await?;
        self.wait_session_idle(session).await;
        self.get_session(session).await
    }
    pub async fn start_compact_session(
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
        let startup = if external_agent.is_some() {
            Ok(())
        } else {
            match self
                .prepare_session_start(&control, &state, &options.model)
                .await
            {
                Ok(SessionStartPreparation::Ready(Some(reason))) if !compact => {
                    return self.stop_before_claim(&control, reason).await;
                }
                Ok(SessionStartPreparation::Ready(_)) => Ok(()),
                Ok(SessionStartPreparation::QueuePaused) => return Ok(DriveExit::QueuePaused),
                Ok(SessionStartPreparation::Superseded) => return Ok(DriveExit::Settled),
                // A preparation error still settles the accepted attempt through
                // the usual claim and failure path.
                Err(error) => Err(error),
            }
        };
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
        if !compact
            && state
                .executor
                .plugin_manager()
                .has_subscription(agena_plugin_host::HookSubscription::SESSION_START)
        {
            self.schedule_title(control.session);
        }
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
            startup?;
            if compact {self.perform_compaction(&attempt,&control,&options,&state,None,false).await?;return Ok(());}
            if control.budget.is_none() {
                independent_agent = self.begin_independent_agent_run(&control, execution.generation).await?;
            }
            let agent_budget = control.budget.clone().or_else(|| independent_agent.as_ref().map(|agent| AgentBudget {
                max_tokens: agent.limits.max_tokens,
                max_cost_microusd: agent.limits.max_cost_microusd,
                cordis: None,
            }));
            let timeout_ms = independent_agent.as_ref().and_then(|agent| agent.limits.timeout_ms);
            let work = async {
            let mut usage=agena_provider::CompletionUsage::default();
            let mut model_error_retries = 0u32;
            let mut follow_ups=0usize;let mut stop_follow_ups=0usize;let mut compactions=0usize;let mut proactive_suppressed=false;
            let mut stop_hook_active = false;
            let mut model_selection_observed = false;
            let mut verification_reminded = false;
            let mut recent_tools=std::collections::VecDeque::<String>::new();
            let max_turns=match self.execution_context_with_state(control.session, &state).await?.max_turns{Some(0)=>usize::MAX,Some(max)=>max,None=>DEFAULT_MAX_MODEL_TURNS};let mut provider_calls=0usize;
            'turns: loop {
            while provider_calls<max_turns {
                if control.cancel.is_cancelled(){return Err(AppError::Cancelled);}
                self.flush_hook_runs(&attempt,control.session,&state).await?;
                self.consume_boundary_deliveries(control.session,control.execution,message).await?;
                control.phase(agena_domain::ExecutionPhase::PreparingModel);
                // Configuration changes are read only at a provider boundary;
                // the request's frozen facts and route then stay fixed.
                self.prepare_options_with_state(control.session,&mut options,&state).await?;
                let cordis = agent_budget.as_ref().and_then(|budget| budget.cordis.as_ref());
                if let Some(cap) = cordis.and_then(|cordis| cordis.max_output_tokens) {
                    let output = options.max_output_tokens.unwrap_or(cap).min(cap);
                    options.max_output_tokens = Some(output);
                    crate::prompt_budget::align_output_token_overrides(&mut options.request_override, output);
                }
                if let Some(max)=agent_budget.as_ref().and_then(|b|b.max_tokens){
                    let remaining=max.saturating_sub(usage.total_tokens());if remaining==0{return Err(AppError::AgentBudgetExceeded("the delegated run reached its token budget".into()));}
                    let output=options.max_output_tokens.unwrap_or(u32::MAX).min(remaining.min(u32::MAX as u64) as u32);options.max_output_tokens=Some(output);crate::prompt_budget::align_output_token_overrides(&mut options.request_override,output);
                }
                match self
                    .check_session_tree_budget(control.session, &state.config)
                    .await
                {
                    imported_sampling::SessionTreeBudgetDecision::Allow => {}
                    imported_sampling::SessionTreeBudgetDecision::Block(reason) => {
                        return Err(AppError::AgentBudgetExceeded(reason));
                    }
                    imported_sampling::SessionTreeBudgetDecision::Pause { kind, title, reason } => {
                        tracing::info!(session_id = control.session.get(), kind, %reason, "pausing execution at session tree budget");
                        let executor = state.executor.clone();
                        let input = agena_plugin_host::NotificationInput {
                            kind: kind.into(),
                            session_id: Some(control.session.get()),
                            title: title.into(),
                            message: reason,
                            payload: serde_json::Value::Null,
                        };
                        self.control_tasks.spawn(async move {
                            executor
                                .plugin_manager()
                                .broadcast_imported_notification(input, |key| {
                                    executor.plugin_is_enabled(key)
                                })
                                .await;
                        });
                        let finish = RequestId::new();
                        persist(|| attempt.finish(finish, ExecutionPhase::Succeeded))
                            .await
                            .map_err(kernel_error)?;
                        completed = true;
                        return Ok(());
                    }
                }
                let round_id=RequestId::new();
                let round=match persist(||attempt.begin_current_round(round_id)).await{
                    Ok(receipt)=>receipt.value,
                    Err(KernelError::Invalid(message)) if state.config.auto_compaction.enabled&&compactions<4&&(message.contains("prompt exceeds input identity budget")||message.contains("current prompt scan exceeds"))=>{
                        compactions += 1;
                        match self.perform_compaction(&attempt, &control, &options, &state, None, true).await? {
                            CompactionProgress::Committed => continue,
                            CompactionProgress::Stopped => return Ok(()),
                            CompactionProgress::Unchanged => return Err(AppError::Config(message)),
                        }
                    },Err(error)=>return Err(kernel_error(error)),
                };
                let facts=read_with_busy_retry(control.session,"round_prompt",||round.prompt()).await?;
                let context=self.execution_context_for_execution(control.session,&state,Some(control.execution)).await?;
                tokio::select! {
                    biased;
                    _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
                    _ = self.prepare_imported_mod_session(&state.executor, control.session.get(), &context) => {}
                }
                let executor=state.executor.for_session_context_async(&context).await.with_cancellation_token(Some(control.cancel.clone()));
                if !model_selection_observed {
                    model_selection_observed = true;
                    tokio::select! {
                        biased;
                        _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
                        _ = self.observe_implicit_model_switch(control.session, &state, &options.model, &executor) => {}
                    }
                }
                let native=state.providers.native_compaction_enabled(&options.model)?;
                let mut prompt=self.prompt_hydrator.hydrate_with_executor(&self.kernel().reader,facts,&options.model,native,&executor,context.conversation.as_ref()).await.map_err(kernel_error)?;
                let bindings=if state.providers.agena_tool_mode(&options.model)?.is_disabled(){Vec::new()}else{agena_tool_api::ToolApiRegistry.definitions()};
                let request_layer=super::session_prompt::request_system_layer(options.system.as_deref());
                let bot_prompt=self.bot_prompt_layer(&context).await?;
                let prompt_inputs=super::session_prompt::PromptInputs{profile:&context.profile_prompts,project_instructions_on_demand:context.project_instructions_on_demand,preload_skills:&context.preload_skills,assignment:&context.agent_assignment,profile_from_bot:context.profile_from_bot,session:&context.prompts,bot:bot_prompt.as_ref(),request_layer:request_layer.as_ref(),model:&options.model,session_id:control.session.get(),workspace:context.effective_workspace_root.as_ref().map(|path|path.to_string_lossy().into_owned()).unwrap_or_default(),global:context.global,tools_enabled:!bindings.is_empty()};
                let claude_agent = state.config.claude_agent(context.profile.as_deref());
                let resolution=self.session_system_prompt(&executor,&state,&prompt_inputs,context.profile.as_deref()).await?;
                let mut system_text=resolution.text;
                if let Some((plugin, agent)) = claude_agent {
                    system_text.push_str(&executor.preload_claude_agent_skills(plugin, &agent.skills).await);
                    system_text.push_str(&executor.preload_claude_agent_memory(plugin, agent).await);
                }
                if !bindings.is_empty() {
                    self.append_on_demand_mcp_catalog(&executor, &control, &mut system_text).await;
                }
                state.processor.transform_model_input(
                    &executor,
                    control.session.get(),
                    (!context.global).then(|| executor.workspace_root()),
                    &mut system_text,
                    &resolution.fragments,
                    prompt.turns_mut(),
                ).await?;
                let system_len = system_text.len();
                let switch_context = self.pending_model_switch_context(control.session, &options.model, &control.cancel).await;
                if let Some(context) = &switch_context {
                    system_text.push_str("\n\n");
                    system_text.push_str(&context.text);
                }
                let system=Some(system_text);
                let token_estimate=prompt.estimate_tokens(system.as_deref(),&bindings).map_err(kernel_error)?;
                let metadata=state.providers.model_metadata(&options.model).unwrap_or_default();
                let hard_limit=crate::prompt_budget::prompt_token_budget(metadata.limits.context_window_tokens,metadata.limits.max_input_tokens,options.max_output_tokens).map(u64::from);
                if let Some(limit)=hard_limit{
                    let layer_tokens=system.as_deref().map(|text|crate::estimate_prompt_tokens_from_chars(text.chars().count())).unwrap_or(0);
                    if layer_tokens>limit{
                        let contributors=super::session_prompt::prompt_layer_contributors(&resolution.fragments);
                        let detail=if contributors.is_empty(){String::new()}else{format!("; largest fragments: {}",contributors.join(", "))};
                        return Err(AppError::Config(format!("additional system instructions alone need about {layer_tokens} tokens, but this model's prompt budget is {limit} tokens. Shorten the Bot's instructions, disable some prompt fragments, or choose a model with a larger context window{detail}")));
                    }
                }
                let default_budget=crate::estimate_auto_compaction_limit_tokens(metadata.limits.context_window_tokens,metadata.limits.max_input_tokens,options.max_output_tokens,state.config.auto_compaction.reserved_tokens).unwrap_or_else(||crate::estimate_prompt_tokens_from_chars(state.governor.max_prompt_chars()));
                let compact_window = claude_agent.and_then(|(_, agent)| agent.auto_compact_window);
                let budget = default_budget.min(compact_window.unwrap_or(default_budget));
                let policy=compaction_policy_key(&options,&state,compact_window)?;
                let status=read_with_busy_retry(control.session,"prompt_window_status",||self.kernel().reader.prompt_window_status(control.session)).await?;
                let disabled=status.policy_key.as_deref()==Some(policy.as_str())&&status.auto_compaction_disabled;
                let hard_exceeded=hard_limit.is_some_and(|limit|token_estimate>limit);
                let proactive=state.config.auto_compaction.enabled&&!disabled&&!proactive_suppressed&&compactions<4&&token_estimate>budget;
                if hard_exceeded||proactive{
                    // The captured round has had no provider effect. End it
                    // before a separate compaction so failed summaries cannot
                    // move its input boundary.
                    let finish=RequestId::new();persist(||round.finish(finish,None,false)).await.map_err(kernel_error)?;
                    if state.config.auto_compaction.enabled&&!disabled&&compactions<4 {
                        compactions+=1;match self.perform_compaction(&attempt,&control,&options,&state,Some(token_estimate),true).await{
                            Ok(CompactionProgress::Committed) => continue,
                            Ok(CompactionProgress::Stopped) => return Ok(()),
                            Ok(CompactionProgress::Unchanged) => {},
                            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                            Err(error) => tracing::warn!(%error,"automatic compaction did not produce a usable checkpoint"),
                        }
                    }
                    if hard_exceeded{return Err(AppError::PromptBudgetExceeded{session_id:control.session.get(),estimated_tokens:token_estimate,limit_tokens:hard_limit.unwrap_or_default()});}
                    proactive_suppressed=true;continue;
                }
                let mut system = system;
                if let Some(context) = switch_context
                    && !self
                        .consume_model_switch_context(control.session, context.id)
                        .await
                    && let Some(text) = &mut system
                {
                    text.truncate(system_len);
                }
                let mut completion=completion_request(&options,system,Vec::new(),bindings);
                completion.prompt_cache_key=Some(session_prompt_cache_key(control.session));
                let model_attempt_hooks = self.imported_model_attempt_hooks(
                    &control, &executor, &context, &round,
                    agena_plugin_host::sdk::ImportedSamplingKind::Sampling,
                ).await;
                let request=KernelRoundRequest::new(round,prompt,completion,Some(control.cancel.clone())).map_err(kernel_error)?
                    .with_model_attempt_hooks(model_attempt_hooks)
                    .with_message_display(message_display_hooks(&executor));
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
                    control.cancel.clone(),
                ).await;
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
                if outcome.cancelled || control.cancel.is_cancelled(){return Err(AppError::Cancelled);}
                if let Some(failure)=outcome.failure {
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
                    let cause = StopHookCause::ProviderFailure { category: failure.category, message: failure.user.fallback.clone() };
                    if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,cause).await?{continue;}
                    structured_round_failure=true;
                    return Err(AppError::Internal(failure.user.fallback));
                }
                model_error_retries = 0;
                let cordis_stop = cordis.is_some()
                    && matches!(outcome.finish_reason, agena_domain::FinishReason::MaxTokens | agena_domain::FinishReason::ContentFilter);
                if let Some(cordis) = cordis {
                    cordis.record_finish(outcome.finish_reason);
                }
                if let Some(observed)=&outcome.usage {usage.add_assign(observed);}
                if let Some(budget)=&agent_budget
                    && (budget.max_tokens.is_some_and(|max|usage.total_tokens()>=max)||budget.max_cost_microusd.is_some_and(|max|usage.effective_cost_usd()*1_000_000.0>=max as f64)){
                        return Err(AppError::AgentBudgetExceeded("the delegated run reached its token or cost budget".into()));
                }
                let mut mod_end_turn = false;
                if !cordis_stop && !outcome.tools.is_empty(){
                    for tool in &outcome.tools{
                        if tool_call_repeats(&recent_tools,&tool.signature){return Err(AppError::Config("the model repeated the same tool call without progress".into()));}
                        recent_tools.push_back(tool.signature.clone());if recent_tools.len()>32{recent_tools.pop_front();}
                    }
                    follow_ups=0;
                    control.phase(agena_domain::ExecutionPhase::ExecutingTools);
                    let observe_batch = executor.plugin_manager().plugins().iter().any(|plugin| {
                        plugin.subscribes(agena_plugin_host::HookSubscription::TOOL_BATCH_AFTER)
                            && executor.plugin_is_enabled(&plugin.key())
                    });
                    let check_end_turn = executor
                        .plugin_manager()
                        .has_imported_tool_run_hooks(|plugin| executor.plugin_is_enabled(plugin))
                        || executor
                            .plugin_manager()
                            .has_imported_tool_call_hooks(|plugin| executor.plugin_is_enabled(plugin));
                    let batch_ids = (observe_batch || check_end_turn)
                        .then(|| outcome.tools.iter().map(|call| call.tool.id()).collect::<Vec<_>>());
                    let max=state.config.max_concurrent_tools.max(1);
                    let tools=stream::iter(outcome.tools.into_iter().map(|tool|{
                        let executor=executor.clone();let control=control.clone();let state=state.clone();let model=options.model.clone();
                        let manager = self.clone();
                        async move {
                            agena_runtime_tools::tool::run_tool_task(Box::pin(async move {
                                Box::pin(manager.dispatch_tool_api(tool, executor, control, state, model)).await
                            })).await.map_err(tool_error)?
                        }
                    })).buffer_unordered(max).collect::<Vec<_>>().await;
                    for result in tools {result?;}
                    if let Some(batch) = batch_ids.as_deref().filter(|_| observe_batch) {
                        self.after_tool_batch(&attempt, &control, &state, &executor, batch).await?;
                    }
                    if let Some(ids) = batch_ids.as_deref().filter(|_| check_end_turn) {
                        mod_end_turn = self.tool_batch_requested_end_turn(control.session, ids).await;
                    }
                    if !mod_end_turn {
                        continue;
                    }
                }
                if mod_end_turn || cordis_stop || (!outcome.follow_up_requested && outcome.finish_reason!=agena_domain::FinishReason::MaxTokens) {
                    let conditions=self.stop_conditions(control.session,&state).await?;
                    let stop=RequestId::new();
                    let decision=persist(||attempt.prepare_stop(stop,conditions.clone())).await.map_err(kernel_error)?.value;
                    match decision {
                        agena_storage::kernel::StopDecision::Continue=>continue,
                        agena_storage::kernel::StopDecision::AwaitingBackground=>{
                            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,StopHookCause::AwaitingBackground(&executor)).await?{continue;}
                        },
                        agena_storage::kernel::StopDecision::Ready=>{
                            if !verification_reminded && prompt_inputs.tools_enabled && !context.agent_assignment.verification_commands.is_empty() {
                                verification_reminded = true;
                                let can_run_checks = executor.available_execution_tools_async().await
                                    .iter().any(|tool| tool.canonical_name() == "agena.shell.exec");
                                if can_run_checks && self.remind_agent_verification(&attempt,&control,&context.agent_assignment).await? {continue;}
                            }
                            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,StopHookCause::Completed).await?{continue;}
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
                follow_ups+=1;if follow_ups>=4{return Err(AppError::Config("the model reached the continuation limit".into()));}
            }
            let budget_error=AppError::ModelTurnBudgetExhausted{max_turns};
            if self.stop_hook_followup(&attempt,&control,&state,&mut stop_follow_ups,&mut stop_hook_active,StopHookCause::LocalFailure(budget_error.public_message().to_owned())).await?{
                provider_calls=0;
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
        if completed && execution.purpose == ExecutionPurpose::Message {
            self.observe_imported_turn((*execution).clone(), state.clone());
        }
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

    async fn stop_before_claim(
        &self,
        control: &RunControl,
        reason: String,
    ) -> Result<DriveExit, AppError> {
        use agena_runtime_contracts::part_content::{HookContent, hook_notice_text};

        let notice = hook_notice_text(&HookContent {
            hook: "session.start".into(),
            summary: "SessionStart hook stopped this turn".into(),
            detail: Some(reason),
            ..Default::default()
        })?;
        let command = RequestId::new();
        match persist(|| {
            self.kernel().executor.cancel_next_generation(
                command,
                control.session,
                control.execution,
                control.generation,
                notice.clone(),
            )
        })
        .await
        {
            Ok(_) => {
                if let Some(pending) = self.plugin_session_starts.lock().get_mut(&control.session) {
                    pending.pop_front();
                }
                Ok(DriveExit::Settled)
            }
            Err(KernelError::QueuePaused) => Ok(DriveExit::QueuePaused),
            Err(KernelError::QueueOutOfOrder | KernelError::StaleAttempt) => Ok(DriveExit::Settled),
            Err(error) => Err(kernel_error(error)),
        }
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
        let cordis_reads = Arc::new(tokio::sync::Mutex::new(cordis_workflows::CordisToolReads::default()));
        self.tools.lock().unwrap_or_else(|p| p.into_inner()).insert(
            key,
            LiveTool {
                tool: tool.clone(),
                control: control.clone(),
                cancel: cancel.clone(),
                permit: permit_slot.clone(),
                permissions: Default::default(),
                cordis_reads: cordis_reads.clone(),
            },
        );
        let _registration = ActiveToolRegistration { manager: self, key };
        let mut applied_invocation = invocation.clone();
        let mut duration_ms = None;
        let runtime = tokio::runtime::Handle::current();
        let manager = self.clone();
        let executor = executor.with_cancellation_token(Some(cancel.clone()));
        let authorizer = executor.clone();
        let authority_tool = tool.clone();
        let authority_control = control.clone();
        let authority_state = state.clone();
        let executor = executor.with_media_input_binder(super::media::tool_media_input_binder(
            media_target.clone(),
            state.providers.clone(),
        ));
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
        let effect = executor.run_imported_tool_call(&invocation, key.0, key.1, |invocation| {
            let executor = &executor;
            let tool = &tool;
            let control = &control;
            let cancel = &cancel;
            let state = &state;
            let permit_slot = &permit_slot;
            let applied_invocation = &mut applied_invocation;
            let duration_ms = &mut duration_ms;
            Box::pin(async move {
                let prepared = executor.prepare_invocation(&invocation, key.0, key.1).await?;
                let (invocation, shell) = executor.prepare_shell_invocation(&prepared.invocation, key.0, key.1).await?;
                *applied_invocation = invocation.clone();
                self.authorize_tool(
                    tool,
                    PermissionInvocation {
                        tool: &invocation,
                        run_mod_check: true,
                        hook_ask: prepared.permission_ask.as_deref(),
                    },
                    executor, control, state,
                ).await?;
                let executor = self.sandbox_executor_for_session(executor, key.0).await?;
                if cancel.is_cancelled() {
                    return Err(ToolError::Cancelled);
                }
                let output = match executor.streaming_content_kind(&invocation)? {
                    Some(kind) => Some(crate::tool::ToolOutputStreams::open(tool, kind).await
                        .map_err(|error| ToolError::invalid_input(error.to_string()))?),
                    None => None,
                };
                let permit = tokio::select! {
                    _ = cancel.cancelled() => return Err(ToolError::Cancelled),
                    permit = state.tools.clone().acquire_owned() => permit.map_err(|_| ToolError::Cancelled)?,
                };
                *permit_slot.lock().await = Some(permit);
                let started = std::time::Instant::now();
                let result = executor.run_authorized_tool(&invocation, crate::tool::ToolRuntimeContext {
                    session_id: Some(key.0),
                    call_id: Some(key.1),
                    prepared_shell_command: shell,
                    launch_provenance: None,
                    output,
                    tool: Some(tool.clone()),
                }).await;
                *duration_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                permit_slot.lock().await.take();
                if let Err(ToolError::UserInputRequired(input)) = result {
                    return match self.request_host_user_input(key.0, key.1, *input).await {
                        Ok(_) if cancel.is_cancelled() => Err(ToolError::Cancelled),
                        Ok(response) => Ok(super::host::input_execution(response)),
                        Err(AppError::Cancelled) => Err(ToolError::Cancelled),
                        Err(error) => Err(ToolError::invalid_input(error.to_string())),
                    };
                }
                let mut execution = result?;
                if let Some(title) = prepared.title_override {
                    execution.view.set_title(title);
                }
                execution.view.metadata.extend(prepared.metadata);
                execution.view.additional_context.splice(..0, prepared.additional_context);
                Ok(execution)
            })
        }).await;
        permit_slot.lock().await.take();
        // The effect is now over. Everything below only retries persistence of
        // this exact observed value, never invocation preparation or execution.
        let mut failed = None;
        let (phase, value, blobs) = match effect {
            Ok(execution) => match self
                .prepare_tool_result(
                    &tool,
                    control.session,
                    &media_target,
                    &state.providers,
                    &executor,
                    &applied_invocation,
                    &execution,
                )
                .await
            {
                Ok((value, blobs)) => (ToolPhase::Succeeded, value, blobs),
                Err(error) => {
                    let failure = error.failure();
                    let mut value = failure_result_value(&failure, &applied_invocation);
                    value["capture_error"] = json!(
                        "the external effect completed, but its result could not be prepared"
                    );
                    (ToolPhase::Failed, value, Vec::new())
                }
            },
            Err(error) => {
                let cancelled = matches!(error, ToolError::Cancelled);
                let automatic_denial = match &error {
                    ToolError::PolicyDenied(denial)
                        if denial.authority
                            == agena_domain::PermissionAuthorityKind::AutoApprovalModel =>
                    {
                        Some(denial.reason.clone())
                    }
                    _ => None,
                };
                let failure = tool_error(error).failure();
                let value = failure_result_value(&failure, &applied_invocation);
                if !cancelled {
                    failed = Some((failure, automatic_denial));
                }
                (
                    if cancelled {
                        ToolPhase::Cancelled
                    } else {
                        ToolPhase::Failed
                    },
                    value,
                    Vec::new(),
                )
            }
        };
        let claims = cordis_reads.lock().await.seal();
        let activity_reads = if phase == ToolPhase::Succeeded {
            claims.iter().map(|claim| claim.read).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let result = ToolResult { phase, value };
        let command = RequestId::new();
        let committed = persist(|| {
            tool.complete_with_activity_reads(command, result.clone(), &blobs, &activity_reads)
        })
        .await;
        drop(claims);
        if committed.is_ok()
            && let Some((failure, automatic_denial)) = failed
        {
            executor
                .broadcast_tool_failure(
                    &applied_invocation,
                    key.0,
                    key.1,
                    &failure,
                    duration_ms,
                    automatic_denial,
                )
                .await;
        }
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
        invocation: PermissionInvocation<'_>,
        executor: &ToolExecutor,
        control: &Arc<RunControl>,
        state: &ExecutionState,
    ) -> Result<(), ToolError> {
        let checks = executor
            .collect_permission_checks_for_invocation_in_session(
                invocation.tool,
                Some(control.session.get()),
            )
            .await?;
        self.authorize_checks_for_invocation(
            tool,
            checks,
            executor,
            control,
            state,
            Some(invocation),
        )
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
        self.authorize_checks_for_invocation(tool, checks, executor, control, state, None)
            .await
    }

    async fn authorize_checks_for_invocation(
        &self,
        tool: &ToolHandle,
        checks: Vec<agena_tool::ToolPermissionCheck>,
        executor: &ToolExecutor,
        control: &Arc<RunControl>,
        state: &ExecutionState,
        invocation: Option<PermissionInvocation<'_>>,
    ) -> Result<(), ToolError> {
        let (permissions, cancel) = self
            .tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(control.session.get(), tool.id().get()))
            .map(|live| (live.permissions.clone(), live.cancel.clone()))
            .ok_or(ToolError::Cancelled)?;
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
        let mut imported = match invocation {
            Some(invocation)
                if invocation.hook_ask.is_some()
                    || (invocation.run_mod_check && executor.has_imported_tool_check_hooks()) =>
            {
                self.imported_permission_decision(
                    invocation,
                    &checks,
                    executor,
                    control,
                    tool.id().get(),
                    workspace,
                )
                .await?
            }
            _ => None,
        };
        let invocation = invocation.map(|invocation| invocation.tool);
        let mut granted = tokio::select! {
            _ = cancel.cancelled() => return Err(ToolError::Cancelled),
            granted = permissions.lock() => granted,
        };
        for check in checks {
            if cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            let action_key = permission_key(&check.action)
                .map_err(|e| ToolError::invalid_input(e.to_string()))?;
            let resolution = self
                .resolve_tool_permission(&action_key, &check.decision, control.session, workspace)
                .await?;
            let decision = resolution.decision.clone();
            // A mod decision applies to this invocation. The remaining resource
            // checks keep their own rules and their own approval state.
            let ask = imported
                .take()
                .map(|verdict| verdict.apply(&check.action, &resolution))
                .transpose()?
                .flatten();
            let grant_key = match &check.action {
                PermissionAction::NetworkAccess { host, port, .. } => {
                    serde_json::to_string(&("network", host, port))
                        .map_err(|e| ToolError::invalid_input(e.to_string()))?
                }
                _ => action_key.clone(),
            };
            // Re-read policy/rules even for a grant made earlier in this call:
            // a newly effective deny always wins over a remembered grant.
            if ask.is_none()
                && !matches!(decision, PermissionDecision::Deny { .. })
                && granted.contains(&grant_key)
            {
                continue;
            }
            let automatic = matches!(decision, PermissionDecision::Auto { .. });
            let decision = if let PermissionDecision::Auto { ref reason } = decision {
                let judge = if let Some(tool_invocation) = invocation
                    && executor.has_imported_tool_judge_hooks()
                {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(ToolError::Cancelled),
                        verdict = executor.run_imported_tool_judge(
                            tool_invocation,
                            control.session.get(),
                            tool.id().get(),
                            reason.clone(),
                        ) => verdict,
                    }
                } else {
                    agena_plugin_host::host::ImportedToolJudgeDecision::Abstain
                };
                match judge {
                    agena_plugin_host::host::ImportedToolJudgeDecision::Approve => {
                        PermissionDecision::Allow
                    }
                    agena_plugin_host::host::ImportedToolJudgeDecision::Deny { reason } => {
                        PermissionDecision::Deny { reason }
                    }
                    agena_plugin_host::host::ImportedToolJudgeDecision::Abstain => {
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
                    }
                }
            } else {
                decision
            };
            let decision = match (decision, ask) {
                (PermissionDecision::Allow | PermissionDecision::Ask { .. }, Some(reason)) => {
                    PermissionDecision::Ask { reason }
                }
                (decision, _) => decision,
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
                                agena_domain::PermissionAuthorityKind::StaticPolicy,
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
                            authority: if automatic {
                                agena_domain::PermissionAuthorityKind::AutoApprovalModel
                            } else {
                                authority
                            },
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
                        _ => invocation
                            .map_or_else(|| "resource".to_owned(), |tool| tool.name.clone()),
                    };
                    let notify_plugin = state
                        .executor
                        .plugin_manager()
                        .dispatch_permission_request(agena_plugin_host::PermissionRequestInput {
                            session_id: control.session.get(),
                            tool_name: tool_name.clone(),
                            action: action_key.clone(),
                            description: reason.clone(),
                            tool_input: invocation
                                .map(|tool| serde_json::Value::from(tool.input.clone())),
                            tool_cwd: invocation
                                .and_then(|tool| {
                                    executor
                                        .shell_hook_cwd(tool, Some(control.session.get()))
                                        .ok()
                                        .flatten()
                                })
                                .map(|path| path.to_string_lossy().into_owned()),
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
                        description: reason.clone(),
                    };
                    let interaction =
                        persist(|| tool.request_interaction(command, request.clone()))
                            .await
                            .map_err(|e| ToolError::invalid_input(e.to_string()))?
                            .value;
                    control.phase(agena_domain::ExecutionPhase::AwaitingInteraction);
                    let _channel_relays = self.relay_claude_channel_permission(
                        control,
                        interaction,
                        &tool_name,
                        &reason,
                        invocation.map(|tool| &tool.input),
                    );
                    let decision = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(AppError::Cancelled),
                        decision = self.wait_permission_interaction(control, interaction, executor, reason) => decision,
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

    pub(super) async fn resolve_tool_permission(
        &self,
        action_key: &str,
        base: &PermissionDecision,
        session: SessionId,
        workspace: Option<i64>,
    ) -> Result<PermissionResolution, ToolError> {
        let rules = self
            .permission_rule_rows(Some(action_key), Some(session.get()), workspace)
            .await
            .map_err(|error| ToolError::invalid_input(error.to_string()))?
            .into_iter()
            .map(|rule| agena_permission::RuleEntry {
                id: rule.id,
                revision_ms: rule.updated_at_ms.or(rule.created_at_ms),
                scope: rule.scope,
                source: rule.source,
                reason: rule.reason,
                operator: rule.operator,
                mode: rule.mode,
            })
            .collect::<Vec<_>>();
        Ok(agena_permission::apply_rules(base, &rules))
    }

    async fn stop_hook_followup(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        state: &ExecutionState,
        count: &mut usize,
        stop_hook_active: &mut bool,
        cause: StopHookCause<'_>,
    ) -> Result<bool, AppError> {
        if control.cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let plugins = state.executor.plugin_manager();
        let claude_only = match &cause {
            StopHookCause::AwaitingBackground(executor) => {
                if !plugins.has_imported_claude_stop_hook(|key| executor.plugin_is_enabled(key)) {
                    return Ok(false);
                }
                Some(*executor)
            }
            _ => None,
        };
        let last = self
            .final_text_for(control.session, Some(control.execution), 64 * 1024)
            .await?;
        let (run_error, provider_failure) = match cause {
            StopHookCause::Completed | StopHookCause::AwaitingBackground(_) => (None, None),
            StopHookCause::ProviderFailure { category, message } => (Some(message), Some(category)),
            StopHookCause::LocalFailure(message) => (Some(message), None),
        };
        let subagent = if plugins.plugins().iter().any(|plugin| {
            plugin.agent_plugin().is_some()
                && plugin.subscribes(agena_plugin_host::sdk::HookSubscription::AGENT_STOP)
        }) {
            let config = self
                .kernel()
                .reader
                .configuration(control.session)
                .await
                .map_err(kernel_error)?;
            config
                .parent_session_id
                .filter(|_| config.relation_kind.is_subagent())
                .map(|parent| {
                    let profile = state
                        .config
                        .effective_profile_name(config.profile.as_deref(), config.relation_kind);
                    agena_plugin_host::sdk::SubagentHookContext {
                        parent_session_id: parent.get(),
                        agent_type: plugins.imported_subagent_type(profile),
                        name: config.agent.as_ref().map(|agent| agent.name.clone()),
                        team_name: config.team_name.clone(),
                    }
                })
        } else {
            None
        };
        let input = agena_plugin_host::AgentStopInput {
                    session_id: control.session.get(),
                    execution_id: Some(control.execution.to_string()),
                    model: Some(control.model.model_id.to_string()),
                    // A previous stop hook already forced this execution to
                    // continue. Plugins can prevent accidental recursive vetoes.
                    stop_hook_active: *stop_hook_active,
                    last_assistant_message: last,
                    run_error,
                    provider_failure,
                    subagent,
        };
        let cancellation = Some(control.cancel.clone());
        let result = if let Some(executor) = claude_only {
            plugins.dispatch_imported_claude_stop(input, cancellation, |key| executor.plugin_is_enabled(key)).await
        } else {
            plugins.dispatch_agent_stop_cancellable(input, cancellation).await
        };
        let dispatch = match result {
            Ok(dispatch) => dispatch,
            Err(error) => {
                if control.cancel.is_cancelled() {
                    return Err(AppError::Cancelled);
                }
                tracing::warn!(%error,"agent.stop hook failed");
                return Ok(false);
            }
        };
        self.flush_hook_runs(attempt, control.session, state)
            .await?;
        let plan_autorun = dispatch.patch.reason.as_deref() == Some("workflow plan autorun");
        if dispatch.patch.continue_with_message.is_none() {
            return Ok(false);
        }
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
        Ok(true)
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

    async fn wait_permission_interaction(
        &self,
        control: &RunControl,
        interaction: InteractionId,
        executor: &ToolExecutor,
        reason: String,
    ) -> Result<InteractionDecision, AppError> {
        let wait = self.wait_interaction(control.session, interaction, Some(&control.cancel));
        if !executor.plugin_manager().has_imported_notification_hooks() {
            return wait.await;
        }
        tokio::pin!(wait);
        tokio::select! {
            biased;
            decision = &mut wait => decision,
            _ = tokio::time::sleep(Duration::from_secs(6)) => {
                let executor = executor.clone();
                let session = control.session.get();
                tokio::spawn(async move {
                    executor.plugin_manager().broadcast_imported_notification(
                        agena_plugin_host::NotificationInput {
                            kind: "permission_prompt".into(),
                            session_id: Some(session),
                            title: "Permission required".into(),
                            message: reason,
                            payload: json!({"request_id":interaction.get()}),
                        },
                        |plugin| executor.plugin_is_enabled(plugin),
                    ).await;
                });
                wait.await
            }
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
        self.prepare_options_for_context(&context, options, state)
    }

    fn prepare_options_for_context(
        &self,
        context: &ToolContext,
        options: &mut SessionRunOptions,
        state: &ExecutionState,
    ) -> Result<(), AppError> {
        let selection = state
            .config
            .default_selection
            .overlay_with_cascade(&context.selection);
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
        if let Some((_, agent)) = state.config.claude_agent(context.profile.as_deref())
            && let Some(effort) = agent.effort
            && state.providers.model_thinking_modes(&options.model)?.iter()
                .any(|mode| mode.selector().as_deref() == Some(effort.as_ref()))
        {
            options.thinking_mode = Some(effort.to_string());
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
    pub async fn session_run_options(&self, id: i64) -> Result<SessionRunOptions, AppError> {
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
fn compaction_policy_key(
    options: &SessionRunOptions,
    state: &ExecutionState,
    compact_window: Option<u64>,
) -> Result<String, AppError> {
    use sha2::{Digest, Sha256};
    let route = state.providers.media_route_binding(&options.model)?;
    let facts = serde_json::to_vec(&(
        crate::COMPACTION_POLICY_VERSION,
        &options.model,
        route,
        options.max_output_tokens,
        &options.thinking_mode,
        &options.speed_mode,
        state.config.auto_compaction.reserved_tokens,
        state.governor.max_prompt_chars(),
    ))?;
    let mut fingerprint = Sha256::new();
    fingerprint.update(facts);
    if let Some(window) = compact_window {
        fingerprint.update(window.to_le_bytes());
    }
    Ok(hex::encode(fingerprint.finalize()))
}

async fn session_project_guidance(
    executor: &ToolExecutor,
    claude_agent: Option<&(agena_plugin_host::sdk::PluginKey, agena_plugin_host::agent_plugin::ClaudeAgentOptions)>,
) -> (String, Vec<agena_plugin_host::sdk::ImportedInstructionFile>) {
    let omit_claude_md = claude_agent.is_some_and(|(_, agent)| agent.omit_claude_md);
    let (mut guidance, files) = executor.load_initial_project_instructions_async(omit_claude_md).await;
    if let Some((plugin, agent)) = claude_agent {
        guidance.push_str(&executor.preload_claude_agent_skills(plugin, &agent.skills).await);
        guidance.push_str(&executor.preload_claude_agent_memory(plugin, agent).await);
    }
    (guidance, files)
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
    pub async fn compaction_status(&self, id: i64) -> Result<PromptWindowStatus, AppError> {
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
        let compact_window = state.config.claude_agent(context.profile.as_deref()).and_then(|(_, agent)| agent.auto_compact_window);
        let policy = compaction_policy_key(&options, &state, compact_window)?;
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
    ) -> Result<CompactionProgress, AppError> {
        let hooks = state.executor.plugin_manager();
        let custom_instructions = (!automatic)
            .then(|| options.system.as_deref())
            .flatten()
            .filter(|text| !text.trim().is_empty());
        let instructions = tokio::select! {
            biased;
            _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
            result = hooks.dispatch_compaction_before(agena_plugin_host::CompactionBeforeInput {
                session_id: control.session.get(),
                model: options.model.model_id.to_string(),
                automatic,
                estimated_tokens: before_tokens,
                custom_instructions: custom_instructions.map(str::to_owned),
            }) => result.map_err(|error| AppError::Config(error.diagnostic_message().to_owned()))?,
        };
        let outcome = self
            .perform_compaction_inner(
                attempt,
                control,
                options,
                state,
                before_tokens,
                custom_instructions,
                &instructions,
            )
            .await;
        let after_stop =
            hooks
                .broadcast_compaction_after(agena_plugin_host::CompactionAfterInput {
                    session_id: control.session.get(),
                    model: options.model.model_id.to_string(),
                    automatic,
                    status: match &outcome {
                        Ok(Some(_)) => "committed",
                        Ok(None) => "unchanged",
                        Err(AppError::Cancelled) => "cancelled",
                        Err(_) => "error",
                    }
                    .to_owned(),
                    compact_summary: outcome.as_ref().ok().and_then(Option::as_deref).map(
                        |summary| {
                            let end = summary.floor_char_boundary(summary.len().min(128 * 1024));
                            summary[..end].to_owned()
                        },
                    ),
                })
                .await;
        if outcome?.is_none() {
            return Ok(CompactionProgress::Unchanged);
        }
        if after_stop.is_some() {
            if let Err(error) = self.flush_hook_runs(attempt, control.session, state).await {
                tracing::warn!(session_id = control.session.get(), %error, "could not record PostCompact stop");
            }
            return Ok(CompactionProgress::Stopped);
        }
        let patch = tokio::select! {
            biased;
            _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
            patch = self.run_session_start_hooks(
                control.session,
                state,
                agena_plugin_host::SessionStartSource::Compact,
                Some(&options.model),
            ) => patch?,
        };
        if let Some(patch) = patch {
            self.deliver_session_start_context(control.session, patch.additional_context)
                .await?;
            if automatic && patch.stop_reason.is_some() {
                if let Err(error) = self.flush_hook_runs(attempt, control.session, state).await {
                    tracing::warn!(session_id = control.session.get(), %error, "could not record SessionStart stop after compaction");
                }
                return Ok(CompactionProgress::Stopped);
            } else if patch.stop_reason.is_some() {
                self.remember_session_start(control.session, patch.stop_reason);
            }
        }
        Ok(CompactionProgress::Committed)
    }

    #[allow(clippy::too_many_arguments)]
    async fn perform_compaction_inner(
        &self,
        attempt: &AttemptHandle,
        control: &RunControl,
        options: &SessionRunOptions,
        state: &ExecutionState,
        before_tokens: Option<u64>,
        custom_instructions: Option<&str>,
        hook_instructions: &str,
    ) -> Result<Option<String>, AppError> {
        control.phase(agena_domain::ExecutionPhase::PreparingModel);
        let context = self
            .execution_context_with_state(control.session, state)
            .await?;
        let claude_agent = state.config.claude_agent(context.profile.as_deref());
        let compact_window = claude_agent.and_then(|(_, agent)| agent.auto_compact_window);
        let policy = compaction_policy_key(options, state, compact_window)?;
        let status = self
            .kernel()
            .reader
            .prompt_window_status(control.session)
            .await
            .map_err(kernel_error)?;
        let native_unavailable = status.policy_key.as_deref() == Some(policy.as_str())
            && status.native_compaction_unavailable;
        let executor = state.executor.for_session_context_async(&context).await;
        const COMPACTION_PROMPT: &str = "Summarize the conversation for the next assistant continuation. Preserve user instructions, decisions, implementation state, exact paths and identifiers, unfinished work, and tool outcomes. Omit repetition. Return only the compact checkpoint text. Do not perform work or call tools.";
        let native = state.providers.native_compaction_enabled(&options.model)?;
        let bindings = if state.providers.agena_tool_mode(&options.model)?.is_disabled() {
            Vec::new()
        } else {
            agena_tool_api::ToolApiRegistry.definitions()
        };
        let request_layer = super::session_prompt::request_system_layer(options.system.as_deref());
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
            tools_enabled: !bindings.is_empty(),
        };
        let resolution = self
            .session_system_prompt(&executor, state, &prompt_inputs, context.profile.as_deref())
            .await?;
        let mut compaction_prompt = COMPACTION_PROMPT.to_owned();
        if let Some(custom) = custom_instructions {
            compaction_prompt.push_str("\n\nUser's instructions for the summary:\n");
            compaction_prompt.push_str(custom);
        }
        if !hook_instructions.is_empty() {
            compaction_prompt.push_str("\n\nCompaction hook instructions:\n");
            compaction_prompt.push_str(hook_instructions);
        }
        let compaction_instruction_tokens =
            crate::estimate_prompt_tokens_from_chars(compaction_prompt.chars().count());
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
            let round = persist(|| attempt.begin_compaction(command, limit))
                .await
                .map_err(kernel_error)?
                .value;
            let facts = round.prompt().await.map_err(kernel_error)?;
            let through = facts
                .entries
                .iter()
                .rev()
                // A cleared-context marker is a boundary, not compactable
                // content: choosing it would leave the checkpoint where it is.
                .find(|entry| {
                    !matches!(
                        entry.entry.payload,
                        EntryPayload::Compaction { .. } | EntryPayload::ContextCleared { .. }
                    )
                })
                .map(|entry| entry.entry.id);
            let Some(through) = through else {
                if status.checkpoint_entry_id.is_none() {
                    return Err(AppError::Config("there is no history to compact".into()));
                }
                // The checkpoint already covers every eligible entry. Retain
                // a visible unchanged outcome without sending another model
                // request or installing a second checkpoint.
                let open = RequestId::new();
                persist(|| round.begin_text(open, false))
                    .await
                    .map_err(kernel_error)?;
                let finish = RequestId::new();
                persist(|| round.finish(finish, None, true))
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
                return Ok(None);
            };
            let mut prompt = self
                .prompt_hydrator
                .hydrate_with_executor(
                    &self.kernel().reader,
                    facts,
                    &options.model,
                    native,
                    &executor,
                    context.conversation.as_ref(),
                )
                .await
                .map_err(kernel_error)?;
            let mut system_text = resolution.text.clone();
            state
                .processor
                .transform_model_input(
                    &executor,
                    control.session.get(),
                    context.effective_workspace_root.as_deref(),
                    &mut system_text,
                    &resolution.fragments,
                    prompt.turns_mut(),
                )
                .await?;
            let estimate = prompt
                .estimate_tokens(Some(system_text.as_str()), &bindings)
                .map_err(kernel_error)?
                .saturating_add(compaction_instruction_tokens);
            if hard_limit.is_none_or(|hard| estimate <= hard) {
                break (round, prompt, system_text, through, estimate);
            }
            let finish = RequestId::new();
            persist(|| round.finish(finish, None, false))
                .await
                .map_err(kernel_error)?;
            if limit == minimum {
                let command = RequestId::new();
                persist(|| {
                    attempt.record_compaction(
                        command,
                        policy.clone(),
                        CompactionPolicyOutcome::Failed,
                    )
                })
                .await
                .map_err(kernel_error)?;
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
        completion.prompt_cache_key = Some(session_prompt_cache_key(control.session));
        prompt.install(&mut completion);
        // Publish an owned compaction part before awaiting the provider. Its
        // empty text stream carries the running lifecycle, and is reused for
        // the eventual checkpoint rather than exposed as an assistant answer.
        let open = RequestId::new();
        let output = persist(|| round.begin_text(open, false))
            .await
            .map_err(kernel_error)?
            .value;
        let model_attempt_hooks = self.imported_model_attempt_hooks(
            control, &executor, &context, &round,
            agena_plugin_host::sdk::ImportedSamplingKind::ForegroundCompaction,
        ).await;
        let effect=async {
            let mut native_context=None;
            let mut native_usage = None;
            if native&&!native_unavailable {
                let mut native_request = completion.clone();
                native_request.disable_tools = true;
                let future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.compact_conversation_observed(&options.model,native_request,model_attempt_hooks.as_ref()));
                let output=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=future=>result};
                match output {
                    Ok(Some(output)) if output.has_checkpoint()=>{
                        let summary=native_portable_summary(&output)?;
                        let agena_provider::ProviderCompactionOutput::OpenAiResponses { items, usage, .. } = output;
                        let context = agena_provider::ProviderCompactionContext::OpenAiResponses{items};
                        if let Some(summary)=summary{return Ok(Some((summary,Some(context),usage)));}
                        native_context=Some(context);
                        native_usage=usage;
                    },
                    Ok(Some(_))=>return Ok(None),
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
            let max_output = completion.max_output_tokens.unwrap_or(8192).min(8192);
            let mut warm_request = completion.clone();
            warm_request.disable_tools = bindings.is_empty();
            warm_request.turns.push(agena_provider::CompletionInputRun {
                role: agena_domain::Role::User,
                parts: vec![agena_provider::CompletionInputPart::Text {
                    text: compaction_prompt.clone(),
                }],
                provider_state: Default::default(),
            });
            warm_request.max_output_tokens = Some(max_output);
            crate::prompt_budget::align_output_token_overrides(&mut warm_request.request_override, max_output);
            state.processor.apply_chat_params_hook(options.model.provider_id.as_ref(),options.model.model_id.as_ref(),control.session.get(),&mut warm_request,Some(control.cancel.clone())).await;
            let future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.complete_observed(&options.model,warm_request,model_attempt_hooks.as_ref()));
            let mut response=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=future=>result?};
            if response.text.trim().is_empty() && !bindings.is_empty() {
                tracing::debug!("warm-cache compaction returned no summary text; retrying with tools disabled");
                let mut strict_request = completion;
                strict_request.disable_tools = true;
                strict_request.system = Some(compaction_prompt);
                strict_request.max_output_tokens = Some(max_output);
                crate::prompt_budget::align_output_token_overrides(&mut strict_request.request_override, max_output);
                state.processor.apply_chat_params_hook(options.model.provider_id.as_ref(),options.model.model_id.as_ref(),control.session.get(),&mut strict_request,Some(control.cancel.clone())).await;
                let retry_future=crate::provider::with_request_cancellation(Some(control.cancel.clone()),state.providers.complete_observed(&options.model,strict_request,model_attempt_hooks.as_ref()));
                response=tokio::select!{_ = control.cancel.cancelled()=>return Err(AppError::Cancelled),result=retry_future=>result?};
            }
            if response.text.trim().is_empty(){return Err(AppError::EmptyResponse);}
            if response.text.len()>1024*1024{return Err(AppError::Config("compaction summary exceeds its byte budget".into()));}
            if let Some(usage) = native_usage {
                let total = response.usage.get_or_insert_default();
                let request_usage = total.request_usage_snapshot();
                total.add_assign(&usage);
                total.request_usage = Some(request_usage);
            }
            Ok(Some((response.text,native_context,response.usage)))
        }.await;
        let (summary, compaction, usage) = match effect {
            Ok(Some(value)) => value,
            Ok(None) => {
                let finish = RequestId::new();
                persist(|| round.finish(finish, None, true))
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
                return Ok(None);
            }
            Err(error) => {
                let finish = RequestId::new();
                let failure = error.failure();
                let mut recorded = super::super::kernel::KernelProviderState::new(
                    options.model.clone(),
                    Value::Null,
                );
                recorded.failure = Some(failure);
                let value = serde_json::to_value(recorded)?;
                persist(|| round.finish(finish, Some(value.clone()), false))
                    .await
                    .map_err(kernel_error)?;
                if !matches!(error, AppError::Cancelled) {
                    let command = RequestId::new();
                    persist(|| {
                        attempt.record_compaction(
                            command,
                            policy.clone(),
                            CompactionPolicyOutcome::Failed,
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                }
                return Err(error);
            }
        };
        // The provider result is retained from this point. Storage retries
        // below only persist that result, including its exact native replay.
        super::results::append_text_chunks(&output, &summary)
            .await
            .map_err(kernel_error)?;
        let native = compaction.is_some();
        let replacement_tokens = crate::estimate_prompt_tokens_from_chars(
            summary.len().saturating_add(
                compaction
                    .as_ref()
                    .map(|value| serde_json::to_vec(value).map(|v| v.len()))
                    .transpose()?
                    .unwrap_or_default(),
            ),
        );
        let after_tokens = before_tokens.map(|before| {
            before
                .saturating_sub(prefix_tokens)
                .saturating_add(replacement_tokens)
        });
        let mut provider =
            super::super::kernel::KernelProviderState::new(options.model.clone(), Value::Null);
        provider.compaction = compaction;
        provider.usage = usage;
        let provider = serde_json::to_value(provider)?;
        let commit = RequestId::new();
        persist(|| round.commit_compaction(commit, output.id(), through, Some(provider.clone())))
            .await
            .map_err(kernel_error)?;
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
        if !context.project_instructions_on_demand {
            let (_, instruction_files) = session_project_guidance(&executor, claude_agent).await;
            executor.notify_project_instructions_loaded(
                control.session.get(),
                instruction_files,
                true,
            );
        }
        Ok(Some(summary))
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
        // Context is a bounded recent history page; it never loads a session
        // aggregate. User instructions remain present through the checkpoint.
        let history = self.kernel().reader.history(session, None, 64).await.ok()?;
        let mut transcript = String::new();
        for entry in history.entries.iter().rev() {
            match &entry.payload {
                EntryPayload::User {
                    document,
                    author,
                    origin,
                    ..
                } => {
                    if let Some(line) = crate::session::kernel::input::message_source_line(
                        author.as_ref(),
                        origin.as_ref(),
                    ) {
                        transcript.push_str(&line);
                        transcript.push('\n');
                    }
                    for node in &document.0 {
                        if let ComposerNode::Text { text } = node {
                            transcript.push_str(text);
                            transcript.push('\n');
                        }
                    }
                }
                EntryPayload::PluginPrompt(prompt) => {
                    if let Some(line) = crate::session::kernel::input::message_source_line(
                        Some(&prompt.author),
                        None,
                    ) {
                        transcript.push_str(&line);
                        transcript.push('\n');
                    }
                    transcript.push_str(&prompt.text);
                    transcript.push('\n');
                }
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
                        DecodedNotice::Failure(Err(error)) => tracing::warn!(
                            session_id = session.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode execution failure notice for permission context",
                                error,
                            ),
                            "execution failure notice could not be decoded; omitting it from permission context"
                        ),
                        _ => {}
                    }
                    let Some(message) = decoded.model_text() else {
                        continue;
                    };
                    transcript.push_str(message);
                    transcript.push('\n');
                }
                _ => {}
            }
        }
        if transcript.len() > 16 * 1024 {
            let mut start = transcript.len() - 16 * 1024;
            while !transcript.is_char_boundary(start) {
                start += 1;
            }
            transcript = transcript[start..].into();
        }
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
}
fn native_portable_summary(
    output: &agena_provider::ProviderCompactionOutput,
) -> Result<Option<String>, AppError> {
    let agena_provider::ProviderCompactionOutput::OpenAiResponses { items, .. } = output;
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

fn failure_result_value(failure: &agena_failure::Failure, invocation: &ToolInvocation) -> Value {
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
        "invocation": public_invocation,
        "metadata": {},
    })
}

fn tool_call_repeats(recent: &std::collections::VecDeque<String>, signature: &str) -> bool {
    recent
        .iter()
        .filter(|seen| seen.as_str() == signature)
        .count()
        >= 4
}

#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod failure_result_tests;
#[cfg(test)]
mod stop_hook_tests;
mod tool_batch;
