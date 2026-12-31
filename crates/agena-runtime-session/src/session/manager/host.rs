//! Host callbacks use the currently running tool capability. They never find
//! a mutable transcript part and cannot recover authority from an integer ID.
use super::*;
use agena_domain::{
    ToolInvocation, UserInputReply, UserInputReplyKind, UserInputRequest, UserInputSource,
};
use agena_plugin_host::sdk::host_api::AskUserResponse;
use tokio::sync::Semaphore;

mod callback_executor;
mod mcp_apps;
mod mcp_elicitation;
mod mcp_sampling;
mod operator;
mod process_sandbox;
mod session_scope;
mod shell_bridge;

// ToolInvokeInput uses this existing wire sentinel for a call without a
// session. It never identifies a kernel session or a live transcript tool.
const OPERATOR_SESSION: i64 = -1;

// Each context can use two of the kernel's eight control reads. Keep slots
// available for status and cancellation when a tool fans out many requests.
pub(super) static HOST_POLICY_READS: Semaphore = Semaphore::const_new(3);

pub(super) fn parent_interaction_required(
    reason: &str,
) -> Box<agena_domain::CapabilityUnavailableResult> {
    Box::new(agena_domain::CapabilityUnavailableResult {
        capability: "user_interaction".into(),
        tool_name: None,
        reason: format!(
            "Subagents cannot request user decisions directly. {reason} Report the blocked operation and required decision or authorization to the parent agent."
        ),
        source: agena_domain::CapabilitySourceKind::AgentProfile,
        retryable: false,
    })
}

impl SessionManager {
    pub(super) fn live_tool(
        &self,
        session: i64,
        call: i64,
    ) -> Result<(ToolHandle, Arc<RunControl>), AppError> {
        let live = self.live_tool_scope(session, call)?;
        Ok((live.tool, live.control))
    }

