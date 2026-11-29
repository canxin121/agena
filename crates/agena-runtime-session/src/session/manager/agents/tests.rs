use super::*;
use agena_domain::{Model, ModelId};
use agena_runtime_provider::{
    ProviderError,
    provider::{CompletionResponse, ModelRuntime},
};

// Provider runs reserve 32 MiB from process-wide read budgets. Separate
// in-memory databases all allocate child ID 2, so running these fixtures in
// parallel would incorrectly charge their independent sessions to one owner.
static PROVIDER_FIXTURES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
struct SubagentProbe {
    events: Arc<StdMutex<Vec<String>>>,
    deny: Arc<std::sync::atomic::AtomicBool>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "subagent-lifecycle",
    version = "test",
    summary = "Observes real delegated Agent lifecycle boundaries."
)]
impl SubagentProbe {
    #[hook(subagent.start, summary = "Check child agent admission", help = "Verifies that delegation can be denied before model execution.")]
    async fn before(
        &self,
        input: agena_plugin_host::SubagentStartInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::SubagentStartPatch>> {
        assert!(input.child_session_id > 0);
        self.events.lock().unwrap().push("subagent.start".into());
        Ok(self
            .deny
            .load(std::sync::atomic::Ordering::Acquire)
            .then(|| agena_plugin_host::SubagentStartPatch {
                deny_reason: Some("subagent launch denied by plugin".into()),
                ..Default::default()
            }))
    }

    #[hook(subagent.stop, summary = "Observe child agent settlement", help = "Records successful and rejected delegated agent executions.")]
    async fn after(
        &self,
        input: agena_plugin_host::SubagentStopInput,
    ) -> agena_plugin_host::sdk::Result<()> {
        self.events
            .lock()
            .unwrap()
            .push(format!("subagent.stop:{}", input.status));
        Ok(())
    }
}

struct ProbeProvider {
    model: ModelId,
    requests: tokio::sync::mpsc::UnboundedSender<Option<u32>>,
    models: Arc<StdMutex<Vec<String>>>,
    gate: Arc<Semaphore>,
    reply: Arc<StdMutex<Option<agena_provider::CompletionUsage>>>,
    panic_in_provider: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl ModelRuntime for ProbeProvider {
    fn id(&self) -> &str {
        "agent-lifecycle-test"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "agent-lifecycle-test")],
        ))
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(
        &self,
        request: agena_provider::CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.models.lock().unwrap().push(request.model.to_string());
        self.requests.send(request.max_output_tokens).unwrap();
        self.gate.acquire().await.unwrap().forget();
        assert!(
            !self
                .panic_in_provider
                .load(std::sync::atomic::Ordering::Relaxed),
            "intentional provider panic"
        );
        match self.reply.lock().unwrap().clone() {
            None => Err(ProviderError::Config(
                "intentional lifecycle probe failure".into(),
            )),
            Some(usage) => Ok(CompletionResponse {
                provider_id: agena_domain::ProviderId::new(self.id()),
                model: self.model.clone(),
                text: "Delegated task completed".into(),
                reasoning_text: None,
                finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
                tool_calls: Vec::new(),
                usage: Some(usage),
                provider_metadata: None,
            }),
        }
    }
}

struct Fixture {
    subagent_events: Arc<StdMutex<Vec<String>>>,
    subagent_deny: Arc<std::sync::atomic::AtomicBool>,
    _provider_admission: tokio::sync::MutexGuard<'static, ()>,
    manager: SessionManager,
    parent: SessionId,
    child: SessionId,
    options: SessionRunOptions,
    requests: tokio::sync::mpsc::UnboundedReceiver<Option<u32>>,
    models: Arc<StdMutex<Vec<String>>>,
    gate: Arc<Semaphore>,
    reply: Arc<StdMutex<Option<agena_provider::CompletionUsage>>>,
    panic_in_provider: Arc<std::sync::atomic::AtomicBool>,
}

