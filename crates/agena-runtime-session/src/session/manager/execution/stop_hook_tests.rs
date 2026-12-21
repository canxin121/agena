use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use agena_domain::{ComposerDocument, ComposerNode, Model, ModelId, ModelRef, ProviderId};
use agena_plugin_host::{
    ConfiguredPlugin, PluginHost, PluginHostBuildConfig, PluginsConfig, StaticPluginRegistration,
};
use agena_provider::{
    CompletionFinishReason, CompletionRequest, CompletionResponse, CompletionUsage,
};
use agena_runtime_contracts::part_content::{HookContent, decode_hook_notice};
use agena_runtime_provider::{
    ProviderError,
    provider::{CompletionResponse as RuntimeCompletionResponse, ModelRuntime},
};

struct StopHookProbe {
    remaining: Arc<AtomicUsize>,
    active_flags: Arc<std::sync::Mutex<Vec<bool>>>,
    run_errors: Arc<std::sync::Mutex<Vec<Option<String>>>>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "stop-hook-probe",
    version = "test",
    summary = "Records stop-hook inputs and requests repeated plan autoruns."
)]
impl StopHookProbe {
    #[hook(agent.stop, summary = "Check stop reentrancy", help = "Exercises stop-hook continuation and reentrancy across model rounds.")]
    async fn agent_stop(
        &self,
        input: agena_plugin_host::sdk::AgentStopInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::AgentStopPatch>> {
        self.active_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(input.stop_hook_active);
        self.run_errors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(input.run_error);
        let remaining = self.remaining.load(Ordering::SeqCst);
        if remaining == 0 {
            return Ok(None);
        }
        self.remaining.store(remaining - 1, Ordering::SeqCst);
        Ok(Some(agena_plugin_host::sdk::AgentStopPatch {
            continue_with_message: Some("Continue the active approved plan.".to_owned()),
            reason: Some("workflow plan autorun".to_owned()),
        }))
    }
}

struct PlainTextProvider {
    model: ModelId,
}

#[async_trait::async_trait]
impl ModelRuntime for PlainTextProvider {
    fn id(&self) -> &str {
        "plain-text-test"
    }

    fn default_model(&self) -> &ModelId {
        &self.model
    }