    fn live_tool_scope(&self, session: i64, call: i64) -> Result<LiveTool, AppError> {
        let live = self
            .tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session, call))
            .cloned()
            .ok_or_else(|| {
                AppError::Config("the host callback has no active tool authority".into())
            })?;
        if live.cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        Ok(live)
    }
    /// Evaluates and enforces permission checks for a host-originated tool or plugin invocation.
    pub fn require_host_invocation_permission(
        &self,
        session: i64,
        call: i64,
        invocation: ToolInvocation,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.require_host_invocation_permission_boxed(session, call, invocation))
    }

    async fn require_host_invocation_permission_boxed(
        &self,
        session: i64,
        call: i64,
        invocation: ToolInvocation,
    ) -> Result<(), AppError> {
        if session == OPERATOR_SESSION {
            let authority = self.operator_invocation(call).map_err(tool_error)?;
            let checks = authority
                .executor
                .collect_permission_checks_for_invocation_in_session(&invocation, None)
                .await
                .map_err(tool_error)?;
            return self
                .authorize_operator_checks(&authority, checks)
                .await
                .map_err(tool_error);
        }
        let LiveTool {
            tool,
            control,
            cancel,
            ..
        } = self.live_tool_scope(session, call)?;
        let state = control.state.clone();
        let context = self.execution_context_value(session_id(session)?).await?;
        let executor = state
            .executor
            .for_session_context_async(&context)
            .await
            .with_cancellation_token(Some(cancel));
        self.authorize_tool(&tool, &invocation, &executor, &control, &state, None)
            .await
            .map_err(tool_error)
    }

    /// Read-only resolution of remembered rules. This never classifies an
    /// automatic action, creates an interaction, or turns `Ask` into a grant.
    pub fn query_host_permission(
        &self,
        session: Option<i64>,
        check: agena_tool::ToolPermissionCheck,
    ) -> futures_util::future::BoxFuture<'_, Result<agena_domain::PermissionDecision, AppError>>
    {
        Box::pin(self.query_host_permission_boxed(session, check))
    }

    async fn query_host_permission_boxed(
        &self,
        session: Option<i64>,
        check: agena_tool::ToolPermissionCheck,
    ) -> Result<agena_domain::PermissionDecision, AppError> {
        let key = super::execution::permission_key(&check.action)?;
        // Read-only background/plugin checks use the same owning-workspace
        // rule scope as foreground tool authorization.
        let workspace = match session {
            Some(id) if id != OPERATOR_SESSION => {
                self.kernel()
                    .reader
                    .metadata(session_id(id)?)
                    .await
                    .map_err(kernel_error)?
                    .workspace_id
            }
            _ => Some(self.current_workspace_id().await?),
        };
        if workspace.is_none()
            && let agena_domain::PermissionAction::PathAccess { target_path, .. } = &check.action
            && !std::path::Path::new(target_path).is_absolute()
        {
            return Err(AppError::Config(
                "Global sessions require a full absolute path".into(),
            ));
        }
        let rules = self
            .permission_rule_rows(Some(&key), session, workspace)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let rules = rules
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
        Ok(agena_permission::apply_rules(&check.decision, &rules).decision)
    }

    /// Authorize plugin-owned I/O under the current live tool capability.
    /// Integer IDs alone cannot create an approval authority.
    pub fn require_host_path_permission(
        &self,
        session: i64,
        call: i64,
        kind: agena_domain::PathKind,
        path: String,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.require_host_path_permission_boxed(session, call, kind, path))
    }

    async fn require_host_path_permission_boxed(
        &self,
        session: i64,
        call: i64,
        kind: agena_domain::PathKind,
        path: String,
    ) -> Result<(), AppError> {
        self.require_host_permission(session, call, move |executor| async move {
            if executor.is_global() && !std::path::Path::new(&path).is_absolute() {
                return Err(ToolError::invalid_input(
                    "Global sessions require a full absolute path",
                ));
            }
            let access = match kind {
                agena_domain::PathKind::Read => agena_domain::AccessKind::Read,
                agena_domain::PathKind::Write => agena_domain::AccessKind::Write,
            };
            Ok(executor.path_permission_check(access, &path))
        })
        .await
    }

    /// Evaluates and enforces network-access permission for a host-originated target.
    pub fn require_host_network_permission(
        &self,
        session: i64,
        call: i64,
        target: String,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.require_host_network_permission_boxed(session, call, target))
    }

    async fn require_host_network_permission_boxed(
        &self,
        session: i64,
        call: i64,
        target: String,
    ) -> Result<(), AppError> {
        self.require_host_network_check(session, call, move |executor| async move {
            executor.network_permission_check_async(&target).await
        })
        .await
    }

    /// Evaluates and enforces read permission for an instance configuration file path.
    pub fn require_host_instance_config_read(
        &self,
        session: i64,
        call: i64,
        path: std::path::PathBuf,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.require_host_instance_config_read_boxed(session, call, path))
    }

    async fn require_host_instance_config_read_boxed(
        &self,
        session: i64,
        call: i64,
        path: std::path::PathBuf,
    ) -> Result<(), AppError> {
        self.require_host_permission(session, call, move |executor| async move {
            Ok(executor.instance_config_read_permission_check(&path))
        })
        .await
    }

    /// Evaluates and enforces pinned-IP HTTP network permission for a host-originated request.
    pub fn require_host_pinned_http_permission(
        &self,
        session: i64,
        call: i64,
        target: String,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.require_host_pinned_http_permission_boxed(session, call, target))
    }

    async fn require_host_pinned_http_permission_boxed(
        &self,
        session: i64,
        call: i64,
        target: String,
    ) -> Result<(), AppError> {
        self.require_host_network_check(session, call, move |executor| async move {
            executor.pinned_http_permission_check_async(target).await
        })
        .await
    }

    async fn require_host_network_check<F>(
        &self,
        session: i64,
        call: i64,
        check: impl FnOnce(ToolExecutor) -> F,
    ) -> Result<(), AppError>
    where
        F: std::future::Future<Output = Result<agena_tool::ToolPermissionCheck, ToolError>>,
    {
        let admission = HOST_POLICY_READS
            .acquire()
            .await
            .expect("host policy admission is never closed");
        self.require_host_permission(session, call, move |executor| {
            // DNS preflight and user review can outlast the policy read.
            drop(admission);
            check(executor)
        })
        .await
    }

    async fn require_host_permission<F>(
        &self,
        session: i64,
        call: i64,
        check: impl FnOnce(ToolExecutor) -> F,
    ) -> Result<(), AppError>
    where
        F: std::future::Future<Output = Result<agena_tool::ToolPermissionCheck, ToolError>>,
    {
        if session == OPERATOR_SESSION {
            let authority = self.operator_invocation(call).map_err(tool_error)?;
            let executor = self
                .sandbox_executor_for_operator(&authority)
                .await
                .map_err(tool_error)?;
            let check = check(executor).await.map_err(tool_error)?;
            return self
                .authorize_operator_checks(&authority, vec![check])
                .await
                .map_err(tool_error);
        }
        // A session-scoped plugin callback has no live tool slot to hold the
        // grant cache or the approval interaction. Authorize each concrete
        // target against the session policy instead.
        if call < 0 {
            let key = session_id(session)?;
            let state = self.state_for_session(key).await?;
            let context = self.execution_context_with_state(key, &state).await?;
            let executor = state
                .executor
                .for_session_resource_context(&context)
                .with_cancellation_token(Some(self.shutdown.child_token()));
            let executor = self
                .sandbox_executor_for_session(&executor, session)
                .await
                .map_err(tool_error)?;
            let check = check(executor.clone()).await.map_err(tool_error)?;
            return self
                .authorize_session_scoped_checks(session, &executor, vec![check])
                .await;
        }
        let LiveTool {
            tool,
            control,
            cancel,
            ..
        } = self.live_tool_scope(session, call)?;
        let state = control.state.clone();
        let context = self
            .execution_context_for_execution(session_id(session)?, &state, Some(control.execution))
            .await?;
        let executor = state
            .executor
            .for_session_resource_context(&context)
            .with_cancellation_token(Some(cancel));
        let executor = self
            .sandbox_executor_for_session(&executor, session)
            .await
            .map_err(tool_error)?;
        let check = check(executor.clone()).await.map_err(tool_error)?;
        self.authorize_checks(&tool, vec![check], &executor, &control, &state)
            .await
            .map_err(tool_error)
    }

    /// Suspends or prompts the user for structured input on behalf of a host/plugin callback.
    pub fn request_host_user_input(
        &self,
        session: i64,
        call: i64,
        input: crate::part::AskUserToolInput,
    ) -> futures_util::future::BoxFuture<'_, Result<AskUserResponse, AppError>> {
        Box::pin(self.request_host_user_input_boxed(session, call, input))
    }

    async fn request_host_user_input_boxed(
        &self,
        session: i64,
        call: i64,
        input: crate::part::AskUserToolInput,
    ) -> Result<AskUserResponse, AppError> {
        self.request_host_user_input_inner(session, call, input, None)
            .await
    }

    async fn request_cancellable_host_user_input(
        &self,
        session: i64,
        call: i64,
        input: crate::part::AskUserToolInput,
        cancellation: &CancellationToken,
    ) -> Result<AskUserResponse, AppError> {
        let cancellation = cancellation.child_token();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let manager = self.clone();
        // Persistence may already be in progress when the callback is dropped.
        // The worker owns the request until it can durably close the dialog.
        let worker = self.control_tasks.spawn(async move {
            manager
                .request_host_user_input_inner(session, call, input, Some(cancellation))
                .await
        });
        agena_async::permission_wait::waiting(worker)
            .await
            .map_err(|error| AppError::Internal(format!("MCP user input worker failed: {error}")))?
    }

    async fn request_host_user_input_inner(
        &self,
        session: i64,
        call: i64,
        input: crate::part::AskUserToolInput,
        cancellation: Option<CancellationToken>,
    ) -> Result<AskUserResponse, AppError> {
        let LiveTool {
            tool,
            control,
            cancel,
            ..
        } = self.live_tool_scope(session, call)?;
        let configuration = self
            .kernel()
            .reader
            .configuration(control.session)
            .await
            .map_err(kernel_error)?;
        if configuration.relation_kind.is_subagent() {
            return Err(AppError::CapabilityUnavailable(
                parent_interaction_required(
                    "The parent handles user questions and approval workflows.",
                ),
            ));
        }
        if cancel.is_cancelled()
            || cancellation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return Ok(AskUserResponse {
                cancelled: true,
                ..Default::default()
            });
        }
        let sequence = {
            let mut sequences = self
                .host_sequences
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let sequence = sequences.entry((session, call)).or_default();
            let result = *sequence;
            *sequence += 1;
            result
        };
        let command = request_key("host-input", &format!("{session}:{call}:{sequence}"));
        let combined = cancellation.map(|extra| {
            let child = cancel.child_token();
            let linked = child.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = extra.cancelled() => linked.cancel(),
                    _ = linked.cancelled() => {}
                }
            });
            child
        });
        let withdrawal = combined.as_ref().unwrap_or(&cancel);
        self.request_input_for_tool(&tool, &control, command, input, Some(withdrawal))
            .await
    }

    pub(super) async fn request_input_for_tool(
        &self,
        tool: &ToolHandle,
        control: &RunControl,
        command: RequestId,
        input: crate::part::AskUserToolInput,
        withdrawal: Option<&CancellationToken>,
    ) -> Result<AskUserResponse, AppError> {
        let timeout =
            Duration::from_millis(input.auto_resolution_ms.unwrap_or(600_000).min(86_400_000));
        let request = UserInputRequest {
            request_id: command.to_string(),
            session_id: Some(control.session.get()),
            title: input.title,
            body_markdown: input.body_markdown,
            kind: input.kind.into(),
            source: UserInputSource::Host,
            auto_resolution_ms: Some(timeout.as_millis() as u64),
            presented_at: None,
            questions: input.questions,
            created_at: Utc::now(),
        };
        let interaction = InteractionRequest::Input {
            request: request.clone(),
        };
        let id = persist(|| tool.request_interaction(command, interaction.clone()))
            .await
            .map_err(kernel_error)?
            .value;
        control.phase(agena_domain::ExecutionPhase::AwaitingInteraction);
        let withdrawn = async {
            match withdrawal {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let decision = tokio::select! {
            biased;
            () = withdrawn => None,
            result = tokio::time::timeout(
                timeout,
                self.wait_interaction(control.session, id, Some(&control.cancel)),
            ) => Some(result),
        };
        control.phase(agena_domain::ExecutionPhase::ExecutingTools);
        match decision {
            Some(Ok(Ok(InteractionDecision::Input(text)))) => {
                let reply: UserInputReply = serde_json::from_str(&text)?;
                super::commands::validate_answers(&request, &reply)?;
                Ok(AskUserResponse {
                    reply: reply
                        .answers
                        .get("0")
                        .and_then(|a| a.first())
                        .cloned()
                        .unwrap_or_default(),
                    cancelled: reply.kind == UserInputReplyKind::Cancel,
                    timed_out: reply.kind == UserInputReplyKind::Timeout,
                    answers: reply.answers,
                })
            }
            Some(Ok(Ok(InteractionDecision::Cancel))) => Ok(AskUserResponse {
                cancelled: true,
                ..Default::default()
            }),
            Some(Ok(Ok(_))) => Err(AppError::Internal(
                "an input interaction received an incompatible decision".into(),
            )),
            Some(Ok(Err(error))) => Err(error),
            Some(Err(_)) | None => {
                let timed_out = decision.is_some();
                let command = request_key("host-input-dismissal", &id.get().to_string());
                // Persist the dismissal before releasing its owning tool.
                match persist(|| {
                    self.kernel().sessions.reply(
                        command,
                        control.session,
                        id,
                        InteractionDecision::Cancel,
                        None,
                    )
                })
                .await
                {
                    Ok(_) => Ok(AskUserResponse {
                        timed_out,
                        cancelled: !timed_out,
                        ..Default::default()
                    }),
                    // A committed reply stays in history even if the external
                    // agent has stopped waiting for it.
                    Err(KernelError::Conflict(_)) if !timed_out => Ok(AskUserResponse {
                        cancelled: true,
                        ..Default::default()
                    }),
                    Err(KernelError::Conflict(_)) => {
                        let view = self
                            .kernel()
                            .reader
                            .interaction(control.session, id)
                            .await
                            .map_err(kernel_error)?;
                        match view.decision.as_ref() {
                            Some(InteractionDecision::Input(text)) => {
                                let reply: UserInputReply = serde_json::from_str(text)?;
                                super::commands::validate_answers(&request, &reply)?;
                                Ok(AskUserResponse {
                                    reply: reply
                                        .answers
                                        .get("0")
                                        .and_then(|a| a.first())
                                        .cloned()
                                        .unwrap_or_default(),
                                    cancelled: reply.kind == UserInputReplyKind::Cancel,
                                    timed_out: reply.kind == UserInputReplyKind::Timeout,
                                    answers: reply.answers,
                                })
                            }
                            _ => Ok(AskUserResponse {
                                cancelled: true,
                                ..Default::default()
                            }),
                        }
                    }
                    Err(error) => Err(kernel_error(error)),
                }
            }
        }
    }
    /// Executes a tool invocation initiated by a plugin host callback within a session's authority.
    pub fn execute_host_invoked_tool(
        &self,
        session: i64,
        call: i64,
        invocation: ToolInvocation,
    ) -> futures_util::future::BoxFuture<'_, Result<ToolInvocationExecution, AppError>> {
        Box::pin(self.execute_host_invoked_tool_boxed(session, call, invocation))
    }

    async fn execute_host_invoked_tool_boxed(
        &self,
        session: i64,
        call: i64,
        invocation: ToolInvocation,
    ) -> Result<ToolInvocationExecution, AppError> {
        if session == OPERATOR_SESSION {
            return self
                .execute_operator_invocation(call, &invocation)
                .await
                .map_err(tool_error);
        }
        let LiveTool {
            tool,
            control,
            cancel,
            media_input_binder,
            ..
        } = self.live_tool_scope(session, call)?;
        let state = self.state_for_session(session_id(session)?).await?;
        let context = self.execution_context_value(session_id(session)?).await?;
        let mut executor = state
            .executor
            .for_session_context_async(&context)
            .await
            .with_cancellation_token(Some(cancel));
        if let Some(binder) = media_input_binder {
            executor = executor.with_media_input_binder(binder);
        }
        let manager = self.clone();
        let authorizer = executor.clone();
        let authority_tool = tool.clone();
        let authority_control = control.clone();
        let authority_state = state.clone();
        let runtime = tokio::runtime::Handle::current();
        let executor = executor.with_path_effect_authorizer(Arc::new(move |access, path| {
            let check = authorizer.path_permission_check(access, &path.to_string_lossy());
            runtime.block_on(agena_async::permission_wait::scope(
                Some((session, call)),
                agena_async::permission_wait::waiting(manager.authorize_checks(
                    &authority_tool,
                    vec![check],
                    &authorizer,
                    &authority_control,
                    &authority_state,
                )),
            ))
        }));
        let prepared = executor
            .prepare_invocation(&invocation, session, call)
            .await
            .map_err(tool_error)?;
        let (invocation, shell) = executor
            .prepare_shell_invocation(&prepared.invocation, session, call)
            .await
            .map_err(tool_error)?;
        agena_async::permission_wait::waiting(self.authorize_tool(
            &tool,
            &invocation,
            &executor,
            &control,
            &state,
            shell.as_ref(),
        ))
        .await
        .map_err(tool_error)?;
        let executor = self
            .sandbox_executor_for_session(&executor, session)
            .await
            .map_err(tool_error)?;
        let output = match executor
            .streaming_content_kind(&invocation)
            .map_err(tool_error)?
        {
            Some(kind) => Some(
                crate::tool::ToolOutputStreams::open(&tool, kind)
                    .await
                    .map_err(kernel_error)?,
            ),
            None => None,
        };
        match executor
            .execute_invocation(
                &invocation,
                crate::tool::ToolRuntimeContext {
                    session_id: Some(session),
                    acp_scope: self.is_acp_scope(),
                    call_id: Some(call),
                    prepared_shell_command: shell,
                    launch_provenance: None,
                    output,
                    tool: Some(tool),
                },
            )
            .await
        {
            Ok(execution) => Ok(execution),
            Err(ToolError::UserInputRequired(input)) => {
                let response = self.request_host_user_input(session, call, *input).await?;
                Ok(input_execution(response))
            }
            Err(error) => Err(tool_error(error)),
        }
    }
}
pub(super) fn input_execution(response: AskUserResponse) -> ToolInvocationExecution {
    let text = if response.timed_out {
        "User input timed out; no approval was given.".to_owned()
    } else if response.cancelled {
        "User input was cancelled.".to_owned()
    } else {
        response
            .answers
            .iter()
            .map(|(question, answers)| format!("{question}: {}", answers.join(", ")))
            .collect::<Vec<_>>()
            .join("\n")
    };
    ToolInvocationExecution::new(
        crate::tool::ToolPayloadOutput::AskUser {
            answers: response.answers,
            timed_out: response.timed_out,
        }
        .into_tool_output(),
        crate::tool::ToolExecutionView::simple(
            "Ask user",
            if response.timed_out {
                "Timed out"
            } else if response.cancelled {
                "Cancelled"
            } else {
                "Answered"
            },
            text,
        ),
    )
}
#[async_trait::async_trait]
impl crate::SessionToolExecutionService for SessionManager {
    fn mcp_app_views(&self) -> Option<Arc<crate::McpAppViews>> {
        Some(self.mcp_app_views.clone())
    }