impl Fixture {
    async fn new(limits: AgentExecutionLimits) -> Self {
        let provider_admission = PROVIDER_FIXTURES.lock().await;
        let kernel = Arc::new(
            agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
                .await
                .unwrap(),
        );
        let workspace = kernel
            .workspaces
            .ensure_id("/agent-lifecycle-tests")
            .await
            .unwrap();
        let parent = kernel
            .ports
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "Parent".into(),
                Default::default(),
            )
            .await
            .unwrap()
            .value
            .id;
        let child = kernel
            .ports
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "Child".into(),
                SessionConfiguration {
                    parent_session_id: Some(parent),
                    relation_kind: agena_domain::SessionRelationKind::Subagent,
                    agent: Some(SessionAgentConfiguration {
                        assignment: Default::default(),
                        origin_message_id: None,
                        workflow: None,
                        cordis: None,
                        name: "worker".into(),
                        status: AgentStatus::Completed,
                        started_at_ms: Some(1),
                        finished_at_ms: Some(2),
                        failure: None,
                        limits,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .value
            .id;
        let subagent_events = Arc::new(StdMutex::new(Vec::new()));
        let subagent_deny = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut plugin_config = agena_plugin_host::PluginsConfig::default();
        plugin_config.list.insert(
            "test.subagent-lifecycle".into(),
            agena_plugin_host::ConfiguredPlugin::static_default(),
        );
        let plugins =
            agena_plugin_host::PluginHost::new(agena_plugin_host::PluginHostBuildConfig {
                static_plugins: vec![agena_plugin_host::StaticPluginRegistration::new(
                    "test.subagent-lifecycle".parse().unwrap(),
                    SubagentProbe {
                        events: subagent_events.clone(),
                        deny: subagent_deny.clone(),
                    },
                )],
                config: plugin_config,
                workspace_root: "/agent-lifecycle-tests".into(),
                agena_version: "test".into(),
                callback_base_url: None,
                host_client: None,
                previous: None,
                previous_plugins: Default::default(),
            })
            .await
            .unwrap();
        let executor = ToolExecutor::new(
            "/agent-lifecycle-tests",
            crate::authorization::ExecutionPrincipal::new(
                crate::permission::PermissionPolicy::allow_all(),
                crate::permission::ToolPermissionPolicy::allow_all(),
            ),
            plugins.clone(),
            None,
            None,
        );
        let (tx, requests) = tokio::sync::mpsc::unbounded_channel();
        let models = Arc::new(StdMutex::new(Vec::new()));
        let gate = Arc::new(Semaphore::new(0));
        let reply = Arc::new(StdMutex::new(None));
        let panic_in_provider = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut providers = ProviderRegistry::new();
        providers.register(ProbeProvider {
            model: ModelId::new("probe"),
            requests: tx,
            models: models.clone(),
            gate: gate.clone(),
            reply: reply.clone(),
            panic_in_provider: panic_in_provider.clone(),
        });
        let manager = SessionManager::new(
            kernel,
            Arc::new(providers),
            ContextGovernor::new(Default::default()),
            SessionProcessor::new(plugins),
            executor,
            Default::default(),
        );
        let options = SessionRunOptions {
            selection_override: None,
            model: ModelRef::new("agent-lifecycle-test", "probe"),
            thinking_mode: None,
            speed_mode: None,
            verbosity: None,
            model_supports_parallel_tool_calls: None,
            thinking: None,
            request_override: Default::default(),
            system: None,
            temperature: None,
            max_output_tokens: None,
        };
        Self {
            subagent_events,
            subagent_deny,
            _provider_admission: provider_admission,
            manager,
            parent,
            child,
            options,
            requests,
            models,
            gate,
            reply,
            panic_in_provider,
        }
    }

    async fn send(&self) -> ExecutionId {
        self.manager
            .submit(crate::SessionUserRunRequest::new(
                self.child.get(),
                self.options.clone(),
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Direct user task".into(),
                }]),
            ))
            .await
            .unwrap()
            .receipt
            .unwrap()
            .execution_id
    }

    async fn wait_provider(&mut self) -> Option<u32> {
        match tokio::time::timeout(Duration::from_secs(5), self.requests.recv()).await {
            Ok(Some(request)) => request,
            other => {
                let controls = self
                    .manager
                    .active
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|control| control.session == self.child)
                    .cloned()
                    .collect::<Vec<_>>();
                let failures = controls
                    .iter()
                    .map(|control| control.failure.lock().unwrap().clone())
                    .collect::<Vec<_>>();
                panic!(
                    "provider did not receive request: {other:?}; agent={:?}; live_failures={failures:?}",
                    self.agent().await
                );
            }
        }
    }

    async fn agent(&self) -> SessionAgentConfiguration {
        self.manager
            .kernel()
            .reader
            .configuration(self.child)
            .await
            .unwrap()
            .agent
            .clone()
            .unwrap()
    }

    async fn idle(&self) {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.manager.wait_session_idle(self.child.get()),
        )
        .await
        .unwrap();
    }

    async fn deliveries(&self) -> ReadView<Vec<DeliveryView>> {
        self.manager
            .kernel()
            .reader
            .pending_deliveries(self.parent, None, 128)
            .await
            .unwrap()
    }

    async fn close(self) {
        self.manager
            .kernel_runtime
            .ports
            .clone()
            .shutdown()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn direct_subagent_turns_and_retries_keep_identity_limits_and_distinct_results() {
    let mut fixture = Fixture::new(AgentExecutionLimits {
        max_tokens: Some(7),
        ..Default::default()
    })
    .await;
    let execution = fixture.send().await;
    assert_eq!(fixture.wait_provider().await, Some(7));
    let first = fixture.agent().await;
    assert_eq!(first.status, AgentStatus::Running);
    assert!(first.started_at_ms > Some(1));
    assert!(first.finished_at_ms.is_none());
    assert_eq!(
        fixture
            .manager
            .kernel()
            .reader
            .active_executions(fixture.parent, None, 1)
            .await
            .unwrap()
            .executions
            .len(),
        0
    );
    fixture.gate.add_permits(1);
    fixture.idle().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Failed);
    let deliveries = fixture.deliveries().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].payload["attempt_generation"], 1);

    let retry = fixture
        .manager
        .start_continue_session(SessionExecutionRequest::new(
            fixture.child.get(),
            fixture.options.clone(),
        ))
        .await
        .unwrap()
        .receipt
        .unwrap()
        .execution_id;
    assert_eq!(retry, execution);
    assert_eq!(fixture.wait_provider().await, Some(7));
    let second = fixture.agent().await;
    assert_eq!(second.status, AgentStatus::Running);
    assert!(second.started_at_ms > first.started_at_ms);
    *fixture.reply.lock().unwrap() = Some(agena_provider::CompletionUsage {
        output_tokens: 1,
        ..Default::default()
    });
    fixture.gate.add_permits(1);
    fixture.idle().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Completed);
    assert_eq!(
        fixture
            .manager
            .kernel()
            .reader
            .execution(fixture.child, execution)
            .await
            .unwrap()
            .phase,
        ExecutionPhase::Succeeded
    );
    let deliveries = fixture.deliveries().await;
    assert_eq!(deliveries.len(), 2);
    let mut generations = deliveries
        .iter()
        .map(|delivery| delivery.payload["attempt_generation"].as_i64().unwrap())
        .collect::<Vec<_>>();
    generations.sort_unstable();
    assert_eq!(generations, [1, 2]);
    fixture.close().await;
}