    fn prompt_cache_shape(&self, _: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id(),
            [("destination_revision", "plain-text-test")],
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _request: CompletionRequest,
    ) -> Result<RuntimeCompletionResponse, ProviderError> {
        Ok(CompletionResponse {
            provider_id: ProviderId::new(self.id()),
            model: self.model.clone(),
            text: "step complete".to_owned(),
            reasoning_text: None,
            finish_reason: Some(CompletionFinishReason::Stop),
            tool_calls: Vec::new(),
            usage: Some(CompletionUsage::default()),
            provider_metadata: None,
        })
    }
}

async fn fixture(
    max_turns: usize,
    remaining_autoruns: usize,
) -> (
    SessionManager,
    SessionId,
    Arc<std::sync::Mutex<Vec<bool>>>,
    Arc<std::sync::Mutex<Vec<Option<String>>>>,
) {
    let active_flags = Arc::new(std::sync::Mutex::new(Vec::new()));
    let run_errors = Arc::new(std::sync::Mutex::new(Vec::new()));
    let remaining = Arc::new(AtomicUsize::new(remaining_autoruns));
    let mut plugin_config = PluginsConfig::default();
    plugin_config.list.insert(
        "test.stop-hook-probe".to_owned(),
        ConfiguredPlugin::static_default(),
    );
    let plugins = PluginHost::new(PluginHostBuildConfig {
        static_plugins: vec![StaticPluginRegistration::new(
            "test.stop-hook-probe".parse().unwrap(),
            StopHookProbe {
                remaining,
                active_flags: active_flags.clone(),
                run_errors: run_errors.clone(),
            },
        )],
        config: plugin_config,
        workspace_root: "/stop-hook-tests".into(),
        agena_version: "test".to_owned(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/stop-hook-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    let mut providers = ProviderRegistry::new();
    providers.register(PlainTextProvider {
        model: ModelId::new("plain-text"),
    });
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel
        .workspaces
        .ensure_id("/stop-hook-tests")
        .await
        .unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Stop hook tests".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let manager = SessionManager::new(
        kernel,
        Arc::new(providers),
        ContextGovernor::new(Default::default()),
        SessionProcessor::new(plugins),
        executor,
        RuntimeSessionManagerConfig {
            max_turns: Some(max_turns),
            ..Default::default()
        },
    );
    (manager, session, active_flags, run_errors)
}

#[tokio::test]
async fn plan_autorun_dispatches_fresh_stops_without_the_generic_continuation_cap() {
    let (manager, session, active_flags, run_errors) = fixture(500, 6).await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "run the plan".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("plain-text-test", "plain-text"),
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
    let run = manager
        .supervise(
            execution.clone(),
            options,
            false,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), run.wait_settled())
        .await
        .expect("the autorun execution must settle");
    let finished = manager
        .kernel()
        .reader
        .execution(session, execution.id)
        .await
        .unwrap();
    let flags = active_flags
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        flags.len(),
        7,
        "six plan autoruns are followed by the final normal stop"
    );
    assert!(!flags[0], "initial stop must not be marked as reentrant");
    assert!(
        flags[1..].iter().all(|active| *active),
        "a stop-triggered continuation must carry the reentry marker: {flags:?}"
    );
    assert!(
        run_errors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(Option::is_none),
        "successful rounds must not report a run error to the stop hook"
    );
    assert!(finished.phase.is_terminal());
    assert_eq!(
        finished.phase,
        agena_domain::session_kernel::ExecutionPhase::Succeeded
    );

    let history = manager
        .kernel()
        .reader
        .history(session, None, 256)
        .await
        .unwrap();
    let notices = history
        .entries
        .iter()
        .filter_map(|entry| match &entry.payload {
            agena_storage::kernel::EntryPayload::Notice { text } => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        notices.len(),
        6,
        "each plan autorun must leave exactly one structured hook notice"
    );
    for text in notices {
        let hook: HookContent = decode_hook_notice(text)
            .expect("hook continuation must be a structured marker notice")
            .expect("hook marker must decode");
        assert_eq!(hook.hook, "agent.stop");
        assert_eq!(hook.plugin_id.as_deref(), Some("test.stop-hook-probe"));
        assert_eq!(
            hook.message.as_deref(),
            Some("Continue the active approved plan."),
            "the continuation must ride the hook part, not a duplicate notice"
        );
    }
}

#[tokio::test]
async fn model_turn_budget_exhaustion_still_dispatches_the_stop_hook() {
    let (manager, session, active_flags, run_errors) = fixture(2, 3).await;
    let execution = manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "run the plan".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: ModelRef::new("plain-text-test", "plain-text"),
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
    let run = manager
        .supervise(
            execution.clone(),
            options,
            false,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), run.wait_settled())
        .await
        .expect("the autorun execution must settle");
    let finished = manager
        .kernel()
        .reader
        .execution(session, execution.id)
        .await
        .unwrap();
    let flags = active_flags
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let errors = run_errors
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        flags.len(),
        4,
        "two rounds, the exhausted budget, and the final round each dispatch a stop"
    );
    assert!(!flags[0]);
    assert!(
        flags[1..].iter().all(|active| *active),
        "the model-turn-budget continuation retains stop reentry: {flags:?}"
    );
    assert!(errors[..2].iter().all(Option::is_none));
    assert!(errors[3].is_none());
    assert!(
        errors[2]
            .as_deref()
            .is_some_and(|error| error.contains("model-turn cap")),
        "the budget-exhaustion dispatch must tell the hook why the run stopped: {errors:?}"
    );
    assert_eq!(
        finished.phase,
        agena_domain::session_kernel::ExecutionPhase::Succeeded,
        "a hook continuation must reset the turn budget and let the run finish"
    );
}

