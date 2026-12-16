use super::*;
use agena_domain::{Model, ModelId, ModelMetadata};
use agena_plugin_host::{
    ConfiguredPlugin, PluginHostBuildConfig, PluginsConfig, StaticPluginRegistration,
};
use agena_runtime_provider::{
    ProviderError,
    provider::{CompletionResponse, ModelRuntime},
};

#[test]
fn compaction_accounts_for_native_and_summary_requests() {
    let mut usage = Some(CompletionUsage {
        requests: 1,
        cost_estimate_incomplete: true,
        ..Default::default()
    });
    for input_tokens in [40, 30] {
        record_compaction_summary_usage(
            &mut usage,
            Some(CompletionUsage {
                requests: 1,
                input_tokens,
                estimated_cost: 0.01,
                ..Default::default()
            }),
        );
    }
    let usage = usage.unwrap();
    assert_eq!(usage.requests, 3);
    assert_eq!(usage.input_tokens, 70);
    assert_eq!(usage.request_usage_snapshot().input_tokens, 30);
    assert!(usage.cost_estimate_incomplete);
    assert_eq!(usage.effective_cost_usd(), 0.02);
}

struct BudgetProvider {
    model: ModelId,
}

#[derive(Clone)]
struct CompactionProbe {
    events: Arc<std::sync::Mutex<Vec<String>>>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "compaction-hooks",
    version = "test",
    summary = "Observe real compaction lifecycle events."
)]
impl CompactionProbe {
    #[hook(run.pre, summary = "Observe compaction execution start", help = "Checks that a manual compaction enters the execution lifecycle.")]
    async fn run_before(
        &self,
        input: agena_plugin_host::PreRunInput,
    ) -> agena_plugin_host::sdk::Result<()> {
        assert_eq!(input.kind, agena_plugin_host::RunKind::Compaction);
        self.events.lock().unwrap().push("run.pre".into());
        Ok(())
    }

    #[hook(run.post, summary = "Observe compaction execution settlement", help = "Checks that a manual compaction produces one terminal Run event.")]
    async fn run_after(
        &self,
        input: agena_plugin_host::PostRunInput,
    ) -> agena_plugin_host::sdk::Result<()> {
        assert_eq!(input.kind, agena_plugin_host::RunKind::Compaction);
        self.events.lock().unwrap().push("run.post".into());
        Ok(())
    }

    #[hook(compaction.before, summary = "Inspect compaction admission", help = "Checks the real compaction boundary before history is modified.")]
    async fn before(
        &self,
        input: agena_plugin_host::CompactionBeforeInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::CompactionBeforePatch>> {
        assert_eq!(input.model, "tiny");
        self.events.lock().unwrap().push("compaction.before".into());
        Ok(None)
    }

    #[hook(compaction.after, summary = "Inspect compaction settlement", help = "Records whether compaction committed, failed or was cancelled.")]
    async fn after(
        &self,
        input: agena_plugin_host::CompactionAfterInput,
    ) -> agena_plugin_host::sdk::Result<()> {
        self.events
            .lock()
            .unwrap()
            .push(format!("compaction.after:{}", input.status));
        Ok(())
    }
}

#[derive(Clone)]
struct ProjectionBreakingProbe;

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "projection-breaking",
    version = "test",
    summary = "Break model message projections after compaction starts."
)]
impl ProjectionBreakingProbe {
    #[hook(chat.messages, summary = "Break committed projection", help = "Adds an uncommitted message so projection validation fails after the compaction round opens.")]
    async fn messages(
        &self,
        mut input: agena_plugin_host::ChatMessagesTransformInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::ChatMessagesTransformPatch>> {
        input.messages.insert(
            0,
            agena_plugin_host::ChatMessage::system("uncommitted hook message"),
        );
        Ok(Some(agena_plugin_host::ChatMessagesTransformPatch {
            messages: Some(input.messages),
        }))
    }
}

#[async_trait::async_trait]
impl ModelRuntime for BudgetProvider {
    fn id(&self) -> &str {
        "compaction-budget-test"
    }

