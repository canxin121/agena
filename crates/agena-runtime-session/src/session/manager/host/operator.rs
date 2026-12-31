//! Session-free operator execution (including the MCP server). This grants
//! neither a fabricated session nor blanket filesystem/network access.

use super::*;
use agena_domain::{PermissionDecision, PermissionResolutionSource};

/// Revocation is synchronous, including on errors, panic unwinding, and a
/// dropped request future. A detached callback cannot keep this scope alive.
struct OperatorInvocationScope {
    calls: Arc<StdMutex<OperatorInvocationMap>>,
    call: i64,
    authority: Arc<OperatorInvocationAuthority>,
}

impl Drop for OperatorInvocationScope {
    fn drop(&mut self) {
        self.authority.cancel.cancel();
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.call);
    }
}

impl SessionManager {
    /// Executes an unscoped operator tool call outside a specific session using the given policy.
    pub fn execute_unscoped_tool(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionToolExecutionOutcome, AppError>>
    {
        Box::pin(self.execute_unscoped_tool_boxed(invocation, call_id))
    }

    async fn execute_unscoped_tool_boxed(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
    ) -> Result<crate::SessionToolExecutionOutcome, AppError> {
        self.execute_unscoped_tool_with_sandbox(invocation, call_id, true)
            .await
    }

    /// MCP callers execute directly; this selection belongs only to the
    /// invocation's frozen executor and is retained by its host callbacks.
    pub fn execute_unscoped_tool_with_sandbox(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
        sandbox_enabled: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionToolExecutionOutcome, AppError>>
    {
        self.execute_unscoped_tool_with_policy(
            invocation,
            call_id,
            crate::OperatorExecutionPolicy::host_default(sandbox_enabled),
        )
    }

    /// Execute an unscoped operator tool without sandbox isolation, resource
    /// guards, or permission policy/rule checks (used by the MCP server).
    pub fn execute_unscoped_tool_unrestricted(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionToolExecutionOutcome, AppError>>
    {
        self.execute_unscoped_tool_with_policy(
            invocation,
            call_id,
            crate::OperatorExecutionPolicy::unrestricted(),
        )
    }

    /// Execute an unscoped operator tool with an explicit execution policy
    /// (such as the MCP server's dedicated permission configuration, which
    /// forbids `ask` and supports `auto` AI-classifier evaluation).
    pub fn execute_unscoped_tool_with_policy(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
        policy: crate::OperatorExecutionPolicy,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionToolExecutionOutcome, AppError>>
    {
        Box::pin(async move {
            self.execute_unscoped_tool_with_policy_detailed_boxed(invocation, call_id, policy)
                .await
                .map(|result| result.outcome)
        })
    }

    /// Execute an unscoped operator tool with an explicit execution policy and
    /// preserve any raw media attachments produced by the tool.
    pub fn execute_unscoped_tool_with_policy_with_attachments(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
        policy: crate::OperatorExecutionPolicy,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::OperatorToolExecutionOutcome, AppError>>
    {
        Box::pin(self.execute_unscoped_tool_with_policy_detailed_boxed(invocation, call_id, policy))
    }

    async fn execute_unscoped_tool_with_policy_detailed_boxed(
        &self,
        invocation: ToolInvocation,
        call_id: i64,
        policy: crate::OperatorExecutionPolicy,
    ) -> Result<crate::OperatorToolExecutionOutcome, AppError> {
        let _admission = self.reserve_execution()?;
        let state = self.state.load_full();
        // Resolve the identity from the same frozen executor as the policy.
        // The manager's cached workspace can belong to an earlier executor,
        // and rereading current state after an await can observe a reload.
        let workspace_path = tokio::fs::canonicalize(state.executor.workspace_root())
            .await
            .map_err(|error| AppError::internal_error(&error))?;
        let workspace = self
            .kernel_runtime
            .workspaces
            .ensure_id(&workspace_path.to_string_lossy())
            .await
            .map_err(|error| AppError::internal_error(&error))?;
        let (executor, use_persisted_rules, approval_model) = if policy.unrestricted {
            (
                state.executor.clone().with_allow_all_permissions(),
                false,
                None,
            )
        } else if let Some(permission) = &policy.permission {
            (
                state
                    .executor
                    .clone()
                    .with_standalone_permission_config(permission, policy.sandbox_enabled),
                false,
                permission.approval_model.clone(),
            )
        } else {
            (
                state
                    .executor
                    .clone()
                    .with_sandbox_enabled(policy.sandbox_enabled),
                true,
                None,
            )
        };
        let scope = self
            .begin_operator_invocation_with_policy(
                call_id,
                executor,
                workspace,
                policy.unrestricted,
                use_persisted_rules,
                policy.allow_auto_classifier,
                approval_model,
                state.clone(),
            )
            .map_err(tool_error)?;
        let _permit = tokio::select! {
            biased;
            _ = scope.authority.cancel.cancelled() => return Err(AppError::Cancelled),
            permit = state.tools.clone().acquire_owned() => permit.map_err(|_| AppError::Cancelled)?,
        };
        let execution = self
            .execute_operator_invocation(call_id, &invocation)
            .await
            .map_err(tool_error)?;
        let summary = execution.summary();
        let attachments = execution.view.attachments;
        Ok(crate::OperatorToolExecutionOutcome {
            outcome: crate::SessionToolExecutionOutcome::Completed(summary),
            attachments,
        })
    }

    #[cfg(test)]
    fn begin_operator_invocation(
        &self,
        call: i64,
        executor: ToolExecutor,
        workspace: i64,
        unrestricted_permissions: bool,
    ) -> Result<OperatorInvocationScope, ToolError> {
        let state = self.state.load_full();
        self.begin_operator_invocation_with_policy(
            call,
            executor,
            workspace,
            unrestricted_permissions,
            !unrestricted_permissions,
            false,
            None,
            state,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_operator_invocation_with_policy(
        &self,
        call: i64,
        executor: ToolExecutor,
        workspace: i64,
        unrestricted_permissions: bool,
        use_persisted_rules: bool,
        allow_auto_classifier: bool,
        approval_model: Option<agena_domain::ApprovalModelSelection>,
        state: Arc<ExecutionState>,
    ) -> Result<OperatorInvocationScope, ToolError> {
        if self.shutdown.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if call < 0 {
            return Err(ToolError::invalid_input(
                "operator call_id must be nonnegative",
            ));
        }
        let cancel = self.shutdown.child_token();
        let authority = Arc::new(OperatorInvocationAuthority {
            executor: executor.with_cancellation_token(Some(cancel.clone())),
            workspace,
            unrestricted_permissions,
            use_persisted_rules,
            allow_auto_classifier,
            approval_model,
            state,
            approved_auto_actions: Default::default(),
            cancel,
        });
        let mut calls = self
            .operator_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match calls.entry(call) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(authority.clone());
            }
            std::collections::hash_map::Entry::Occupied(_) => {
                return Err(ToolError::invalid_input(
                    "operator call_id is already active",
                ));
            }
        }
        Ok(OperatorInvocationScope {
            calls: self.operator_calls.clone(),
            call,
            authority,
        })
    }

    pub(super) fn operator_invocation(
        &self,
        call: i64,
    ) -> Result<Arc<OperatorInvocationAuthority>, ToolError> {
        let authority = self
            .operator_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&call)
            .cloned()
            .ok_or_else(|| {
                ToolError::CapabilityUnavailable(Box::new(
                    agena_domain::CapabilityUnavailableResult {
                        capability: "operator_invocation".into(),
                        tool_name: None,
                        reason: "the host callback has no active operator invocation authority"
                            .into(),
                        source: agena_domain::CapabilitySourceKind::RuntimeConfiguration,
                        retryable: false,
                    },
                ))
            })?;
        if authority.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        Ok(authority)
    }

    /// The caller has passed plugin-host callback-token validation. Reuse the
    /// exact originating operator principal, never a session's policy or a
    /// fresh principal from a later runtime generation.
    pub(super) async fn execute_operator_invocation(
        &self,
        call: i64,
        invocation: &ToolInvocation,
    ) -> Result<ToolInvocationExecution, ToolError> {
        let authority = self.operator_invocation(call)?;
        let manager = self.clone();
        let authorizer = authority.clone();
        let runtime = tokio::runtime::Handle::current();
        let executor = authority
            .executor
            .clone()
            .with_path_effect_authorizer(Arc::new(move |access, path| {
                let check = authorizer
                    .executor
                    .path_permission_check(access, &path.to_string_lossy());
                runtime.block_on(manager.authorize_operator_checks(&authorizer, vec![check]))
            }));
        let bridge = self.operator_shell_tool_bridge(call, executor.clone());
        let executor = executor.with_shell_tool_bridge(bridge);

        // Authorize before hooks, then authorize their final command/path
        // effects again. Plugins owning their I/O additionally check each
        // concrete target through require_host_* while this scope is live.
        let checks = executor
            .collect_permission_checks_for_invocation_in_session(invocation, None)
            .await?;
        self.authorize_operator_checks(&authority, checks).await?;
        let prepared = executor
            .prepare_invocation(invocation, OPERATOR_SESSION, call)
            .await?;
        let (invocation, shell) = executor
            .prepare_shell_invocation(&prepared.invocation, OPERATOR_SESSION, call)
            .await?;
        let checks = executor
            .collect_permission_checks_for_prepared_invocation(&invocation, shell.as_ref())
            .await?;
        self.authorize_operator_checks(&authority, checks).await?;
        let executor = if authority.unrestricted_permissions || !authority.use_persisted_rules {
            executor
        } else {
            let rules = self
                .kernel_runtime
                .permissions
                .resolve_snapshot(None, Some(authority.workspace))
                .await
                .map_err(|error| ToolError::invalid_input(error.to_string()))?;
            executor.with_sandbox_persisted_rules(rules)?
        };
        let mut execution = executor
            .execute_invocation(
                &invocation,
                crate::tool::ToolRuntimeContext {
                    session_id: None,
                    acp_scope: false,
                    call_id: Some(call),
                    prepared_shell_command: shell,
                    launch_provenance: None,
                    output: None,
                    tool: None,
                },
            )
            .await?;
        if let Some(title) = prepared.title_override {
            execution.view.set_title(title);
        }
        execution.view.metadata.extend(prepared.metadata);
        Ok(execution)
    }

    pub(super) async fn authorize_operator_checks(
        &self,
        authority: &OperatorInvocationAuthority,
        checks: Vec<agena_tool::ToolPermissionCheck>,
    ) -> Result<(), ToolError> {
        if authority.unrestricted_permissions {
            if authority.cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            return Ok(());
        }
        for check in checks {
            if authority.cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            let resolution = if authority.use_persisted_rules {
                let action_key = super::super::execution::permission_key(&check.action)
                    .map_err(|error| ToolError::invalid_input(error.to_string()))?;
                let rules = self
                    .kernel_runtime
                    .permissions
                    .resolve(&action_key, None, Some(authority.workspace))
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
                if authority.cancel.is_cancelled() {
                    return Err(ToolError::Cancelled);
                }
                // No grant cache: a newly effective deny applies to the next
                // target, even if this call previously accessed the same path.
                agena_permission::apply_rules(&check.decision, &rules)
            } else {
                agena_permission::apply_rules(&check.decision, &[])
            };
            match resolution.decision.clone() {
                PermissionDecision::Allow => {}
                PermissionDecision::Deny { reason } => {
                    let (source, scope, operator, rule_id, revision, kind) =
                        match &resolution.source {
                            PermissionResolutionSource::PersistedRule {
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
                            denied_actions: vec![check.action],
                            reason,
                            explanation: resolution.explanation,
                            source,
                            scope,
                            operator,
                            authority: kind,
                            rule_id,
                            rule_revision_ms: revision,
                            trace: resolution.trace,
                        },
                    )));
                }
                PermissionDecision::Auto { reason } if authority.allow_auto_classifier => {
                    let cache_key = serde_json::to_string(&check.action).ok();
                    if let Some(key) = &cache_key
                        && authority
                            .approved_auto_actions
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .contains(key)
                    {
                        continue;
                    }
                    let verdict = self
                        .classify_operator_permission(
                            &check.action,
                            &resolution.decision,
                            authority.approval_model.as_ref(),
                            &authority.state,
                            &authority.executor,
                        )
                        .await;
                    if authority.cancel.is_cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    match verdict {
                        Some(true) => {
                            if let Some(key) = cache_key {
                                authority
                                    .approved_auto_actions
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .insert(key);
                            }
                        }
                        Some(false) => {
                            return Err(ToolError::PolicyDenied(Box::new(
                                agena_domain::PolicyDeniedResult {
                                    action: check.action.clone(),
                                    related_actions: Vec::new(),
                                    denied_actions: vec![check.action],
                                    reason: format!(
                                        "{reason} Automatic approval model denied this MCP action."
                                    ),
                                    explanation:
                                        "The automatic approval classifier rejected this MCP tool call."
                                            .to_owned(),
                                    source: Some("auto_approval_classifier".into()),
                                    scope: None,
                                    operator: None,
                                    authority: agena_domain::PermissionAuthorityKind::StaticPolicy,
                                    rule_id: None,
                                    rule_revision_ms: None,
                                    trace: resolution.trace,
                                },
                            )));
                        }
                        None => {
                            return Err(ToolError::CapabilityUnavailable(Box::new(
                                agena_domain::CapabilityUnavailableResult {
                                    capability: "operator_permission_auto_approval".into(),
                                    tool_name: None,
                                    reason: format!(
                                        "{reason} Automatic approval classifier was unavailable or could not reach a decision; failing closed because MCP has no interactive approval prompt."
                                    ),
                                    source:
                                        agena_domain::CapabilitySourceKind::RuntimeConfiguration,
                                    retryable: true,
                                },
                            )));
                        }
                    }
                }
                PermissionDecision::Ask { reason } | PermissionDecision::Auto { reason } => {
                    return Err(ToolError::CapabilityUnavailable(Box::new(
                        agena_domain::CapabilityUnavailableResult {
                            capability: "operator_permission_approval".into(),
                            tool_name: None,
                            reason: format!(
                                "{reason} This operator call has no session approval channel; an explicit applicable permission rule or a session invocation is required."
                            ),
                            source: agena_domain::CapabilitySourceKind::RuntimeConfiguration,
                            retryable: false,
                        },
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