    async fn execute_authorized_session_tool(
        &self,
        id: i64,
        invocation: ToolInvocation,
    ) -> Result<agena_tool::ToolExecutionSummary, crate::SessionToolExecutionError> {
        self.execute_session_scoped_tool(id, invocation)
            .await
            .map(|execution| execution.summary())
            .map_err(|error| crate::SessionToolExecutionError::Execution(error.to_string()))
    }

    async fn execute_mcp_app_tool(
        &self,
        id: i64,
        invocation: ToolInvocation,
    ) -> Result<agena_tool::ToolExecutionSummary, crate::SessionToolExecutionError> {
        self.execute_session_scoped_app_tool(id, invocation)
            .await
            .map(|execution| execution.summary())
            .map_err(|error| crate::SessionToolExecutionError::Execution(error.to_string()))
    }

    async fn sample_mcp_app(
        &self,
        scope: agena_domain::mcp_app_tools::McpAppViewScope,
        params: serde_json::Value,
        cancellation: CancellationToken,
    ) -> agena_mcp_client::McpResult<serde_json::Value> {
        self.sample_from_mcp_app(scope, params, cancellation).await
    }

    async fn execute_session_tool(
        &self,
        id: i64,
        invocation: ToolInvocation,
    ) -> Result<crate::SessionToolExecutionOutcome, crate::SessionToolExecutionError> {
        let result = async {
            let session = session_id(id)?;
            let state = self.state_for_session(session).await?;
            let context = self.execution_context_with_state(session, &state).await?;
            let executor = state.executor.for_session_context_async(&context).await;
            let prepared = executor
                .prepare_invocation(&invocation, id, -1)
                .await
                .map_err(tool_error)?;
            let (invocation, shell) = executor
                .prepare_shell_invocation(&prepared.invocation, id, -1)
                .await
                .map_err(tool_error)?;
            let executor = self
                .sandbox_executor_for_session(&executor, id)
                .await
                .map_err(tool_error)?;
            executor
                .execute_invocation(
                    &invocation,
                    crate::tool::ToolRuntimeContext {
                        session_id: Some(id),
                        acp_scope: self.is_acp_scope(),
                        call_id: None,
                        prepared_shell_command: shell,
                        launch_provenance: None,
                        output: None,
                        tool: None,
                    },
                )
                .await
                .map_err(tool_error)
        }
        .await;
        match result {
            Ok(execution) => Ok(crate::SessionToolExecutionOutcome::Completed(
                execution.summary(),
            )),
            Err(AppError::CapabilityUnavailable(value)) => Ok(
                crate::SessionToolExecutionOutcome::CapabilityUnavailable(value),
            ),
            Err(AppError::ToolUnavailable(value)) => {
                Ok(crate::SessionToolExecutionOutcome::ToolUnavailable(value))
            }
            Err(error) => Err(crate::SessionToolExecutionError::Execution(
                error.to_string(),
            )),
        }
    }
}
#[async_trait::async_trait]
impl crate::SessionPluginCommandService for SessionManager {
    async fn invoke_session_plugin_command(
        &self,
        request: crate::SessionPluginCommandRequest,
    ) -> Result<agena_plugin_host::sdk::CommandResult, crate::SessionPluginCommandError> {
        let session = self
            .get_session(request.session_id)
            .await
            .map_err(|e| crate::SessionPluginCommandError::Execution(e.to_string()))?;
        // Applicability is the declaration's own statement, so the session
        // kind — not the presence of a workspace — decides whether this
        // command belongs here. A Bot-only command is legitimate in a Bot and
        // a project command is not, which the host also enforces per
        // declaration; this check keeps the error honest before dispatch.
        let kind = agena_domain::SessionKind::from_scope(
            session.workspace_id,
            session.execution.owner.is_some(),
        );
        let applies = self
            .tool_executor()
            .plugin_manager()
            .resolve_command(&request.plugin_id, &request.command_id)
            .is_none_or(|definition| definition.applies_to.contains(kind));
        if !applies {
            return Err(crate::SessionPluginCommandError::Execution(format!(
                "This command is not available in a {} conversation",
                kind.as_str()
            )));
        }
        self.tool_executor()
            .plugin_manager()
            .invoke_plugin_command_async(
                &request.plugin_id,
                agena_plugin_host::sdk::CommandInvokeInput {
                    session_id: Some(request.session_id),
                    call_id: None,
                    workspace_root: request.workspace_root,
                    command_id: request.command_id,
                    slash: request.slash,
                    raw: request.raw,
                    input: request.input,
                },
            )
            .await
            .map_err(|e| crate::SessionPluginCommandError::Execution(e.to_string()))
    }
}