    fn default_model(&self) -> &ModelId {
        &self.model
    }

    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "compaction-budget-test")],
        ))
    }

    fn model_metadata(&self, _: &ModelId) -> ModelMetadata {
        let mut metadata = ModelMetadata::default();
        metadata.limits.max_input_tokens = Some(1);
        metadata
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _: agena_provider::CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        panic!("an over-budget compaction must not invoke the provider")
    }
}

async fn fixture_with_plugin<P>(plugin_key: &str, plugin: P) -> (SessionManager, SessionId)
where
    P: agena_plugin_host::sdk::Plugin + 'static,
{
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel
        .workspaces
        .ensure_id("/compaction-tests")
        .await
        .unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Compaction test".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let key: agena_plugin_host::PluginKey = plugin_key.parse().unwrap();
    let mut config = PluginsConfig::default();
    config
        .list
        .insert(plugin_key.to_owned(), ConfiguredPlugin::static_default());
    let plugins = agena_plugin_host::PluginHost::new(PluginHostBuildConfig {
        static_plugins: vec![StaticPluginRegistration::new(key, plugin)],
        config,
        workspace_root: "/compaction-tests".into(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/compaction-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    let mut providers = ProviderRegistry::new();
    providers.register(BudgetProvider {
        model: ModelId::new("tiny"),
    });
    let manager = SessionManager::new(
        kernel,
        Arc::new(providers),
        ContextGovernor::new(Default::default()),
        SessionProcessor::new(plugins),
        executor,
        Default::default(),
    );
    (manager, session)
}

async fn fixture() -> (
    SessionManager,
    SessionId,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (manager, session) = fixture_with_plugin(
        "test.compaction-hooks",
        CompactionProbe {
            events: events.clone(),
        },
    )
    .await;
    (manager, session, events)
}

#[tokio::test]
async fn oversized_compaction_prefix_fails_with_budget_error_without_changing_context() {
    let (manager, session, events) = fixture().await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "history that cannot fit one token".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, execution.id)
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("compaction-budget-test", "tiny"),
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
    let state = manager.state.load_full();
    let control = RunControl {
        session,
        execution: execution.id,
        generation: execution.generation,
        model: options.model.clone(),
        state: state.clone(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::PreparingModel),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: Default::default(),
    };
    let result = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await;
    assert_eq!(
        *events.lock().unwrap(),
        ["compaction.before", "compaction.after:error"],
        "compaction callbacks must bracket the actual failed operation",
    );
    assert!(
        matches!(
            result,
            Err(AppError::PromptBudgetExceeded {
                limit_tokens: 1,
                ..
            })
        ),
        "unexpected result: {result:?}"
    );
    let status = manager
        .kernel()
        .reader
        .prompt_window_status(session)
        .await
        .unwrap();
    assert!(status.checkpoint_entry_id.is_none());
    assert_eq!(
        manager
            .kernel()
            .reader
            .history(session, None, 10)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    attempt
        .finish(RequestId::new(), ExecutionPhase::Failed)
        .await
        .unwrap();
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

// A failure after `begin_compaction` must release the compaction round before
// returning: the automatic-compaction caller continues with a model round, and
// a still-running round makes that round fail with a session conflict.
#[tokio::test]
async fn failed_compaction_releases_its_round_before_the_next_model_round() {
    let (manager, session) =
        fixture_with_plugin("test.projection-breaking", ProjectionBreakingProbe).await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "history to compact".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, execution.id)
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("compaction-budget-test", "tiny"),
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
    let state = manager.state.load_full();
    let control = RunControl {
        session,
        execution: execution.id,
        generation: execution.generation,
        model: options.model.clone(),
        state: state.clone(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::PreparingModel),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: Default::default(),
    };
    let result = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await;
    assert!(
        matches!(
            &result,
            Err(AppError::Config(message))
                if message.contains("invalid model input hook projection")
        ),
        "unexpected compaction result: {result:?}"
    );
    let round = match attempt.begin_current_round(RequestId::new()).await {
        Ok(receipt) => receipt.value,
        Err(error) => panic!(
            "failed compaction leaked its running round and blocked the next model round: {error}"
        ),
    };
    round.finish(RequestId::new(), None, false).await.unwrap();
    attempt
        .finish(RequestId::new(), ExecutionPhase::Failed)
        .await
        .unwrap();
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

// Cancellation fences the attempt before the compaction driver observes its
// token. The fenced mutation is the expected cancellation outcome, not a
// user-visible session conflict.
#[tokio::test]
async fn cancelled_compaction_conflict_is_settled_as_cancelled() {
    let (manager, session, events) = fixture().await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "history to compact".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, execution.id)
        .await
        .unwrap()
        .value;
    attempt
        .finish(RequestId::new(), ExecutionPhase::Cancelled)
        .await
        .unwrap();
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("compaction-budget-test", "tiny"),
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
    let state = manager.state.load_full();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let control = RunControl {
        session,
        execution: execution.id,
        generation: execution.generation,
        model: options.model.clone(),
        state: state.clone(),
        cancel,
        phase: StdMutex::new(agena_domain::ExecutionPhase::Cancelling),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: Default::default(),
    };
    let result = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await;
    assert!(
        matches!(result, Err(AppError::Cancelled)),
        "a cancellation-fenced compaction must not surface as a session conflict: {result:?}"
    );
    assert_eq!(
        *events.lock().unwrap(),
        ["compaction.before", "compaction.after:cancelled"]
    );
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

// The frozen manifest fits admission, but its assistant stream exceeds the
// hydration budget. Compaction must retry using a smaller prefix.
#[tokio::test]
async fn compaction_shrinks_a_prefix_that_exceeds_the_hydration_budget() {
    let (manager, session, events) = fixture().await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "Start".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, execution.id)
        .await
        .unwrap()
        .value;
    attempt
        .notice(RequestId::new(), "Small second entry".into())
        .await
        .unwrap();
    let round = attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let source = round
        .begin_text(RequestId::new(), false)
        .await
        .unwrap()
        .value;
    let chunk = "x".repeat(256 * 1024);
    for _ in 0..64 {
        persist(|| source.append(&chunk)).await.unwrap();
    }
    round.finish(RequestId::new(), None, true).await.unwrap();

    let model = ModelRef::new("compaction-budget-test", "tiny");
    let oversized = attempt
        .begin_compaction(RequestId::new(), 128)
        .await
        .unwrap()
        .value;
    let facts = oversized.prompt().await.unwrap();
    let hydration = manager
        .prompt_hydrator
        .hydrate(&manager.kernel().reader, facts, &model, false)
        .await;
    assert!(matches!(
        hydration,
        Err(KernelError::Invalid(ref detail))
            if detail == "hydrated provider input exceeds its byte budget; compact a smaller prefix"
    ));
    oversized
        .finish(RequestId::new(), None, false)
        .await
        .unwrap();

    let state = manager.state.load_full();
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
        temperature: None,
        max_output_tokens: None,
    };
    let control = RunControl {
        session,
        execution: execution.id,
        generation: execution.generation,
        model,
        state: state.clone(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::PreparingModel),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: Default::default(),
        stream_preempt: Default::default(),
    };
    let result = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await;
    assert!(
        matches!(
            result,
            Err(AppError::PromptBudgetExceeded {
                limit_tokens: 1,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(
        *events.lock().unwrap(),
        ["compaction.before", "compaction.after:error"]
    );
    let status = manager
        .kernel()
        .reader
        .prompt_window_status(session)
        .await
        .unwrap();
    assert!(status.checkpoint_entry_id.is_none());
    assert_eq!(status.consecutive_compaction_failures, 1);
    attempt
        .finish(RequestId::new(), ExecutionPhase::Failed)
        .await
        .unwrap();
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn control_anchors_are_local_boundaries_without_ancestor_authority() {
    let (manager, root, _events) = fixture().await;
    for text in ["first owned request", "latest owned request"] {
        let execution = manager
            .kernel()
            .sessions
            .send(
                RequestId::new(),
                root,
                ComposerDocument(vec![ComposerNode::Text { text: text.into() }]),
            )
            .await
            .unwrap()
            .value;
        manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), root, execution.id)
            .await
            .unwrap()
            .value
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
    }
    let mut last_control = None;
    for purpose in [
        ControlExecutionPurpose::Compaction,
        ControlExecutionPurpose::Continuation,
    ] {
        let execution = manager
            .kernel()
            .sessions
            .start_control_execution(RequestId::new(), root, purpose)
            .await
            .unwrap()
            .value;
        assert_eq!(
            manager.latest_origin_message(root).await.unwrap(),
            Some(execution.message_id)
        );
        manager
            .kernel()
            .sessions
            .cancel(RequestId::new(), root, execution.id)
            .await
            .unwrap();
        last_control = Some(execution.message_id);
    }
    let fork = manager
        .kernel()
        .sessions
        .fork(RequestId::new(), root, last_control.unwrap())
        .await
        .unwrap()
        .value
        .id;
    assert_eq!(manager.latest_origin_message(fork).await.unwrap(), None);
    let continuation = manager
        .kernel()
        .sessions
        .start_control_execution(
            RequestId::new(),
            fork,
            ControlExecutionPurpose::Continuation,
        )
        .await
        .unwrap()
        .value;
    assert_eq!(
        manager.latest_origin_message(fork).await.unwrap(),
        Some(continuation.message_id)
    );
    let nested = manager
        .kernel()
        .sessions
        .fork(RequestId::new(), fork, continuation.message_id)
        .await
        .unwrap()
        .value
        .id;
    assert_eq!(manager.latest_origin_message(nested).await.unwrap(), None);
    for session in [root, fork, nested] {
        let page = manager
            .kernel()
            .reader
            .history(session, None, 100)
            .await
            .unwrap();
        assert_eq!(
            page.entries
                .iter()
                .filter(|entry| matches!(entry.payload, EntryPayload::User { .. }))
                .count(),
            2
        );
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
async fn continuing_after_compaction_keeps_new_context_and_reports_the_latest_failure() {
    let (manager, session, _events) = fixture().await;
    let seed = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "Original request".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, seed.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let compact = manager
        .kernel()
        .sessions
        .start_control_execution(
            RequestId::new(),
            session,
            ControlExecutionPurpose::Compaction,
        )
        .await
        .unwrap()
        .value;
    let compact_attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, compact.id)
        .await
        .unwrap()
        .value;
    let compact_round = compact_attempt
        .begin_compaction(RequestId::new(), 128)
        .await
        .unwrap()
        .value;
    let summary = compact_round
        .begin_text(RequestId::new(), false)
        .await
        .unwrap()
        .value;
    summary
        .append("Remember the original request.")
        .await
        .unwrap();
    compact_round
        .commit_compaction(RequestId::new(), summary.id(), seed.message_id, None)
        .await
        .unwrap();
    compact_attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let classifier_history = manager.classifier_history(session).await.unwrap();
    assert!(classifier_history.contains(
        "[Conversation checkpoint]\nRemember the original request.\n[/Conversation checkpoint]"
    ));
    assert_eq!(
        manager
            .assistant_text(session, summary.id(), 8)
            .await
            .unwrap(),
        "Remember\n[Content preview limited.]"
    );
    let reader = &manager.kernel().reader;
    let head = reader
        .text_range(session, summary.id(), None, 1)
        .await
        .unwrap();
    let tool_preview = crate::session::kernel::input::read_text(
        reader,
        session,
        &head.stream,
        &mut 4096,
        Some((
            8,
            crate::session::kernel::input::TextPreviewContext::ToolOutput,
        )),
    )
    .await
    .unwrap();
    assert_eq!(tool_preview, "Remember\n[Tool output preview limited.]");
    assert_eq!(
        manager.latest_origin_message(session).await.unwrap(),
        Some(compact.message_id)
    );

    // Even a delayed caller referring to the old user request must not retry
    // behind a newer control boundary and lose subsequent context or status.
    let continuation = manager
        .kernel()
        .sessions
        .continue_execution(RequestId::new(), session, seed.message_id)
        .await
        .unwrap()
        .value;
    assert_eq!(continuation.purpose, ExecutionPurpose::Continuation);
    assert!(continuation.message_id > compact.message_id);
    let first_attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, continuation.id)
        .await
        .unwrap()
        .value;
    let first_round = first_attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let response = first_round
        .begin_text(RequestId::new(), false)
        .await
        .unwrap()
        .value;
    response
        .append("Progress made by the first continuation.")
        .await
        .unwrap();
    first_round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    first_attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    let next = manager
        .kernel()
        .sessions
        .continue_execution(
            RequestId::new(),
            session,
            manager
                .latest_origin_message(session)
                .await
                .unwrap()
                .unwrap(),
        )
        .await
        .unwrap()
        .value;
    assert_eq!(next.purpose, ExecutionPurpose::Continuation);
    assert!(next.message_id > continuation.message_id);
    let next_attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, next.id)
        .await
        .unwrap()
        .value;
    let next_round = next_attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    assert!(
        next_round
            .prompt()
            .await
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.entry.id == response.entry_id())
    );
    next_round
        .finish(RequestId::new(), None, false)
        .await
        .unwrap();
    next_attempt
        .finish(RequestId::new(), ExecutionPhase::Failed)
        .await
        .unwrap();
    let state = manager
        .kernel()
        .reader
        .control_snapshot(session, 1)
        .await
        .unwrap();
    assert_eq!(state.summary.state, agena_domain::SessionStateKind::Failed);
    assert_eq!(state.summary.user_message_count, 1);
    assert_eq!(
        manager
            .kernel()
            .reader
            .execution(session, seed.id)
            .await
            .unwrap()
            .generation,
        seed.generation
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
async fn manual_compaction_has_one_run_lifecycle_and_its_own_compaction_hooks() {
    let (manager, session, events) = fixture().await;
    let original = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "An input that the compact model cannot fit".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, original.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let execution = manager
        .kernel()
        .sessions
        .start_control_execution(
            RequestId::new(),
            session,
            ControlExecutionPurpose::Compaction,
        )
        .await
        .unwrap()
        .value;
    let run = manager
        .supervise(
            execution,
            SessionRunOptions {
                selection_override: None,
                model: ModelRef::new("compaction-budget-test", "tiny"),
                thinking_mode: None,
                speed_mode: None,
                verbosity: None,
                model_supports_parallel_tool_calls: None,
                thinking: None,
                request_override: Default::default(),
                system: None,
                temperature: None,
                max_output_tokens: None,
            },
            true,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), run.wait_settled())
        .await
        .expect("the compaction run should settle");
    let events = events.lock().unwrap().clone();
    assert_eq!(events.iter().filter(|event| *event == "run.pre").count(), 1);
    assert_eq!(
        events.iter().filter(|event| *event == "run.post").count(),
        1
    );
    assert!(
        events.contains(&"compaction.before".to_owned()),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.starts_with("compaction.after:")),
        "{events:?}"
    );
}

struct RecordingCompactionProvider {
    model: ModelId,
    requests: Arc<std::sync::Mutex<Vec<agena_provider::CompletionRequest>>>,
    empty_first_response: bool,
}

#[async_trait::async_trait]
impl ModelRuntime for RecordingCompactionProvider {
    fn id(&self) -> &str {
        "warm-compaction-test"
    }

    fn default_model(&self) -> &ModelId {
        &self.model
    }

    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "warm-compaction-test")],
        ))
    }

    fn model_metadata(&self, _: &ModelId) -> ModelMetadata {
        let mut metadata = ModelMetadata::default();
        metadata.limits.context_window_tokens = Some(128_000);
        metadata.limits.max_input_tokens = Some(120_000);
        metadata.limits.max_output_tokens = Some(8_192);
        metadata
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        request: agena_provider::CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let mut recorded = self.requests.lock().unwrap();
        let attempt = recorded.len();
        recorded.push(request);
        let text = if self.empty_first_response && attempt == 0 {
            String::new()
        } else {
            "Compacted summary checkpoint.".to_owned()
        };
        Ok(CompletionResponse {
            provider_id: agena_domain::ProviderId::new("warm-compaction-test"),
            model: self.model.clone(),
            text,
            reasoning_text: None,
            finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
            tool_calls: Vec::new(),
            usage: None,
            provider_metadata: None,
        })
    }
}

