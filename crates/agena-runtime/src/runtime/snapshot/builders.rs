type SessionCompositionInputs<'a> = agena_runtime::SessionCompositionInputs<
    Option<Arc<SessionManager>>,
    &'a Arc<agena_storage_sqlite::SqliteKernel>,
    Arc<ProviderRegistry>,
    Arc<PluginHost>,
    Option<Arc<agena_lsp::LspRegistry>>,
    &'a Path,
    &'a agena_runtime::RuntimeSessionBuildConfig,
>;

type ToolCompositionInputs<'a> = agena_runtime::ToolCompositionInputs<
    Arc<PluginHost>,
    Option<Arc<agena_lsp::LspRegistry>>,
    &'a Path,
    Option<Arc<SessionManager>>,
>;

pub(super) struct PendingSessionReconfiguration {
    providers: Arc<ProviderRegistry>,
    processor: SessionProcessor,
    executor: ToolExecutor,
    config: agena_runtime::RuntimeSessionManagerConfig,
    global_providers: Arc<ProviderRegistry>,
    global_processor: SessionProcessor,
    global_executor: ToolExecutor,
    global_config: agena_runtime::RuntimeSessionManagerConfig,
}

impl PendingSessionReconfiguration {
    pub(super) fn publish(self, manager: &SessionManager) {
        manager.reconfigure_scopes(
            ContextGovernor::new(ContextPolicy::default()),
            agena_runtime::SessionScopeReconfiguration {
                providers: self.providers,
                processor: self.processor,
                executor: self.executor,
                config: self.config,
            },
            agena_runtime::SessionScopeReconfiguration {
                providers: self.global_providers,
                processor: self.global_processor,
                executor: self.global_executor,
                config: self.global_config,
            },
        );
    }
}