#[tokio::test]
async fn direct_subagent_turns_enforce_stored_token_and_cost_limits() {
    for (limits, usage) in [
        (
            AgentExecutionLimits {
                max_tokens: Some(7),
                ..Default::default()
            },
            agena_provider::CompletionUsage {
                output_tokens: 8,
                ..Default::default()
            },
        ),
        (
            AgentExecutionLimits {
                max_cost_microusd: Some(10),
                ..Default::default()
            },
            agena_provider::CompletionUsage {
                recorded_cost: 0.00002,
                recorded_cost_available: true,
                ..Default::default()
            },
        ),
    ] {
        let mut fixture = Fixture::new(limits).await;
        *fixture.reply.lock().unwrap() = Some(usage);
        let execution = fixture.send().await;
        fixture.wait_provider().await;
        fixture.gate.add_permits(1);
        fixture.idle().await;
        let agent = fixture.agent().await;
        assert_eq!(agent.status, AgentStatus::Failed);
        let failure = agent.failure.unwrap();
        assert_eq!(failure.code.as_str(), "agent.budget_exceeded");
        assert_eq!(
            failure.category,
            agena_failure::FailureCategory::QuotaExceeded
        );
        assert_eq!(
            fixture
                .manager
                .kernel()
                .reader
                .execution(fixture.child, execution)
                .await
                .unwrap()
                .phase,
            ExecutionPhase::Failed
        );
        assert_eq!(fixture.deliveries().await.len(), 1);
        fixture.close().await;
    }
}

#[tokio::test]
async fn direct_subagent_timeout_settles_and_releases_its_execution() {
    let mut fixture = Fixture::new(AgentExecutionLimits {
        timeout_ms: Some(500),
        ..Default::default()
    })
    .await;
    let execution = fixture.send().await;
    fixture.wait_provider().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Running);
    fixture.idle().await;
    let agent = fixture.agent().await;
    assert_eq!(agent.status, AgentStatus::TimedOut);
    assert_eq!(
        agent.failure.unwrap().category,
        agena_failure::FailureCategory::Timeout
    );
    assert_eq!(
        fixture
            .manager
            .kernel()
            .reader
            .execution(fixture.child, execution)
            .await
            .unwrap()
            .phase,
        ExecutionPhase::Cancelled
    );
    assert_eq!(fixture.deliveries().await.len(), 1);
    fixture.close().await;
}

#[tokio::test]
async fn provider_panic_does_not_leave_a_direct_subagent_running() {
    let mut fixture = Fixture::new(Default::default()).await;
    fixture
        .panic_in_provider
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let execution = fixture.send().await;
    fixture.wait_provider().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Running);
    fixture.gate.add_permits(1);
    fixture.idle().await;
    let agent = fixture.agent().await;
    assert_eq!(agent.status, AgentStatus::Cancelled);
    assert_eq!(
        agent.failure.as_ref().unwrap().category,
        agena_failure::FailureCategory::Internal
    );
    assert!(agent.finished_at_ms.is_some());
    assert_eq!(
        fixture
            .manager
            .kernel()
            .reader
            .execution(fixture.child, execution)
            .await
            .unwrap()
            .phase,
        ExecutionPhase::Cancelled
    );
    assert_eq!(fixture.deliveries().await.len(), 1);
    fixture.close().await;
}

#[tokio::test]
async fn abandoned_settlement_registration_cannot_stall_a_direct_subagent_turn() {
    let mut fixture = Fixture::new(Default::default()).await;
    let mut old = fixture.agent().await;
    old.status = AgentStatus::Running;
    old.started_at_ms = Some(3);
    old.finished_at_ms = None;
    fixture
        .manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            fixture.child,
            SessionConfigurationChange {
                agent: Some(Some(old)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let old_started = 3;
    let registration = fixture.manager.register_agent_settlement(
        fixture.child,
        old_started,
        ExecutionId::new(),
        AttemptGeneration::try_from(1).unwrap(),
    );
    let execution = fixture.send().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(30), fixture.requests.recv())
            .await
            .is_err()
    );
    drop(registration);
    fixture.wait_provider().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Running);
    fixture.gate.add_permits(1);
    fixture.idle().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Failed);
    assert_eq!(
        fixture
            .manager
            .kernel()
            .reader
            .execution(fixture.child, execution)
            .await
            .unwrap()
            .phase,
        ExecutionPhase::Failed
    );
    fixture.close().await;
}