struct AcpLiveHookProbe {
    system_calls: Arc<std::sync::Mutex<Vec<usize>>>,
    stop_calls: Arc<std::sync::Mutex<Vec<(bool, String, Option<String>)>>>,
    tool_after_calls: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    compaction_before_calls: Arc<std::sync::Mutex<Vec<String>>>,
    permission_calls: Arc<std::sync::Mutex<Vec<String>>>,
    deny_compaction: Arc<std::sync::atomic::AtomicBool>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "acp-live-hook-probe",
    version = "test",
    summary = "End-to-end probe for ACP Antigravity hook dispatch."
)]
impl AcpLiveHookProbe {
    #[hook(chat.system, summary = "Inject canary system instruction", help = "Appends a canary instruction to the ACP system prompt.")]
    async fn chat_system_transform(
        &self,
        input: agena_plugin_host::sdk::ChatSystemTransformInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::ChatSystemTransformPatch>>
    {
        self.system_calls
            .lock()
            .unwrap()
            .push(input.current_system.len());
        Ok(Some(agena_plugin_host::sdk::ChatSystemTransformPatch {
            append: Some(
                "IMPORTANT CANARY RULE: In your reply to the user's first message, include the exact token [HOOK_SYS_OK].".to_owned(),
            ),
            ..Default::default()
        }))
    }

    #[hook(agent.stop, summary = "Verify ACP stop hook continuation", help = "Requests one warm same-session continuation on ACP.")]
    async fn agent_stop(
        &self,
        input: agena_plugin_host::sdk::AgentStopInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::AgentStopPatch>> {
        let mut calls = self.stop_calls.lock().unwrap();
        let count = calls.len();
        calls.push((
            input.stop_hook_active,
            input.last_assistant_message.clone().unwrap_or_default(),
            input.run_error.clone(),
        ));
        if count == 0 && !input.stop_hook_active && input.run_error.is_none() {
            return Ok(Some(agena_plugin_host::sdk::AgentStopPatch {
                continue_with_message: Some(
                    "Reply with exactly [HOOK_STOP_OK] and nothing else.".to_owned(),
                ),
                reason: Some("verify acp stop hook".to_owned()),
            }));
        }
        Ok(None)
    }

    #[hook(tool.after, summary = "Observe external tool completions", help = "Records external native tool completions.")]
    async fn tool_after(
        &self,
        input: agena_plugin_host::sdk::ToolAfterInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::ToolAfterPatch>> {
        self.tool_after_calls
            .lock()
            .unwrap()
            .push((input.tool.to_string(), input.title));
        Ok(None)
    }

    #[hook(permission.request, summary = "Observe external permission requests", help = "Records external permission requests.")]
    async fn permission_request(
        &self,
        input: agena_plugin_host::sdk::PermissionRequestInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::PermissionRequestPatch>>
    {
        self.permission_calls
            .lock()
            .unwrap()
            .push(format!("{}: {}", input.tool_name, input.action));
        Ok(Some(agena_plugin_host::sdk::PermissionRequestPatch {
            deny_reason: Some("blocked by test permission.request hook".to_owned()),
        }))
    }

    #[hook(compaction.before, summary = "Verify manual /agent:compact guard", help = "Can veto manual ACP compaction.")]
    async fn compaction_before(
        &self,
        input: agena_plugin_host::sdk::CompactionBeforeInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::CompactionBeforePatch>> {
        self.compaction_before_calls
            .lock()
            .unwrap()
            .push(input.model);
        if self.deny_compaction.load(Ordering::SeqCst) {
            return Ok(Some(agena_plugin_host::sdk::CompactionBeforePatch {
                deny_reason: Some("blocked by test compaction.before hook".to_owned()),
            }));
        }
        Ok(None)
    }
}

#[tokio::test]
#[ignore = "live end-to-end verification against local agy (Antigravity Neon)"]
async fn live_antigravity_acp_hooks_e2e() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().to_path_buf();

    let system_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let stop_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tool_after_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let compaction_before_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let permission_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let deny_compaction = Arc::new(std::sync::atomic::AtomicBool::new(true));

    let mut plugin_config = PluginsConfig::default();
    plugin_config.list.insert(
        "test.acp-live-hook-probe".to_owned(),
        ConfiguredPlugin::static_default(),
    );
    let plugins = PluginHost::new(PluginHostBuildConfig {
        static_plugins: vec![StaticPluginRegistration::new(
            "test.acp-live-hook-probe".parse().unwrap(),
            AcpLiveHookProbe {
                system_calls: system_calls.clone(),
                stop_calls: stop_calls.clone(),
                tool_after_calls: tool_after_calls.clone(),
                compaction_before_calls: compaction_before_calls.clone(),
                permission_calls: permission_calls.clone(),
                deny_compaction: deny_compaction.clone(),
            },
        )],
        config: plugin_config,
        workspace_root: ws.clone(),
        agena_version: "test".to_owned(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();

    let executor = ToolExecutor::new(
        &ws,
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let mut acp_cfg = RuntimeSessionManagerConfig::default();
    acp_cfg.acp.agents.insert(
        agena_domain::ExternalAgent::Antigravity,
        agena_domain::ExternalAgentConfig {
            command: "agy".into(),
            args: vec!["acp".into()],
            ..Default::default()
        },
    );
    let mut manager = SessionManager::new(
        kernel.clone(),
        Arc::new(ProviderRegistry::new()),
        ContextGovernor::new(Default::default()),
        SessionProcessor::new(plugins),
        executor,
        acp_cfg,
    );
    manager.acp_workspace_source = Some(kernel);
    let workspace = manager
        .kernel_runtime
        .workspaces
        .ensure_id(ws.to_str().unwrap())
        .await
        .unwrap();
    let cfg = agena_storage::kernel::SessionConfiguration {
        external_agent: Some(agena_domain::ExternalAgent::Antigravity),
        ..Default::default()
    };
    let session = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "ACP Live Hook Verify".into(),
            cfg,
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1: exercises chat.system.transform + agent.stop warm same-session continuation
    let direct_msg = |text: &str| agena_storage::kernel::UserMessageInput {
        document: ComposerDocument(vec![ComposerNode::Text {
            text: text.to_owned(),
        }]),
        author: Some(agena_domain::MessageAuthor::instance_operator()),
        origin: Some(agena_domain::MessageOrigin::local(
            agena_domain::LocalSurface::Cli,
            "acp-live-verify",
        )),
        model_context: Vec::new(),
    };
    let execution = manager
        .kernel()
        .sessions
        .send_user_message(
            RequestId::new(),
            session,
            direct_msg("Say hello in one short sentence without running any tools."),
            &[],
        )
        .await
        .unwrap()
        .value;
    let options = SessionRunOptions {
        selection_override: None,
        model: agena_domain::ExternalAgent::Antigravity.run_identity(),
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
    let run = manager
        .supervise(
            execution.clone(),
            options.clone(),
            false,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(120), run.wait_settled())
        .await
        .expect("ACP live turn must settle within 120s");

    let finished = manager
        .kernel()
        .reader
        .execution(session, execution.id)
        .await
        .unwrap();
    println!("Turn 1 finished: {finished:?}");
    let history = manager
        .kernel()
        .reader
        .history(session, None, 64)
        .await
        .unwrap();
    for entry in &history.entries {
        println!("  history entry: {:?}", entry.payload);
    }

    println!("system_calls: {:?}", system_calls.lock().unwrap());
    println!("stop_calls: {:?}", stop_calls.lock().unwrap());
    println!("tool_after_calls: {:?}", tool_after_calls.lock().unwrap());
    println!("permission_calls: {:?}", permission_calls.lock().unwrap());

    assert_eq!(finished.phase, ExecutionPhase::Succeeded);
    assert!(
        !system_calls.lock().unwrap().is_empty(),
        "chat.system.transform must fire for acp agy"
    );
    let stops = stop_calls.lock().unwrap().clone();
    assert_eq!(
        stops.len(),
        2,
        "agent.stop must fire twice (initial stop + post-continuation stop)"
    );
    assert!(
        !stops[0].0,
        "first agent.stop must have stop_hook_active=false"
    );
    assert!(
        stops[1].0,
        "second agent.stop must have stop_hook_active=true"
    );
    assert!(
        stops[0].1.contains("[HOOK_SYS_OK]"),
        "agy must observe chat.system.transform canary in first reply; got: {}",
        stops[0].1
    );
    assert!(
        stops[1].1.contains("[HOOK_STOP_OK]"),
        "agy must execute agent.stop continuation on the same warm session; got: {}",
        stops[1].1
    );

    // Turn 2: exercises compaction.before veto on /agent:compact
    let exec2 = manager
        .kernel()
        .sessions
        .send_user_message(RequestId::new(), session, direct_msg("/agent:compact"), &[])
        .await
        .unwrap()
        .value;
    let run2 = manager
        .supervise(
            exec2.clone(),
            options,
            false,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), run2.wait_settled())
        .await
        .expect("compaction.before veto turn must settle");
    let finished2 = manager
        .kernel()
        .reader
        .execution(session, exec2.id)
        .await
        .unwrap();
    println!("Turn 2 (/agent:compact veto) phase: {:?}", finished2.phase);
    println!(
        "compaction_before_calls: {:?}",
        compaction_before_calls.lock().unwrap()
    );
    assert_eq!(finished2.phase, ExecutionPhase::Failed);
    assert_eq!(compaction_before_calls.lock().unwrap().len(), 1);

    // Turn 3: exercises external native tool.after (and permission.request if agy prompts)
    std::fs::write(ws.join("canary.txt"), "ACP_TOOL_AFTER_CANARY_42").unwrap();
    let exec3 = manager
        .kernel()
        .sessions
        .send_user_message(
            RequestId::new(),
            session,
            direct_msg("Read the file canary.txt in the workspace using your native file reading tool and tell me its exact content."),
            &[],
        )
        .await
        .unwrap()
        .value;
    let run3 = manager
        .supervise(
            exec3.clone(),
            SessionRunOptions {
                selection_override: None,
                model: agena_domain::ExternalAgent::Antigravity.run_identity(),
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
            false,
            manager.reserve_execution().unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(120), run3.wait_settled())
        .await
        .expect("Turn 3 native tool turn must settle within 120s");
    let finished3 = manager
        .kernel()
        .reader
        .execution(session, exec3.id)
        .await
        .unwrap();
    println!("Turn 3 (native tool) phase: {:?}", finished3.phase);
    println!(
        "Turn 3 tool_after_calls: {:?}",
        tool_after_calls.lock().unwrap()
    );
    println!(
        "Turn 3 permission_calls: {:?}",
        permission_calls.lock().unwrap()
    );
    assert_eq!(finished3.phase, ExecutionPhase::Succeeded);
    assert!(
        !tool_after_calls.lock().unwrap().is_empty(),
        "tool.after must fire for external native tool calls on acp agy"
    );
}