pub(super) fn build_or_prepare_session_manager(
    inputs: SessionCompositionInputs<'_>,
    global_providers: Arc<ProviderRegistry>,
    global_plugins: Arc<PluginHost>,
    global_mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
    global_lsp_registry: Option<Arc<agena_lsp::LspRegistry>>,
    global_internal_root: &Path,
    global_build_config: &agena_runtime::RuntimeSessionBuildConfig,
    claude_instruction_settings: Arc<agena_runtime_tools::ClaudeInstructionSettings>,
) -> (Arc<SessionManager>, Option<PendingSessionReconfiguration>) {
    let agena_runtime::SessionCompositionInputs {
        existing,
        database: db,
        providers,
        plugins,
        lsp_registry,
        workspace_root,
        config: build_config,
        mcp_manager,
        monitor_registry,
        scheduler_database,
    } = inputs;
    let processor = SessionProcessor::new(Arc::clone(&plugins));
    let global_processor = SessionProcessor::new(Arc::clone(&global_plugins));
    let config = agena_runtime::RuntimeSessionManagerConfig {
        default_selection: build_config.default_selection.clone(),
        auxiliary_selection: build_config.auxiliary_selection.clone(),
        prompts: build_config.prompts.clone(),
        profiles: build_config.profiles.clone(),
        default_profile: build_config.default_profile.clone(),
        default_subagent_profile: build_config.default_subagent_profile.clone(),
        auto_title: build_config.auto_title.clone(),
        permission: claude_instruction_settings.apply_permissions(&build_config.permission),
        access_control: global_build_config.access_control.clone(),
        acp: global_build_config.acp.clone(),
        sandbox_enabled: build_config.sandbox,
        auto_compaction: build_config.auto_compaction,
        max_concurrent_tools: build_config.max_concurrent_tools,
        max_turns: build_config.max_turns,
        codex_rollout_budget: build_config.codex_rollout_budget.clone(),
        subagent_budget: build_config.subagent_budget.clone(),
    };
    let global_config = agena_runtime::RuntimeSessionManagerConfig {
        default_selection: global_build_config.default_selection.clone(),
        auxiliary_selection: global_build_config.auxiliary_selection.clone(),
        prompts: global_build_config.prompts.clone(),
        profiles: global_build_config.profiles.clone(),
        default_profile: global_build_config.default_profile.clone(),
        default_subagent_profile: global_build_config.default_subagent_profile.clone(),
        auto_title: global_build_config.auto_title.clone(),
        permission: global_build_config.permission.clone(),
        access_control: global_build_config.access_control.clone(),
        acp: global_build_config.acp.clone(),
        sandbox_enabled: global_build_config.sandbox,
        auto_compaction: global_build_config.auto_compaction,
        max_concurrent_tools: global_build_config.max_concurrent_tools,
        max_turns: global_build_config.max_turns,
        codex_rollout_budget: global_build_config.codex_rollout_budget.clone(),
        subagent_budget: global_build_config.subagent_budget.clone(),
    };

    if let Some(manager) = existing {
        let executor = build_tool_executor(
            agena_runtime::ToolCompositionInputs {
                sandbox: build_config.sandbox,
                resource_guard: build_config.resource_guard,
                plugins,
                lsp_registry: lsp_registry.clone(),
                workspace_root,
                session_manager: Some(Arc::clone(&manager)),
                monitor_registry: monitor_registry.clone(),
                scheduler_database: scheduler_database.clone(),
            },
            mcp_manager,
        )
        .with_claude_instruction_settings(claude_instruction_settings);
        let global_executor = build_tool_executor(
            agena_runtime::ToolCompositionInputs {
                sandbox: global_build_config.sandbox,
                resource_guard: global_build_config.resource_guard,
                plugins: global_plugins,
                lsp_registry: global_lsp_registry,
                workspace_root: global_internal_root,
                session_manager: Some(Arc::clone(&manager)),
                monitor_registry: monitor_registry.clone(),
                scheduler_database: scheduler_database.clone(),
            },
            global_mcp_manager,
        );
        // The shared manager is already serving the published snapshot. Keep
        // its replacement execution state private until lifecycle publication.
        return (
            manager,
            Some(PendingSessionReconfiguration {
                providers,
                processor,
                executor,
                config,
                global_providers,
                global_processor,
                global_executor,
                global_config,
            }),
        );
    }

    let bootstrap_executor = build_tool_executor(
        agena_runtime::ToolCompositionInputs {
            sandbox: build_config.sandbox,
            resource_guard: build_config.resource_guard,
            plugins: Arc::clone(&plugins),
            lsp_registry: lsp_registry.clone(),
            workspace_root,
            session_manager: None,
            monitor_registry: monitor_registry.clone(),
            scheduler_database: scheduler_database.clone(),
        },
        mcp_manager.clone(),
    )
    .with_claude_instruction_settings(claude_instruction_settings.clone());
    let manager = Arc::new(SessionManager::new(
        Arc::clone(db),
        Arc::clone(&providers),
        ContextGovernor::new(ContextPolicy::default()),
        processor.clone(),
        bootstrap_executor,
        config.clone(),
    ));
    let executor = build_tool_executor(
        agena_runtime::ToolCompositionInputs {
            sandbox: build_config.sandbox,
            resource_guard: build_config.resource_guard,
            plugins,
            lsp_registry: lsp_registry.clone(),
            workspace_root,
            session_manager: Some(Arc::clone(&manager)),
            monitor_registry: monitor_registry.clone(),
            scheduler_database: scheduler_database.clone(),
        },
        mcp_manager,
    )
    .with_claude_instruction_settings(claude_instruction_settings);
    manager.reconfigure(
        Arc::clone(&providers),
        ContextGovernor::new(ContextPolicy::default()),
        processor,
        executor,
        config,
    );
    let global_executor = build_tool_executor(
        agena_runtime::ToolCompositionInputs {
            sandbox: global_build_config.sandbox,
            resource_guard: global_build_config.resource_guard,
            plugins: global_plugins,
            lsp_registry: global_lsp_registry,
            workspace_root: global_internal_root,
            session_manager: Some(Arc::clone(&manager)),
            monitor_registry,
            scheduler_database,
        },
        global_mcp_manager,
    );
    manager.reconfigure_global(
        global_providers,
        global_processor,
        global_executor,
        global_config,
    );
    (manager, None)
}