#[tokio::test]
async fn manual_subagent_compaction_preserves_delegated_task_status_and_mailbox() {
    let mut fixture = Fixture::new(Default::default()).await;
    fixture.send().await;
    fixture.wait_provider().await;
    fixture.gate.add_permits(1);
    fixture.idle().await;
    let before = fixture.agent().await;
    let delivered = fixture.deliveries().await.len();
    fixture
        .manager
        .start_compact_session(SessionExecutionRequest::new(
            fixture.child.get(),
            fixture.options.clone(),
        ))
        .await
        .unwrap();
    // Compaction may need a model; release it without depending on how much
    // of this short history is eligible for a summary.
    fixture.gate.add_permits(1);
    fixture.idle().await;
    assert_eq!(fixture.agent().await, before);
    assert_eq!(fixture.deliveries().await.len(), delivered);
    fixture.close().await;
}

#[tokio::test]
async fn a_direct_turn_queued_after_delegation_waits_for_exactly_one_previous_settlement() {
    let mut fixture = Fixture::new(Default::default()).await;
    *fixture.reply.lock().unwrap() = Some(agena_provider::CompletionUsage::default());
    fixture
        .manager
        .launch_agent(AgentLaunch {
            parent_session_id: fixture.parent.get(),
            launch_call_id: None,
            workflow: None,
            name: "worker".into(),
            prompt: "Delegated first task".into(),
            profile: None,
            isolation: None,
            worktree_base: None,
            verification_commands: Vec::new(),
            selection: agena_domain::ModelSelectionConfig {
                provider: Some("agent-lifecycle-test".into()),
                model: Some("probe".into()),
                ..Default::default()
            },
            timeout_ms: None,
            max_tokens: None,
            max_cost_microusd: None,
            inherit_parent_context: false,
            existing: Some(fixture.child),
            cordis: None,
        })
        .await
        .unwrap();
    fixture.wait_provider().await;
    let delegated = fixture.agent().await;
    assert_eq!(delegated.status, AgentStatus::Running);
    fixture.send().await;
    fixture.gate.add_permits(1);
    fixture.wait_provider().await;
    let direct = fixture.agent().await;
    assert_eq!(direct.status, AgentStatus::Running);
    assert!(direct.started_at_ms > delegated.started_at_ms);
    assert_eq!(fixture.deliveries().await.len(), 1);
    fixture.gate.add_permits(1);
    fixture.idle().await;
    assert_eq!(fixture.agent().await.status, AgentStatus::Completed);
    assert_eq!(fixture.deliveries().await.len(), 2);
    let events = fixture.subagent_events.lock().unwrap().clone();
    assert!(events.contains(&"subagent.start".into()), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| event == "subagent.stop:completed"),
        "{events:?}"
    );
    assert!(
        fixture
            .manager
            .pending_agent_settlements
            .lock()
            .unwrap()
            .is_empty()
    );
    fixture.close().await;
}

#[tokio::test]
async fn denied_subagent_launch_settles_failed_without_running_a_model() {
    let mut fixture = Fixture::new(Default::default()).await;
    fixture
        .subagent_deny
        .store(true, std::sync::atomic::Ordering::Release);
    let outcome = fixture
        .manager
        .launch_agent(AgentLaunch {
            parent_session_id: fixture.parent.get(),
            launch_call_id: None,
            workflow: None,
            name: "worker".into(),
            prompt: "This work must not execute".into(),
            profile: None,
            isolation: None,
            worktree_base: None,
            verification_commands: Vec::new(),
            selection: agena_domain::ModelSelectionConfig {
                provider: Some("agent-lifecycle-test".into()),
                model: Some("probe".into()),
                ..Default::default()
            },
            timeout_ms: None,
            max_tokens: None,
            max_cost_microusd: None,
            inherit_parent_context: false,
            existing: Some(fixture.child),
            cordis: None,
        })
        .await
        .map(|launch| launch.handle);
    assert!(matches!(outcome, Err(AppError::Config(_))), "{outcome:?}");
    assert_eq!(fixture.agent().await.status, AgentStatus::Failed);
    assert!(
        matches!(
            fixture.requests.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ),
        "a rejected launch must not reach the provider"
    );
    let events = fixture.subagent_events.lock().unwrap().clone();
    assert_eq!(
        events
            .iter()
            .filter(|event| *event == "subagent.start")
            .count(),
        1
    );
    assert!(
        events.iter().any(|event| event == "subagent.stop:failed"),
        "rejected launch must produce a terminal observation: {events:?}"
    );
    fixture.close().await;
}