async fn recording_fixture(
    empty_first_response: bool,
) -> (
    SessionManager,
    SessionId,
    Arc<std::sync::Mutex<Vec<agena_provider::CompletionRequest>>>,
) {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel
        .workspaces
        .ensure_id("/warm-compaction-tests")
        .await
        .unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Warm compaction test".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let plugins = agena_plugin_host::PluginHost::new(PluginHostBuildConfig {
        static_plugins: Vec::new(),
        config: PluginsConfig::default(),
        workspace_root: "/warm-compaction-tests".into(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/warm-compaction-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    let mut providers = ProviderRegistry::new();
    providers.register(RecordingCompactionProvider {
        model: ModelId::new("warm-model"),
        requests: requests.clone(),
        empty_first_response,
    });
    let manager = SessionManager::new(
        kernel,
        Arc::new(providers),
        ContextGovernor::new(Default::default()),
        SessionProcessor::new(plugins),
        executor,
        Default::default(),
    );
    (manager, session, requests)
}

#[tokio::test]
async fn local_compaction_preserves_prefix_tools_and_cache_key_for_warm_cache_hit() {
    let (manager, session, requests) = recording_fixture(false).await;
    let seed = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "Remember project architecture decisions.".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, seed.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    let compact = manager
        .kernel()
        .sessions
        .start_control_execution(
            RequestId::new(),
            session,
            ControlExecutionPurpose::Compaction,
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, compact.id)
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("warm-compaction-test", "warm-model"),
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
    let state = manager.state.load_full();
    let control = RunControl {
        session,
        execution: compact.id,
        generation: compact.generation,
        model: options.model.clone(),
        state: state.clone(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::PreparingModel),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: Default::default(),
    };
    let committed = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await
        .unwrap();
    assert!(committed);

    {
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let req = &recorded[0];
        assert!(
            !req.disable_tools,
            "warm-cache compaction should preserve tool declarations instead of rewriting history"
        );
        assert!(
            !req.tool_api_functions.is_empty(),
            "warm-cache compaction should include the same Tool API bindings as normal turns"
        );
        assert_eq!(
            req.prompt_cache_key.as_deref(),
            Some(session_prompt_cache_key(session).as_str())
        );
        assert!(
            req.system
                .as_deref()
                .is_some_and(|sys| !sys.starts_with("Summarize the conversation")),
            "warm-cache compaction must not overwrite the cached system prompt"
        );
        let last_turn = req.turns.last().expect("trailing compaction prompt turn");
        assert_eq!(last_turn.role, agena_domain::Role::User);
        assert!(
            last_turn
                .as_text_lossy()
                .contains("Summarize the conversation"),
            "compaction instruction should be appended as the final user turn"
        );
    }
    attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn local_compaction_falls_back_to_disabled_tools_if_warm_request_returns_empty_text() {
    let (manager, session, requests) = recording_fixture(true).await;
    let seed = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "First turn".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, seed.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    let compact = manager
        .kernel()
        .sessions
        .start_control_execution(
            RequestId::new(),
            session,
            ControlExecutionPurpose::Compaction,
        )
        .await
        .unwrap()
        .value;
    let attempt = manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), session, compact.id)
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("warm-compaction-test", "warm-model"),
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
    let state = manager.state.load_full();
    let control = RunControl {
        session,
        execution: compact.id,
        generation: compact.generation,
        model: options.model.clone(),
        state: state.clone(),
        cancel: CancellationToken::new(),
        phase: StdMutex::new(agena_domain::ExecutionPhase::PreparingModel),
        done: Notify::new(),
        budget: None,
        failure: Default::default(),
        settled: std::sync::atomic::AtomicBool::new(false),
        stream_preempt: Default::default(),
    };
    let committed = manager
        .perform_compaction(&attempt, &control, &options, &state, None, false)
        .await
        .unwrap();
    assert!(committed);

    {
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(!recorded[0].disable_tools);
        assert!(recorded[1].disable_tools);
        assert!(
            recorded[1]
                .system
                .as_deref()
                .is_some_and(|sys| sys.starts_with("Summarize the conversation"))
        );
    }
    attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    manager
        .kernel_runtime
        .ports
        .clone()
        .shutdown()
        .await
        .unwrap();
}