pub(super) async fn build_model_catalog_services(
    inputs: agena_runtime::ModelCatalogCompositionInputs<
        &std::collections::BTreeMap<String, agena_runtime::ResolvedProviderConfig>,
        &Path,
        &PluginHost,
        Option<Arc<dyn agena_storage::ModelCatalogRepository>>,
    >,
    client_identity: &crate::ProviderClientIdentity,
) -> Result<
    (
        Arc<ProviderRegistry>,
        Arc<agena_runtime::ModelCatalogService>,
    ),
    crate::AppError,
> {
    let agena_runtime::ModelCatalogCompositionInputs {
        providers,
        config_path,
        plugins,
        store,
    } = inputs;
    let catalog_source_providers = Arc::new(
        crate::config::build_provider_registry_from_inputs(
            providers,
            Some(config_path),
            plugins,
            None,
            client_identity,
        )
        .await?,
    );
    let model_catalog = agena_runtime::ModelCatalogService::compose_repository(store)
        .await
        .map_err(|error| crate::AppError::config_error(&error))?;
    Ok((catalog_source_providers, model_catalog))
}

pub(super) async fn build_runtime_provider_registry(
    providers: &std::collections::BTreeMap<String, agena_runtime::ResolvedProviderConfig>,
    config_path: &Path,
    plugins: &PluginHost,
    catalog_snapshot: &agena_provider::ModelCatalogSnapshot,
    client_identity: &crate::ProviderClientIdentity,
) -> Result<Arc<ProviderRegistry>, crate::AppError> {
    Ok(Arc::new(
        crate::config::build_provider_registry_from_inputs(
            providers,
            Some(config_path),
            plugins,
            Some(catalog_snapshot),
            client_identity,
        )
        .await?,
    ))
}

pub(super) async fn build_plugin_services(
    inputs: agena_runtime::PluginCompositionInputs<
        agena_plugin_host::PluginsConfig,
        &Path,
        Option<Arc<PluginHost>>,
        Option<agena_plugin_host::PluginsConfig>,
        Option<Arc<agena_mcp_client::McpConnectionManager>>,
    >,
    notification_source: Option<agena_bundled_plugins::tool::NotificationSource>,
    browser: agena_bundled_plugins::tool::BrowserSessionPool,
    desktop: agena_bundled_plugins::tool::DesktopWindowPool,
) -> Result<Arc<PluginHost>, crate::AppError> {
    let static_plugins = agena_bundled_plugins::plugins::sources::static_plugin_registrations(
        inputs.mcp_manager.clone(),
        notification_source,
        browser,
        desktop,
    );
    let plugins =
        agena_runtime::compose_plugin_host(static_plugins, inputs, env!("CARGO_PKG_VERSION"))
            .await
            .map_err(|error| crate::AppError::Config(format!("plugin host: {error}")))?;
    Ok(plugins)
}

pub(super) fn build_tool_executor(
    inputs: ToolCompositionInputs<'_>,
    mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
) -> ToolExecutor {
    let agena_runtime::ToolCompositionInputs {
        sandbox,
        resource_guard,
        plugins,
        lsp_registry,
        workspace_root,
        session_manager,
        monitor_registry,
        scheduler_database,
    } = inputs;
    let principal = build_execution_principal(crate::authorization::PermissionConfig::default());
    let scheduler = session_manager.map(|session_manager| {
        // A reload changes execution configuration, not the durable scheduler
        // or its running leases. Reuse it, including the in-memory fallback.
        session_manager
            .tool_executor()
            .scheduler()
            .cloned()
            .unwrap_or_else(|| build_scheduler(session_manager, scheduler_database))
    });
    let permission_inspector = mcp_manager.as_ref().map(|manager| {
        Arc::new(McpRiskPermissionInspector { manager: Arc::clone(manager) })
            as Arc<dyn agena_runtime_tools::tool::ExecutionPermissionInspector>
    });
    let mut executor = ToolExecutor::new(
        workspace_root.to_path_buf(),
        principal,
        plugins,
        scheduler,
        lsp_registry,
    )
    .with_execution_settings(sandbox, resource_guard)
    .with_mcp_manager(mcp_manager)
    .with_permission_inspector(permission_inspector);
    if let Some(registry) = monitor_registry {
        executor = executor.with_monitor_registry(registry);
    }
    executor
}

