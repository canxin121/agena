use super::*;
use agena_domain::{Model, ModelId};
use agena_runtime_provider::{
    ProviderError,
    provider::{CompletionResponse, ModelRuntime},
};

struct ResumeProvider {
    model: ModelId,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelRuntime for ResumeProvider {
    fn id(&self) -> &str {
        "queue-resume-test"
    }

    fn default_model(&self) -> &ModelId {
        &self.model
    }

    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "queue-resume-test")],
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _: agena_provider::CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(ProviderError::Config(
            "intentional queue resume test failure".into(),
        ))
    }
}

async fn fixture() -> (SessionManager, SessionId) {
    fixture_with_config(RuntimeSessionManagerConfig::default()).await
}

pub(super) async fn fixture_with_config(
    config: RuntimeSessionManagerConfig,
) -> (SessionManager, SessionId) {
    fixture_with_providers(config, ProviderRegistry::default()).await
}

async fn fixture_with_providers(
    config: RuntimeSessionManagerConfig,
    providers: ProviderRegistry,
) -> (SessionManager, SessionId) {
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel.workspaces.ensure_id("/queue-tests").await.unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Queue tests".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let plugins = agena_plugin_host::PluginHost::new(agena_plugin_host::PluginHostBuildConfig {
        static_plugins: vec![],
        config: Default::default(),
        workspace_root: "/queue-tests".into(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/queue-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    let manager = SessionManager::new(
        kernel,
        Arc::new(providers),
        ContextGovernor::new(Default::default()),
        SessionProcessor::new(plugins),
        executor,
        config,
    );
    (manager, session)
}

async fn send(manager: &SessionManager, session: SessionId) -> ExecutionId {
    manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text { text: "hi".into() }]),
        )
        .await
        .unwrap()
        .value
        .id
}

#[tokio::test]
async fn preparing_model_options_waits_for_control_read_capacity() {
    let mut providers = ProviderRegistry::new();
    providers.register(ResumeProvider {
        model: ModelId::new("test"),
        calls: Default::default(),
    });
    let (manager, session) = fixture_with_providers(Default::default(), providers).await;
    let state = manager.state.load_full();
    let mut options = manager
        .options_for_selection_with_state(
            &ExecutionSelection {
                provider: Some("queue-resume-test".into()),
                model: Some("test".into()),
                ..Default::default()
            },
            &state,
        )
        .unwrap();

    // In-memory SQLite shares one connection. Keep it borrowed while eight
    // real kernel reads queue behind it and occupy all control read slots.
    let connection = manager
        .kernel_runtime
        .database
        .get_sqlite_connection_pool()
        .acquire()
        .await
        .unwrap();
    let reader = &manager.kernel().reader;
    let mut readers = Box::pin(futures_util::future::join_all(
        (0..8).map(|_| reader.control_version(session)),
    ));
    assert!(futures_util::poll!(&mut readers).is_pending());
    assert!(matches!(
        reader.active_executions(session, None, 128).await,
        Err(KernelError::Busy)
    ));
    let mut preparation =
        Box::pin(manager.prepare_options_with_state(session, &mut options, &state));
    assert!(futures_util::poll!(&mut preparation).is_pending());
    drop(connection);

    let (reads, prepared) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(readers, preparation)
    })
    .await
    .expect("model preparation must resume after readers release their slots");
    assert!(reads.into_iter().all(|result| result.is_ok()));
    prepared.unwrap();
}

#[tokio::test]
async fn persistent_read_capacity_exhaustion_reports_retryable_database_busy() {
    let session = SessionId::try_from(1).unwrap();
    let busy = tokio::time::timeout(
        Duration::from_secs(4),
        read_with_busy_retry(session, "test", || {
            std::future::ready(Err::<(), _>(KernelError::Busy))
        }),
    )
    .await
    .expect("the admission retry must be bounded")
    .unwrap_err();
    let failure = busy.failure();
    assert_eq!(failure.code.as_str(), "database.busy");
    assert_eq!(failure.retry, agena_failure::RetryDirective::Backoff);
}