#[tokio::test]
async fn delegated_profile_keeps_the_parent_permission_ceiling() {
    let mut fixture = Fixture::new(Default::default()).await;
    let mut state = (*fixture.manager.state.load_full()).clone();
    state.config.sandbox_enabled = false;
    state.config.profiles.insert(
        "builder".into(),
        agena_runtime_config::AgentProfileConfig {
            model: Some(agena_domain::ModelSelectionConfig {
                provider: Some("agent-lifecycle-test".into()),
                model: Some("probe".into()),
                ..Default::default()
            }),
            permission: serde_json::from_value(
                serde_json::json!({"path":{"workspace":"readwrite","external":"deny"}}),
            )
            .unwrap(),
            ..Default::default()
        },
    );
    fixture.manager.state.store(Arc::new(state));
    fixture
        .manager
        .set_session_profile(fixture.parent.get(), Some("builder".into()))
        .await
        .unwrap();
    let ceiling: agena_domain::PermissionConfig = serde_json::from_value(
        serde_json::json!({"path":{"workspace":"readonly","external":"deny"}}),
    )
    .unwrap();
    fixture
        .manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            fixture.parent,
            SessionConfigurationChange {
                permission_ceiling: Some(ceiling.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let child = fixture
        .manager
        .spawn_agent(
            fixture.parent.get(),
            None,
            AgentSpawnRequest {
                name: "profile_worker".into(),
                prompt: "Inspect the project".into(),
                profile: Some("builder".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fixture.child = SessionId::try_from(child.agent_id).unwrap();
    fixture.wait_provider().await;
    let saved = fixture
        .manager
        .kernel()
        .reader
        .configuration(fixture.child)
        .await
        .unwrap();
    assert_eq!(saved.profile.as_deref(), Some("builder"));
    assert_eq!(saved.permission_ceiling, ceiling);
    assert!(
        saved.permission.is_empty(),
        "inherited profile permissions must not become explicit child overrides"
    );
    assert!(
        fixture
            .manager
            .kernel()
            .reader
            .metadata(fixture.child)
            .await
            .unwrap()
            .selection
            .is_none(),
        "inherited model must not become an explicit child override"
    );
    let context = fixture
        .manager
        .execution_context_value(fixture.child)
        .await
        .unwrap();
    let executor = fixture
        .manager
        .tool_executor()
        .for_session_context_async(&context)
        .await;
    assert!(matches!(
        executor
            .path_permission_check(
                agena_domain::AccessKind::Write,
                "/agent-lifecycle-tests/file.rs"
            )
            .decision,
        agena_domain::PermissionDecision::Deny { .. }
    ));
    fixture.gate.add_permits(1);
    fixture.idle().await;
    fixture.close().await;
}

#[tokio::test]
async fn delegated_profile_freezes_parent_permissions_under_a_wider_ceiling() {
    let mut fixture = Fixture::new(Default::default()).await;
    let mut state = (*fixture.manager.state.load_full()).clone();
    state.config.sandbox_enabled = false;
    state.config.profiles.insert(
        "review".into(),
        agena_runtime_config::AgentProfileConfig {
            model: Some(agena_domain::ModelSelectionConfig {
                provider: Some("agent-lifecycle-test".into()),
                model: Some("probe".into()),
                ..Default::default()
            }),
            permission: serde_json::from_value(
                serde_json::json!({"path":{"workspace":"readonly","external":"deny"}}),
            )
            .unwrap(),
            ..Default::default()
        },
    );
    let mut builder = state.config.profiles["review"].clone();
    builder.permission = serde_json::from_value(
        serde_json::json!({"path":{"workspace":"readwrite","external":"deny"}}),
    )
    .unwrap();
    state.config.profiles.insert("builder".into(), builder);
    fixture.manager.state.store(Arc::new(state));
    fixture
        .manager
        .set_session_profile(fixture.parent.get(), Some("review".into()))
        .await
        .unwrap();
    let ceiling: agena_domain::PermissionConfig = serde_json::from_value(
        serde_json::json!({"path":{"workspace":"readwrite","external":"deny"}}),
    )
    .unwrap();
    fixture
        .manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            fixture.parent,
            SessionConfigurationChange {
                permission_ceiling: Some(ceiling.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let child = fixture
        .manager
        .spawn_agent(
            fixture.parent.get(),
            None,
            AgentSpawnRequest {
                name: "profile_worker".into(),
                prompt: "Inspect the project".into(),
                profile: Some("review".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fixture.child = SessionId::try_from(child.agent_id).unwrap();
    fixture.wait_provider().await;
    let saved = fixture
        .manager
        .kernel()
        .reader
        .configuration(fixture.child)
        .await
        .unwrap();
    assert_eq!(saved.profile.as_deref(), Some("review"));
    assert_eq!(saved.permission_ceiling_layers.len(), 1);
    assert_eq!(saved.permission_ceiling, ceiling);
    assert!(
        saved.permission.is_empty(),
        "inherited profile permissions must not become explicit child overrides"
    );
    assert!(
        fixture
            .manager
            .kernel()
            .reader
            .metadata(fixture.child)
            .await
            .unwrap()
            .selection
            .is_none(),
        "inherited model must not become an explicit child override"
    );
    fixture.gate.add_permits(1);
    fixture.idle().await;
    fixture
        .manager
        .set_session_profile(fixture.child.get(), Some("builder".into()))
        .await
        .unwrap();
    let context = fixture
        .manager
        .execution_context_value(fixture.child)
        .await
        .unwrap();
    let executor = fixture
        .manager
        .tool_executor()
        .for_session_context_async(&context)
        .await;
    assert_eq!(context.profile.as_deref(), Some("builder"));
    assert!(matches!(
        executor
            .path_permission_check(
                agena_domain::AccessKind::Read,
                "/agent-lifecycle-tests/file.rs"
            )
            .decision,
        agena_domain::PermissionDecision::Allow
    ));
    assert!(matches!(
        executor
            .path_permission_check(
                agena_domain::AccessKind::Write,
                "/agent-lifecycle-tests/file.rs"
            )
            .decision,
        agena_domain::PermissionDecision::Deny { .. }
    ));
    // Reusing the same child retains the boundary without duplicating it.
    let reused = fixture
        .manager
        .followup_agent(
            fixture.parent.get(),
            None,
            agena_plugin_host::sdk::host_api::AgentMessageRequest {
                target: "profile_worker".into(),
                message: "Inspect again".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(reused.agent_id, fixture.child.get());
    fixture.wait_provider().await;
    let saved = fixture
        .manager
        .kernel()
        .reader
        .configuration(fixture.child)
        .await
        .unwrap();
    assert_eq!(saved.permission_ceiling_layers.len(), 1);
    fixture.gate.add_permits(1);
    fixture.idle().await;
    fixture.close().await;
}

fn role_spawn(name: &str, profile: Option<&str>) -> AgentSpawnRequest {
    AgentSpawnRequest {
        name: name.into(),
        prompt: "Inspect the role behavior and report evidence".into(),
        profile: profile.map(ToOwned::to_owned),
        ..Default::default()
    }
}

#[test]
fn subagent_profile_selection_uses_defaults_and_rejects_primary_roles() {
    let mut config = RuntimeSessionManagerConfig::default();
    assert_eq!(
        resolve_subagent_profile_name(&config, None).unwrap(),
        "worker"
    );
    config.default_subagent_profile = Some("explore".into());
    assert_eq!(
        resolve_subagent_profile_name(&config, None).unwrap(),
        "explore"
    );
    assert_eq!(
        resolve_subagent_profile_name(&config, Some("")).unwrap(),
        "worker"
    );
    assert_eq!(
        resolve_subagent_profile_name(&config, Some("reviewer")).unwrap(),
        "reviewer"
    );
    assert!(
        resolve_subagent_profile_name(&config, Some("main"))
            .unwrap_err()
            .to_string()
            .contains("cannot be used for a subagent")
    );
    config.profiles.insert(
        "hidden_probe".into(),
        agena_runtime_config::AgentProfileConfig {
            extends: Some("explore".into()),
            hidden: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(
        resolve_subagent_profile_name(&config, Some("hidden_probe")).unwrap(),
        "hidden_probe"
    );
    let error = resolve_subagent_profile_name(&config, Some("missing"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("Available subagent profiles"));
    assert!(error.contains("explore"));
    assert!(!error.contains("hidden_probe"));
}

#[tokio::test]
async fn legacy_children_can_resume_with_their_other_capability_denials_preserved() {
    let mut fixture = Fixture::new(Default::default()).await;
    *fixture.reply.lock().unwrap() = Some(agena_provider::CompletionUsage::default());
    fixture
        .manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            fixture.child,
            SelectionChange::Model(Some(fixture.options.model.clone())),
        )
        .await
        .unwrap();
    let mut legacy: std::collections::BTreeSet<_> = ["spawn", "followup", "cancel"]
        .into_iter()
        .flat_map(agent_tool_names)
        .collect();
    legacy.insert("agena.shell.exec".into());
    fixture
        .manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            fixture.child,
            SessionConfigurationChange {
                capability_denied_tool_names: Some(legacy.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let context = fixture
        .manager
        .execution_context_value(fixture.child)
        .await
        .unwrap();
    assert_eq!(
        context.capability_denied_tool_names,
        ["agena.shell.exec".into()].into()
    );

    let handle = fixture
        .manager
        .followup_agent(
            fixture.parent.get(),
            None,
            agena_plugin_host::sdk::host_api::AgentMessageRequest {
                target: "worker".into(),
                message: "Resume an existing agent".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(handle.agent_id, fixture.child.get());
    fixture.wait_provider().await;
    let saved = fixture
        .manager
        .kernel()
        .reader
        .configuration(fixture.child)
        .await
        .unwrap();
    assert_eq!(saved.capability_denied_tool_names, legacy);
    fixture.gate.add_permits(1);
    fixture.idle().await;
    fixture.close().await;
}

#[tokio::test]
async fn delegated_explore_profile_controls_prompt_permissions_and_models_through_followup() {
    let mut fixture = Fixture::new(Default::default()).await;
    let mut state = (*fixture.manager.state.load_full()).clone();
    state.config.sandbox_enabled = false;
    // A specific global write rule and a parent override must not widen a
    // child role whose independent boundary is read-only.
    state.config.permission = serde_json::from_value(serde_json::json!({
        "path":{"workspace":"readwrite","external":"deny","rules":{"/agent-lifecycle-tests/file.rs":"readwrite"}}
    })).unwrap();
    state.config.profiles.get_mut("explore").unwrap().model =
        Some(agena_domain::ModelSelectionConfig {
            provider: Some("agent-lifecycle-test".into()),
            model: Some("explore-v1".into()),
            ..Default::default()
        });
    fixture.manager.state.store(Arc::new(state));
    fixture
        .manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            fixture.parent,
            SessionConfigurationChange {
                permission: Some(
                    serde_json::from_value(serde_json::json!({
                        "path":{"workspace":"readwrite","external":"readwrite"}
                    }))
                    .unwrap(),
                ),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fixture
        .manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            fixture.parent,
            SelectionChange::Model(Some(ModelRef::new("agent-lifecycle-test", "parent-model"))),
        )
        .await
        .unwrap();
    let handle = fixture
        .manager
        .spawn_agent(
            fixture.parent.get(),
            None,
            role_spawn("exploration", Some("explore")),
        )
        .await
        .unwrap();
    assert_eq!(handle.profile.as_deref(), Some("explore"));
    fixture.child = SessionId::try_from(handle.agent_id).unwrap();
    fixture.wait_provider().await;
    assert_eq!(
        fixture.models.lock().unwrap().last().map(String::as_str),
        Some("explore-v1")
    );
    let saved = fixture
        .manager
        .kernel()
        .reader
        .configuration(fixture.child)
        .await
        .unwrap();
    assert_eq!(saved.profile.as_deref(), Some("explore"));
    assert!(saved.permission.is_empty());
    assert_eq!(
        saved.selection_defaults.model.as_deref(),
        Some("parent-model")
    );
    assert!(
        fixture
            .manager
            .kernel()
            .reader
            .metadata(fixture.child)
            .await
            .unwrap()
            .selection
            .is_none()
    );
    let context = fixture
        .manager
        .execution_context_value(fixture.child)
        .await
        .unwrap();
    let executor = fixture
        .manager
        .tool_executor()
        .for_session_context_async(&context)
        .await;
    assert!(matches!(
        executor
            .path_permission_check(
                agena_domain::AccessKind::Read,
                "/agent-lifecycle-tests/file.rs"
            )
            .decision,
        agena_domain::PermissionDecision::Allow
    ));
    assert!(matches!(
        executor
            .path_permission_check(
                agena_domain::AccessKind::Write,
                "/agent-lifecycle-tests/file.rs"
            )
            .decision,
        agena_domain::PermissionDecision::Deny { .. }
    ));
    let preview = fixture
        .manager
        .prompt_preview(
            fixture.child,
            &ModelRef::new("agent-lifecycle-test", "explore-v1"),
        )
        .await
        .unwrap();
    assert!(preview.text.contains("# Explore role"));
    assert!(!preview.text.contains("# Main role"));
    fixture.gate.add_permits(1);
    fixture.idle().await;
    // A role model update takes effect without being pinned by inherited
    // parent settings or the previous resolved request.
    let mut state = (*fixture.manager.state.load_full()).clone();
    state
        .config
        .profiles
        .get_mut("explore")
        .unwrap()
        .model
        .as_mut()
        .unwrap()
        .model = Some("explore-v2".into());
    fixture.manager.state.store(Arc::new(state));
    let handle = fixture
        .manager
        .followup_agent(
            fixture.parent.get(),
            None,
            agena_plugin_host::sdk::host_api::AgentMessageRequest {
                target: "exploration".into(),
                message: "Continue the investigation".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(handle.profile.as_deref(), Some("explore"));
    fixture.wait_provider().await;
    assert_eq!(
        fixture.models.lock().unwrap().last().map(String::as_str),
        Some("explore-v2")
    );
    fixture.gate.add_permits(1);
    fixture.idle().await;
    // Removing the role's model restores its captured parent fallback, even
    // if the parent's own explicit model has changed in the meantime.
    fixture
        .manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            fixture.parent,
            SelectionChange::Model(Some(ModelRef::new(
                "agent-lifecycle-test",
                "different-parent-model",
            ))),
        )
        .await
        .unwrap();
    let mut state = (*fixture.manager.state.load_full()).clone();
    state.config.profiles.get_mut("explore").unwrap().model = None;
    fixture.manager.state.store(Arc::new(state));
    fixture
        .manager
        .followup_agent(
            fixture.parent.get(),
            None,
            agena_plugin_host::sdk::host_api::AgentMessageRequest {
                target: "exploration".into(),
                message: "Report the final evidence".into(),
            },
        )
        .await
        .unwrap();
    fixture.wait_provider().await;
    assert_eq!(
        fixture.models.lock().unwrap().last().map(String::as_str),
        Some("parent-model")
    );
    assert!(
        fixture
            .manager
            .kernel()
            .reader
            .metadata(fixture.child)
            .await
            .unwrap()
            .selection
            .is_none()
    );
    let boundary = fixture
        .manager
        .kernel()
        .reader
        .active_executions(fixture.child, None, 1)
        .await
        .unwrap()
        .executions[0]
        .message_id;
    fixture.gate.add_permits(1);
    fixture.idle().await;
    // Branches drop the agent identity, but retain the selected role and the
    // inherited model fallback even when the runtime has no default model.
    assert!(
        fixture
            .manager
            .state
            .load()
            .config
            .default_selection
            .is_empty()
    );
    let fork = fixture
        .manager
        .kernel()
        .sessions
        .fork(RequestId::new(), fixture.child, boundary)
        .await
        .unwrap()
        .value
        .id;
    let rewind = fixture
        .manager
        .kernel()
        .sessions
        .rewind(RequestId::new(), fixture.child, boundary)
        .await
        .unwrap()
        .value
        .session
        .id;
    for branch in [fork, rewind] {
        let stored = fixture
            .manager
            .kernel()
            .reader
            .configuration(branch)
            .await
            .unwrap();
        assert_eq!(stored.profile.as_deref(), Some("explore"));
        assert!(stored.agent.is_none());
        assert_eq!(
            stored.selection_defaults.model.as_deref(),
            Some("parent-model")
        );
        let projected = fixture.manager.get_session(branch.get()).await.unwrap();
        assert_eq!(projected.execution.profile.as_deref(), Some("explore"));
        assert!(!projected.execution.profile_is_default);
        assert_eq!(
            projected.execution.selection.model.as_deref(),
            Some("parent-model")
        );
        assert_eq!(
            fixture
                .manager
                .session_run_options(branch.get())
                .await
                .unwrap()
                .model,
            ModelRef::new("agent-lifecycle-test", "parent-model")
        );
    }
    fixture.close().await;
}

#[tokio::test]
async fn saved_roles_survive_mode_changes_and_clear_to_relation_defaults() {
    let fixture = Fixture::new(Default::default()).await;
    let parent = fixture
        .manager
        .get_session(fixture.parent.get())
        .await
        .unwrap();
    assert_eq!(parent.execution.profile.as_deref(), Some("main"));
    assert!(parent.execution.profile_is_default);
    let child = fixture
        .manager
        .get_session(fixture.child.get())
        .await
        .unwrap();
    assert_eq!(child.execution.profile.as_deref(), Some("worker"));
    assert!(child.execution.profile_is_default);
    assert!(
        fixture
            .manager
            .set_session_profile(fixture.parent.get(), Some("explore".into()))
            .await
            .is_err()
    );
    assert!(
        fixture
            .manager
            .set_session_profile(fixture.child.get(), Some("main".into()))
            .await
            .is_err()
    );
    fixture
        .manager
        .set_session_profile(fixture.child.get(), Some("explore".into()))
        .await
        .unwrap();
    let mut state = (*fixture.manager.state.load_full()).clone();
    state.config.profiles.get_mut("explore").unwrap().mode =
        Some(agena_runtime_config::AgentProfileMode::Primary);
    state.config.default_profile = Some("reviewer".into());
    state.config.default_subagent_profile = Some("reviewer".into());
    fixture.manager.state.store(Arc::new(state));
    let child = fixture
        .manager
        .get_session(fixture.child.get())
        .await
        .unwrap();
    assert_eq!(child.execution.profile.as_deref(), Some("explore"));
    assert!(!child.execution.profile_is_default);
    assert!(
        fixture
            .manager
            .set_session_profile(fixture.child.get(), Some("explore".into()))
            .await
            .is_err()
    );
    fixture
        .manager
        .set_session_profile(fixture.child.get(), None)
        .await
        .unwrap();
    let child = fixture
        .manager
        .get_session(fixture.child.get())
        .await
        .unwrap();
    assert_eq!(child.execution.profile.as_deref(), Some("worker"));
    assert!(child.execution.profile_is_default);
    assert!(
        fixture
            .manager
            .kernel()
            .reader
            .configuration(fixture.child)
            .await
            .unwrap()
            .profile
            .is_none()
    );
    fixture
        .manager
        .set_session_profile(fixture.parent.get(), None)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .manager
            .get_session(fixture.parent.get())
            .await
            .unwrap()
            .execution
            .profile
            .as_deref(),
        Some("main")
    );
    fixture
        .manager
        .set_session_profile(fixture.child.get(), Some("reviewer".into()))
        .await
        .unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn reviewer_prompt_routes_to_the_recipient_for_its_session() {
    let fixture = Fixture::new(Default::default()).await;
    let model = ModelRef::new("agent-lifecycle-test", "probe");
    for (session, expected, other) in [
        (
            fixture.parent,
            "# User-facing session",
            "# Delegated session",
        ),
        (
            fixture.child,
            "# Delegated session",
            "# User-facing session",
        ),
    ] {
        fixture
            .manager
            .set_session_profile(session.get(), Some("reviewer".into()))
            .await
            .unwrap();
        let preview = fixture
            .manager
            .prompt_preview(session, &model)
            .await
            .unwrap();
        let relationship = preview
            .fragments
            .iter()
            .find(|part| part.id.as_str() == "agena.runtime.session-relation")
            .expect("session relationship");
        assert_eq!(
            relationship.scope,
            agena_prompt_layers::PromptScope::Runtime
        );
        assert!(relationship.text.starts_with(expected));
        assert_eq!(preview.text.matches(expected).count(), 1);
        assert!(!preview.text.contains(other));
        assert!(
            preview
                .fragments
                .iter()
                .any(|part| part.id.as_str() == "agena-profile-reviewer")
        );
    }
    fixture.close().await;
}

#[tokio::test]
async fn default_subagent_profiles_are_applied_and_invalid_roles_leave_no_child() {
    let mut fixture = Fixture::new(Default::default()).await;
    fixture
        .manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            fixture.parent,
            SelectionChange::Model(Some(ModelRef::new("agent-lifecycle-test", "probe"))),
        )
        .await
        .unwrap();
    for name in ["main", "missing"] {
        assert!(
            fixture
                .manager
                .spawn_agent(
                    fixture.parent.get(),
                    None,
                    role_spawn("invalid_role", Some(name))
                )
                .await
                .is_err()
        );
        assert!(
            fixture
                .manager
                .kernel()
                .reader
                .find_agent(fixture.parent, "invalid_role")
                .await
                .unwrap()
                .is_none()
        );
    }
    for (name, configured, requested, expected) in [
        ("standard_worker", "worker", None, "worker"),
        ("default_explore", "explore", None, "explore"),
        ("factory_worker", "explore", Some(""), "worker"),
    ] {
        let mut state = (*fixture.manager.state.load_full()).clone();
        state.config.default_subagent_profile = Some(configured.into());
        fixture.manager.state.store(Arc::new(state));
        let handle = fixture
            .manager
            .spawn_agent(fixture.parent.get(), None, role_spawn(name, requested))
            .await
            .unwrap();
        assert_eq!(handle.profile.as_deref(), Some(expected));
        fixture.child = SessionId::try_from(handle.agent_id).unwrap();
        fixture.wait_provider().await;
        let stored = fixture
            .manager
            .kernel()
            .reader
            .configuration(fixture.child)
            .await
            .unwrap();
        assert_eq!(stored.profile.as_deref(), Some(expected));
        assert!(
            fixture
                .manager
                .kernel()
                .reader
                .metadata(fixture.child)
                .await
                .unwrap()
                .selection
                .is_none()
        );
        fixture.gate.add_permits(1);
        fixture.idle().await;
    }
    fixture.close().await;
}