pub(super) fn build_execution_principal(
    permission: crate::authorization::PermissionConfig,
) -> ExecutionPrincipal {
    let principal = ExecutionPrincipal::new(
        crate::permission::PermissionPolicy::allow_all(),
        crate::permission::ToolPermissionPolicy::allow_all(),
    );
    match principal.try_apply_permission_config(&permission) {
        Ok(principal) => principal,
        Err(err) => {
            tracing::error!(
                target: "agena::config::permission",
                "refusing invalid execution permission config: {err}"
            );
            let mut denied = ExecutionPrincipal::new(
                crate::permission::PermissionPolicy::allow_all(),
                crate::permission::ToolPermissionPolicy::allow_all(),
            );
            denied.blocked = true;
            denied
        }
    }
}

/// Build a process-wide cron scheduler backed by the active SessionManager.
///
/// The scheduler persists to the instance database when configured.
pub(super) fn build_scheduler(
    session_manager: Arc<SessionManager>,
    scheduler_database: Option<crate::scheduler_composition::SchedulerDatabase>,
) -> Arc<agena_scheduler::Scheduler> {
    fn scheduler_skip(message: &'static str) -> agena_failure::Failure {
        agena_failure::Failure::new(
            agena_failure::FailureCode::new("scheduler.delivery_skipped"),
            agena_failure::FailureCategory::Conflict,
            agena_failure::FailureResponsibility::System,
            agena_failure::RetryDirective::AfterRefresh,
            agena_failure::RecoveryDirective::Refresh,
            agena_failure::FailureImpact::OperationFailed,
            agena_failure::UserPresentation::new("scheduler-delivery-skipped", message),
        )
    }

    fn scheduler_failure(diagnostic: impl std::fmt::Display) -> agena_failure::Failure {
        let failure = agena_failure::Failure::new(
            agena_failure::FailureCode::new("scheduler.delivery_failed"),
            agena_failure::FailureCategory::Internal,
            agena_failure::FailureResponsibility::System,
            agena_failure::RetryDirective::Backoff,
            agena_failure::RecoveryDirective::Retry,
            agena_failure::FailureImpact::OperationFailed,
            agena_failure::UserPresentation::new(
                "scheduler-delivery-failed",
                "The scheduled delivery failed. It will be retried when possible.",
            ),
        );
        tracing::error!(
            failure_id = %failure.id,
            diagnostic = %diagnostic,
            "scheduled delivery failed"
        );
        failure
    }

    struct SessionSink {
        session_manager: std::sync::Weak<SessionManager>,
    }

    impl SessionSink {
        async fn notify_job_result(
            &self,
            session_manager: &SessionManager,
            job: &agena_scheduler::ScheduledJob,
            delivery: &agena_scheduler::JobDeliveryAttempt,
            result: &agena_scheduler::JobDeliveryResult,
        ) {
            let status = match result.status {
                agena_scheduler::JobRunStatus::Submitted => "submitted",
                agena_scheduler::JobRunStatus::Skipped => "skipped",
                agena_scheduler::JobRunStatus::Failed => "failed",
            };
            let title = format!("Scheduled job {status}");
            let message = result
                .failure
                .as_ref()
                .map(|failure| failure.user.fallback.clone())
                .unwrap_or_else(|| job.prompt.clone());
            let payload = serde_json::json!({
                "job_id": job.id,
                "delivery_key": delivery.delivery_key,
                "delivery_attempt": delivery.attempt,
                "scheduled_for": delivery.scheduled_for,
                "prompt": job.prompt,
                "owner_session_id": job.owner_session_id,
                "status": status,
                "failure": result.failure,
                "next_fire_at": job.next_fire_at,
                "last_fired_at": job.last_fired_at,
            });
            session_manager
                .tool_executor()
                .broadcast_notification(
                    "scheduled_job",
                    result.session_id.or(job.owner_session_id),
                    title,
                    message,
                    payload,
                )
                .await;
        }
    }

    #[async_trait::async_trait]
    impl agena_scheduler::JobSink for SessionSink {
        async fn deliver(
            &self,
            job: &agena_scheduler::ScheduledJob,
            delivery: &agena_scheduler::JobDeliveryAttempt,
        ) -> agena_scheduler::JobDeliveryResult {
            let Some(session_manager) = self.session_manager.upgrade() else {
                return agena_scheduler::JobDeliveryResult::skipped(
                    None,
                    scheduler_skip("The runtime is stopping, so this delivery was skipped."),
                );
            };
            let result = if let Some(session_id) = job.owner_session_id {
                let session = match session_manager.get_session(session_id).await {
                    Ok(session) => session,
                    Err(err) => {
                        let result = agena_scheduler::JobDeliveryResult::failed(
                            Some(session_id),
                            scheduler_failure(err),
                        );
                        self.notify_job_result(&session_manager, job, delivery, &result)
                            .await;
                        return result;
                    }
                };

                if session.blocked() {
                    agena_scheduler::JobDeliveryResult::skipped(
                        Some(session_id),
                        scheduler_skip(
                            "The session is waiting for permission or user input, so this delivery was skipped.",
                        ),
                    )
                } else {
                    // Persist the fire even while a provider/tool part is
                    // active. The shared delivery coordinator queues it and
                    // hands it to the model only at the next safe part
                    // boundary; scheduler delivery must never drop work just
                    // because the session is currently executing.
                    match session_manager
                        .deliver_scheduled_job(
                            session_id,
                            job.id.to_string(),
                            delivery.delivery_key.clone(),
                            job.prompt.clone(),
                            job.launch_provenance,
                        )
                        .await
                    {
                        Ok(true) => agena_scheduler::JobDeliveryResult::submitted(Some(session_id)),
                        Ok(false) => agena_scheduler::JobDeliveryResult::skipped(
                            Some(session_id),
                            scheduler_skip("This scheduled delivery was already delivered."),
                        ),
                        Err(err) => agena_scheduler::JobDeliveryResult::failed(
                            Some(session_id),
                            scheduler_failure(err),
                        ),
                    }
                }
            } else {
                agena_scheduler::JobDeliveryResult::failed(
                    None,
                    scheduler_failure("scheduled job has no owner_session_id"),
                )
            };
            self.notify_job_result(&session_manager, job, delivery, &result)
                .await;
            result
        }
    }

    agena_runtime::compose_scheduler(
        scheduler_database,
        Arc::new(SessionSink {
            session_manager: Arc::downgrade(&session_manager),
        }),
    )
}
use super::{
    Arc, ContextGovernor, ExecutionPrincipal, Path, PluginHost, ProviderRegistry, SessionManager,
    SessionProcessor, ToolExecutor,
};
use agena_domain::{ContextPolicy, PermissionAction, PermissionDecision, ToolInvocation};
use agena_tool::ToolPermissionCheck;