#[tokio::test]
async fn resuming_during_paused_supervisor_retirement_does_not_strand_the_same_attempt() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut providers = ProviderRegistry::new();
    providers.register(ResumeProvider {
        model: ModelId::new("test"),
        calls: calls.clone(),
    });
    let (manager, session) = fixture_with_providers(Default::default(), providers).await;
    let model = ModelRef::new("queue-resume-test", "test");
    manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            session,
            SelectionChange::Model(Some(model.clone())),
        )
        .await
        .unwrap();
    manager
        .set_message_queue_paused(session.get(), true)
        .await
        .unwrap();
    let execution = send(&manager, session).await;
    let view = manager
        .kernel()
        .reader
        .execution(session, execution)
        .await
        .unwrap();
    let previous = Arc::new(RunControl {
        session,
        execution,
        generation: view.generation,
        model,
        state: manager.state.load_full(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::Starting),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: std::sync::Mutex::new(None),
    });
    manager
        .active
        .lock()
        .unwrap()
        .insert(execution, previous.clone());
    let dispatch = manager.session_dispatch(session);
    *dispatch.tail.lock().unwrap() = Arc::downgrade(&previous);
    let driver_gate = dispatch.execution.lock().await;
    let permit = manager.reserve_execution().unwrap();
    let _other_admission = manager
        .admission
        .clone()
        .acquire_many_owned(manager.admission.available_permits() as u32)
        .await
        .unwrap();

    // The real serialized writer has rejected this supervisor's claim. Hold
    // its still-live registration while an explicit resume observes it.
    assert!(matches!(
        manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, execution,)
            .await,
        Err(KernelError::QueuePaused)
    ));
    manager
        .set_message_queue_paused(session.get(), false)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        manager.active.lock().unwrap().get(&execution).unwrap(),
        &previous
    ));
    manager.retire_supervised_run(&previous, permit, true).await;

    let replacement = manager
        .active
        .lock()
        .unwrap()
        .get(&execution)
        .cloned()
        .expect("resume must replace the retired supervisor without another send or recovery scan");
    assert!(!Arc::ptr_eq(&previous, &replacement));
    assert_eq!(
        replacement.generation, previous.generation,
        "resume must not retry or replace the durable attempt"
    );
    assert!(previous.settled.load(std::sync::atomic::Ordering::Acquire));
    drop(driver_gate);
    tokio::time::timeout(Duration::from_secs(5), replacement.wait_settled())
        .await
        .expect("the resumed attempt must make progress immediately");
    let current = manager
        .kernel()
        .reader
        .execution(session, execution)
        .await
        .unwrap();
    assert_eq!(current.generation, previous.generation);
    assert_eq!(current.phase, ExecutionPhase::Failed);
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(!manager.active.lock().unwrap().contains_key(&execution));
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn generated_images_use_the_owning_workspace_not_server_default_or_effective_cwd() {
    let (manager, _) = fixture().await;
    let base = std::env::temp_dir().join(format!(
        "agena-owning-image-workspace-{}",
        uuid::Uuid::new_v4(),
    ));
    let owner = base.join("owning");
    let effective = base.join("child-cwd");
    std::fs::create_dir_all(&owner).unwrap();
    std::fs::create_dir_all(&effective).unwrap();
    let owner = std::fs::canonicalize(owner).unwrap();
    let effective = std::fs::canonicalize(effective).unwrap();
    let workspace = manager
        .kernel_runtime
        .workspaces
        .ensure_id(&owner.to_string_lossy())
        .await
        .unwrap();
    let session = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Different owning workspace".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let server_root = manager.tool_executor().workspace_root().to_path_buf();
    assert_ne!(server_root, owner);
    assert_ne!(effective, owner);

    for (index, cwd) in [None, Some(effective.clone())].into_iter().enumerate() {
        manager
            .kernel()
            .sessions
            .configure(
                RequestId::new(),
                session,
                SessionConfigurationChange {
                    effective_workspace_root: Some(cwd.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let resolved = manager.session_workspace_root(session.get()).await.unwrap();
        assert_eq!(resolved, owner);
        if let Some(cwd) = cwd {
            let context = manager.execution_context_value(session).await.unwrap();
            let scoped = manager
                .tool_executor()
                .for_session_context_async(&context)
                .await;
            assert_eq!(scoped.workspace_root(), cwd.as_path());
        }
        // Exercise the actual artifact writer with the owning-root resolver
        // used by both hosted provider rounds and the direct image host API.
        let call_id = format!("provider-hosted-image-workspace-{index}");
        let saved = agena_runtime_tools::persist_generated_image_artifact(
            &resolved,
            session.get(),
            &call_id,
            0,
            "image/png",
            None,
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4/5/hPwAH/QL+ppTFtAAAAABJRU5ErkJggg==",
        )
        .await
        .unwrap()
        .unwrap();
        let expected = agena_runtime_tools::project_state_dir(&owner)
            .join("generated_images")
            .join(session.get().to_string());
        assert!(std::path::Path::new(&saved.path).starts_with(expected));
        assert_eq!(
            std::fs::metadata(&saved.path).unwrap().len(),
            saved.size_bytes
        );
        assert!(
            !std::path::Path::new(&saved.path)
                .starts_with(agena_runtime_tools::project_state_dir(&server_root))
        );
        assert!(
            !std::path::Path::new(&saved.path)
                .starts_with(agena_runtime_tools::project_state_dir(&effective))
        );
        assert_eq!(
            manager.tool_executor().workspace_root(),
            server_root.as_path()
        );
    }
    assert!(manager.session_workspace_root(i64::MAX).await.is_err());
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
    std::fs::remove_dir_all(agena_runtime_tools::project_state_dir(&owner)).unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn tool_authorization_uses_session_workspace_rules_without_default_fallback() {
    use agena_domain::{PermissionAction, PermissionDecision, PermissionMode, PermissionScope};
    use agena_storage::PersistedPermissionRule;

    let (manager, session_a) = fixture().await;
    let workspace_a = manager
        .kernel()
        .reader
        .metadata(session_a)
        .await
        .unwrap()
        .workspace_id
        .expect("project fixture workspace");
    // This is the server's already-resolved default workspace. It deliberately
    // differs from B, whose persisted rule must govern B's tools.
    manager.workspace.set(workspace_a).unwrap();
    let workspace_b = manager
        .kernel_runtime
        .workspaces
        .ensure_id("/queue-tests/other-workspace")
        .await
        .unwrap();
    let session_b = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace_b,
            "Workspace permission isolation".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let action = PermissionAction::Tool {
        tool_name: "workspace-scope-probe".into(),
        qualifier: None,
    };
    let action_key = super::super::execution::permission_key(&action).unwrap();
    let mut deny_rule_id = None;
    for (workspace, mode) in [
        (workspace_a, PermissionMode::Allow),
        (workspace_b, PermissionMode::Deny),
    ] {
        let (record, _) = manager
            .kernel_runtime
            .permissions
            .upsert(&PersistedPermissionRule {
                id: None,
                created_at_ms: None,
                updated_at_ms: None,
                action_key: action_key.clone(),
                mode,
                scope: PermissionScope::Workspace,
                session_id: None,
                workspace_id: Some(workspace),
                source: "workspace-isolation-test".into(),
                reason: Some("Workspace B denies this operation".into()),
                operator: None,
                revoked_at_ms: None,
                revoked_reason: None,
                revoked_by: None,
            })
            .await
            .unwrap();
        if workspace == workspace_b {
            deny_rule_id = Some(record.id);
        }
    }

    for (session, should_deny) in [(session_a, false), (session_b, true)] {
        let execution = send(&manager, session).await;
        let attempt = manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let tool = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: "workspace-permission-probe".into(),
                    name: "workspace-scope-probe".into(),
                    input: serde_json::json!({}),
                },
            )
            .await
            .unwrap()
            .value;
        let state = manager.state.load_full();
        let register = |session| {
            let control = Arc::new(RunControl {
                session,
                execution,
                generation: attempt.generation(),
                model: ModelRef::new("test", "test"),
                state: state.clone(),
                cancel: CancellationToken::new(),
                phase: StdMutex::new(agena_domain::ExecutionPhase::ExecutingTools),
                done: Notify::new(),
                budget: None,
                failure: Default::default(),
                settled: std::sync::atomic::AtomicBool::new(false),
                stream_preempt: std::sync::Mutex::new(None),
            });
            manager.tools.lock().unwrap().insert(
                (session.get(), tool.id().get()),
                LiveTool {
                    tool: tool.clone(),
                    cancel: control.cancel.clone(),
                    control: control.clone(),
                    permit: Arc::new(tokio::sync::Mutex::new(None)),
                    permissions: Default::default(),
                    media_input_binder: None,
                },
            );
            control
        };
        let control = register(session);
        let checks = || {
            vec![agena_tool::ToolPermissionCheck {
                action: action.clone(),
                decision: PermissionDecision::Allow,
            }]
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            manager.authorize_checks(&tool, checks(), &state.executor, &control, &state),
        )
        .await
        .expect("persisted allow/deny rules must not request interactive approval");
        if should_deny {
            let Err(ToolError::PolicyDenied(denied)) = result else {
                panic!("workspace B must use its own deny, not default A's allow");
            };
            assert_eq!(denied.scope, Some(PermissionScope::Workspace));
            assert_eq!(denied.rule_id, deny_rule_id);
            assert_eq!(denied.reason, "Workspace B denies this operation");
        } else {
            result.unwrap();
        }

        // Even with a live-call slot and an allowed default workspace, an
        // unknown owning session must fail instead of selecting that default.
        let missing: SessionId = i64::MAX.try_into().unwrap();
        let missing_control = register(missing);
        assert!(
            manager
                .authorize_checks(&tool, checks(), &state.executor, &missing_control, &state)
                .await
                .is_err()
        );
        manager
            .tools
            .lock()
            .unwrap()
            .remove(&(missing.get(), tool.id().get()));
        manager
            .tools
            .lock()
            .unwrap()
            .remove(&(session.get(), tool.id().get()));
        tool.complete(
            RequestId::new(),
            ToolResult {
                phase: if should_deny {
                    ToolPhase::Failed
                } else {
                    ToolPhase::Succeeded
                },
                value: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
        round.finish(RequestId::new(), None, true).await.unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
    }
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn prompt_projection_preserves_the_session_layer_without_a_usable_provider() {
    fn session_layer(body: &str) -> agena_prompt_layers::PromptLayer {
        let id = agena_prompt_layers::FragmentId::parse("session-note").unwrap();
        agena_prompt_layers::PromptLayer {
            mode: agena_prompt_layers::LayerMode::Append,
            order: vec![id.clone()],
            disabled: Vec::new(),
            inline: vec![agena_prompt_layers::PromptFragment::new(id, body)],
        }
    }

    let (manager, session) = fixture_with_config(RuntimeSessionManagerConfig::default()).await;
    for model in [
        None,
        Some(agena_domain::ModelRef::new(
            "missing-provider",
            "missing-model",
        )),
    ] {
        manager
            .kernel()
            .sessions
            .update_selection(RequestId::new(), session, SelectionChange::Model(model))
            .await
            .unwrap();
        for body in [None, Some("Session instructions")] {
            let layer = body.map(session_layer).unwrap_or_default();
            manager
                .kernel()
                .sessions
                .configure(
                    RequestId::new(),
                    session,
                    SessionConfigurationChange {
                        prompts: Some(layer.clone()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let snapshot = manager
                .kernel()
                .reader
                .control_snapshot(session, 1)
                .await
                .unwrap();
            let context = crate::SessionQueryService::execution_context(&manager, &snapshot)
                .await
                .unwrap();
            assert_eq!(context.prompts, layer);
            assert_eq!(
                manager
                    .execution_context_value(session)
                    .await
                    .unwrap()
                    .prompts,
                layer
            );
        }
    }
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

struct SteerTestProvider {
    model: ModelId,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    round1_streaming: Arc<tokio::sync::Notify>,
    captured_prompts: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl ModelRuntime for SteerTestProvider {
    fn id(&self) -> &str {
        "steer-test"
    }

    fn default_model(&self) -> &ModelId {
        &self.model
    }

    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "steer-test")],
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        request: agena_provider::CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.captured_prompts
            .lock()
            .unwrap()
            .push(format!("{:?}", request.turns));
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(CompletionResponse {
            provider_id: agena_domain::ProviderId::new(self.id()),
            model: self.model.clone(),
            text: "idle-ok".into(),
            reasoning_text: None,
            tool_calls: Vec::new(),
            finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
            usage: None,
            provider_metadata: None,
        })
    }

    async fn complete_stream(
        &self,
        request: agena_provider::CompletionRequest,
    ) -> Result<
        std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = Result<agena_provider::CompletionStreamEvent, ProviderError>,
                    > + Send,
            >,
        >,
        ProviderError,
    > {
        self.captured_prompts
            .lock()
            .unwrap()
            .push(format!("{:?}", request.turns));
        let attempt = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let provider_id = agena_domain::ProviderId::new(self.id());
        let model = self.model.clone();
        if attempt == 0 {
            let notify = Arc::clone(&self.round1_streaming);
            let stream = futures_util::stream::unfold(0u8, move |state| {
                let provider_id = provider_id.clone();
                let model = model.clone();
                let notify = Arc::clone(&notify);
                async move {
                    match state {
                        0 => {
                            notify.notify_one();
                            Some((
                                Ok(agena_provider::CompletionStreamEvent::TextDelta {
                                    provider_id,
                                    model,
                                    delta: "partial-before-steer".into(),
                                }),
                                1,
                            ))
                        }
                        _ => {
                            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                            None
                        }
                    }
                }
            });
            return Ok(Box::pin(stream));
        }
        let events = vec![
            Ok(agena_provider::CompletionStreamEvent::TextDelta {
                provider_id: provider_id.clone(),
                model: model.clone(),
                delta: "steered-reply".into(),
            }),
            Ok(agena_provider::CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
                usage: None,
                provider_metadata: None,
                end_turn: Some(true),
            }),
        ];
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

fn text_doc(text: &str) -> ComposerDocument {
    ComposerDocument(vec![agena_domain::ComposerNode::Text {
        text: text.to_owned(),
    }])
}

#[tokio::test]
async fn steer_input_preempts_streaming_round_and_injects_into_same_execution() {
    let model = ModelId::new("steer-model");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let round1_streaming = Arc::new(tokio::sync::Notify::new());
    let captured_prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut providers = ProviderRegistry::default();
    providers.register(SteerTestProvider {
        model: model.clone(),
        calls: Arc::clone(&calls),
        round1_streaming: Arc::clone(&round1_streaming),
        captured_prompts: Arc::clone(&captured_prompts),
    });
    let (manager, session) =
        fixture_with_providers(RuntimeSessionManagerConfig::default(), providers).await;
    let model_ref = agena_domain::ModelRef::new("steer-test", "steer-model");
    manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            session,
            SelectionChange::Model(Some(model_ref.clone())),
        )
        .await
        .unwrap();

    let session_view = manager.get_session(session.get()).await.unwrap();
    let options = manager
        .options_for_session(session, &session_view.execution.selection)
        .await
        .unwrap();
    let _started = manager
        .submit(crate::SessionUserRunRequest::new(
            session.get(),
            options,
            text_doc("start long explanation"),
        ))
        .await
        .unwrap();

    // Wait until round 1 is actively streaming.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        round1_streaming.notified(),
    )
    .await
    .expect("round 1 should start streaming");

    // Steer mid-stream: must inject into the active execution and preempt round 1.
    manager
        .steer_input(session.get(), text_doc("switch to concise summary"))
        .await
        .unwrap();

    // Execution must settle quickly (well under the 30s sleep in round 1).
    let settle = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let active = manager
                .kernel()
                .reader
                .active_executions(session, None, 10)
                .await
                .unwrap();
            if active.executions.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(settle.is_ok(), "preempted execution should settle promptly");

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "provider should be called twice: preempted round 1 + steered round 2"
    );
    let prompts = captured_prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("switch to concise summary"),
        "round 2 prompt must include steering message; got: {}",
        prompts[1]
    );
    // Verify no second user turn / queued execution was created.
    let history = manager
        .kernel()
        .reader
        .history(session, None, 32)
        .await
        .unwrap();
    let user_entries = history
        .entries
        .iter()
        .filter(|e| matches!(e.payload, agena_storage::kernel::EntryPayload::User { .. }))
        .count();
    assert_eq!(
        user_entries, 1,
        "steering must inject into the active execution instead of creating a second queued turn"
    );

    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn steer_input_when_idle_submits_normal_turn() {
    let model = ModelId::new("steer-model");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let captured_prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut providers = ProviderRegistry::default();
    providers.register(SteerTestProvider {
        model: model.clone(),
        calls: Arc::clone(&calls),
        round1_streaming: Arc::new(tokio::sync::Notify::new()),
        captured_prompts: Arc::clone(&captured_prompts),
    });
    let (manager, session) =
        fixture_with_providers(RuntimeSessionManagerConfig::default(), providers).await;
    let model_ref = agena_domain::ModelRef::new("steer-test", "steer-model");
    manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            session,
            SelectionChange::Model(Some(model_ref)),
        )
        .await
        .unwrap();

    manager
        .steer_input(session.get(), text_doc("hello from idle steer"))
        .await
        .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let active = manager
                .kernel()
                .reader
                .active_executions(session, None, 10)
                .await
                .unwrap();
            if active.executions.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("idle steer fallback execution should settle");

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let prompts = captured_prompts.lock().unwrap().clone();
    assert!(prompts[0].contains("hello from idle steer"));

    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[test]
fn delivery_text_formats_user_steer_payload() {
    let formatted = super::super::deliveries::delivery_text(&serde_json::json!({
        "kind": "user_steer",
        "steer_id": "s1",
        "text": "focus on tests only"
    }))
    .unwrap();
    assert!(formatted.contains("focus on tests only"));
    assert!(formatted.contains("User steering message"));

    let empty = super::super::deliveries::delivery_text(&serde_json::json!({
        "kind": "user_steer",
        "steer_id": "s2",
        "text": "   "
    }));
    assert!(empty.is_err());
}