#[derive(Clone)]
struct McpRiskPermissionInspector {
    manager: Arc<agena_mcp_client::McpConnectionManager>,
}

impl agena_runtime_tools::tool::ExecutionPermissionInspector for McpRiskPermissionInspector {
    fn additional_checks(
        &self,
        invocation: &ToolInvocation,
        _principal: &ExecutionPrincipal,
    ) -> Result<Vec<ToolPermissionCheck>, agena_runtime_tools::tool::ToolError> {
        if invocation.name != "agena.mcp.tools.call" {
            return Ok(Vec::new());
        }
        let value = serde_json::to_value(&invocation.input)
            .map_err(agena_runtime_tools::tool::ToolError::invalid_input)?;
        let Some(server) = value.get("server").and_then(serde_json::Value::as_str) else {
            return Ok(Vec::new());
        };
        let Some(tool) = value.get("name").and_then(serde_json::Value::as_str) else {
            return Ok(Vec::new());
        };
        if !matches!(
            self.manager.cached_tool_risk(server, tool),
            agena_mcp_client::McpToolRisk::High
        ) {
            return Ok(Vec::new());
        }
        Ok(vec![ToolPermissionCheck {
            action: PermissionAction::Tool {
                tool_name: "agena.mcp.high_risk".to_owned(),
                qualifier: Some(format!("{server}/{tool}")),
            },
            decision: PermissionDecision::Auto {
                reason: format!(
                    "MCP tool '{server}/{tool}' advertises destructive or open-world effects and requires automatic approval"
                ),
            },
        }])
    }
}
use agena_runtime_session::SessionExecutionCommandService;
