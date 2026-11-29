use super::*;
use agena_domain::{AgentStatus, PermissionReplyKind, SessionRelationKind};

mod usage_legacy_permissions;

async fn fixture() -> (SessionManager, SessionId) {
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel.workspaces.ensure_id("/query-tests").await.unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Query tests".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let plugins = agena_plugin_host::PluginHost::new(agena_plugin_host::PluginHostBuildConfig {
        static_plugins: vec![],
        config: Default::default(),
        workspace_root: "/query-tests".into(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/query-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    (
        SessionManager::new(
            kernel,
            Arc::new(ProviderRegistry::default()),
            ContextGovernor::new(Default::default()),
            SessionProcessor::new(plugins),
            executor,
            Default::default(),
        ),
        session,
    )
}

async fn send(manager: &SessionManager, session: SessionId) -> ExecutionView {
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
}

#[tokio::test]
async fn transcript_search_includes_inherited_text_and_crosses_content_chunks() {
    use agena_plugin_host::sdk::host_api::{HostSessionReadRequest, HostSessionSearchRequest};

    let (manager, root) = fixture().await;
    let kernel = manager.kernel();
    let queued = send(&manager, root).await;
    let attempt = kernel
        .executor
        .claim_next(RequestId::new(), root, queued.id)
        .await
        .unwrap()
        .value;
    let round = attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let reasoning = round
        .begin_text(RequestId::new(), true)
        .await
        .unwrap()
        .value;
    reasoning.append("hidden needle").await.unwrap();
    reasoning.finish(RequestId::new()).await.unwrap();
    let output = round
        .begin_text(RequestId::new(), false)
        .await
        .unwrap()
        .value;
    let assistant_id = output.entry_id();
    // The match starts before the first scan chunk ends and finishes in the next.
    let prefix = "x".repeat(32 * 1024 - 2);
    output
        .append(&format!("{prefix}中 Straße needle"))
        .await
        .unwrap();
    output.finish(RequestId::new()).await.unwrap();
    round.finish(RequestId::new(), None, true).await.unwrap();
    attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let fork = kernel
        .sessions
        .fork(RequestId::new(), root, assistant_id)
        .await
        .unwrap()
        .value
        .id;
    kernel
        .sessions
        .clear(RequestId::new(), root, ClearMode::History)
        .await
        .unwrap();

    let search = |target, query: &str| HostSessionSearchRequest {
        query: query.into(),
        session_id: Some(target),
        limit: None,
        cursor: None,
    };
    let result = manager
        .search_session_transcript(root.get(), search(fork.get(), "中 STRAẞE NEEDLE"))
        .await
        .unwrap();
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    let hit = &result["hits"][0];
    assert_eq!(hit["entry_id"], assistant_id.get());
    assert_eq!(hit["role"], "assistant");
    assert_eq!(hit["match_byte_offset"], prefix.len());
    let read = manager
        .read_session_transcript(
            root.get(),
            HostSessionReadRequest {
                session_id: Some(fork.get()),
                entry_id: Some(assistant_id.get()),
                direction: Default::default(),
                byte_offset: hit["match_byte_offset"].as_u64(),
                limit: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(read["entries"][0]["text"], "中 Straße needle");

    let private = manager
        .search_session_transcript(root.get(), search(fork.get(), "hidden needle"))
        .await
        .unwrap();
    assert_eq!(private["hits"].as_array().unwrap().len(), 0);
    let retired = manager
        .search_session_transcript(root.get(), search(root.get(), "needle"))
        .await
        .unwrap();
    assert_eq!(retired["hits"].as_array().unwrap().len(), 0);
    assert!(
        manager
            .read_session_transcript(
                root.get(),
                HostSessionReadRequest {
                    session_id: Some(root.get()),
                    entry_id: Some(assistant_id.get()),
                    direction: Default::default(),
                    byte_offset: None,
                    limit: None,
                }
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transcript_search_keeps_bot_and_subagent_history_in_its_source_scope() {
    use agena_domain::{SessionOwner, SessionSurface};
    use agena_plugin_host::sdk::host_api::{HostSessionReadRequest, HostSessionSearchRequest};

    let (manager, root) = fixture().await;
    let kernel = manager.kernel();
    let workspace = kernel
        .reader
        .metadata(root)
        .await
        .unwrap()
        .workspace_id
        .unwrap();
    let bot = kernel
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Channel".into(),
            SessionConfiguration {
                owner: Some(SessionOwner {
                    bot: uuid::Uuid::new_v4(),
                    surface: SessionSurface::Direct,
                    scope_key: Some("private-channel".into()),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    let nested = kernel
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Channel child".into(),
            SessionConfiguration {
                parent_session_id: Some(bot),
                relation_kind: SessionRelationKind::Child,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    let subagent = kernel
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Agent".into(),
            SessionConfiguration {
                parent_session_id: Some(root),
                relation_kind: SessionRelationKind::Subagent,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    for session in [root, bot, nested, subagent] {
        send(&manager, session).await;
    }
    let search = |session_id| HostSessionSearchRequest {
        query: "hi".into(),
        session_id,
        limit: None,
        cursor: None,
    };
    let read = |session_id| HostSessionReadRequest {
        session_id: Some(session_id),
        entry_id: None,
        direction: Default::default(),
        byte_offset: None,
        limit: None,
    };
    for source in [root, bot, nested, subagent] {
        let result = manager
            .search_session_transcript(source.get(), search(None))
            .await
            .unwrap();
        assert_eq!(result["hits"].as_array().unwrap().len(), 1);
        assert_eq!(result["hits"][0]["session_id"], source.get());
        for target in [root, bot, nested, subagent]
            .into_iter()
            .filter(|target| *target != source)
        {
            assert!(
                manager
                    .search_session_transcript(source.get(), search(Some(target.get())))
                    .await
                    .is_err()
            );
            assert!(
                manager
                    .read_session_transcript(source.get(), read(target.get()))
                    .await
                    .is_err()
            );
        }
    }
}

async fn assert_workflow(manager: &SessionManager, session: SessionId, expected: WorkflowState) {
    assert_eq!(
        manager.get_session(session.get()).await.unwrap().workflow,
        expected,
        "runtime session {}",
        session.get(),
    );
    let snapshot = manager
        .kernel()
        .reader
        .control_snapshot(session, 128)
        .await
        .unwrap();
    assert_eq!(
        SessionQueryService::execution_context(manager, &snapshot)
            .await
            .unwrap()
            .workflow_state,
        expected,
        "execution projection {}",
        session.get(),
    );
}

#[tokio::test]
async fn execution_projection_keeps_selected_and_inherited_model_modes_separate() {
    let (manager, session) = fixture().await;
    manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            session,
            agena_storage::kernel::SelectionChange::ThinkingMode(Some("high".into())),
        )
        .await
        .unwrap();
    let snapshot = manager
        .kernel()
        .reader
        .control_snapshot(session, 1)
        .await
        .unwrap();
    let context = SessionQueryService::execution_context(&manager, &snapshot)
        .await
        .unwrap();
    assert_eq!(
        context.selected_selection.thinking_mode.as_deref(),
        Some("high")
    );
    assert_eq!(context.selected_selection.provider, None);
    assert_eq!(context.inherited_selection.thinking_mode, None);
    assert_eq!(context.model_thinking_mode.as_deref(), Some("high"));

    manager
        .kernel()
        .sessions
        .update_selection(
            RequestId::new(),
            session,
            agena_storage::kernel::SelectionChange::ThinkingMode(None),
        )
        .await
        .unwrap();
    let snapshot = manager
        .kernel()
        .reader
        .control_snapshot(session, 1)
        .await
        .unwrap();
    let context = SessionQueryService::execution_context(&manager, &snapshot)
        .await
        .unwrap();
    assert_eq!(context.selected_selection.thinking_mode, None);
    assert_eq!(context.inherited_selection.thinking_mode, None);
}

#[tokio::test]
async fn related_sessions_project_their_own_tool_and_interaction_workflow() {
    let (manager, root) = fixture().await;
    let seed = send(&manager, root).await;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), root, seed.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let workspace = manager
        .kernel()
        .reader
        .metadata(root)
        .await
        .unwrap()
        .workspace_id
        .expect("project fixture workspace");
    let mut sessions = vec![root];
    let mut parent = root;
    for _ in 0..2 {
        parent = manager
            .kernel()
            .sessions
            .fork(RequestId::new(), parent, seed.message_id)
            .await
            .unwrap()
            .value
            .id;
        sessions.push(parent);
    }
    for relation_kind in [SessionRelationKind::Child, SessionRelationKind::Subagent] {
        sessions.push(
            manager
                .kernel()
                .sessions
                .create_configured(
                    RequestId::new(),
                    workspace,
                    relation_kind.as_str().into(),
                    SessionConfiguration {
                        parent_session_id: Some(parent),
                        relation_kind,
                        agent: relation_kind
                            .is_subagent()
                            .then(|| SessionAgentConfiguration {
                                assignment: Default::default(),
                                origin_message_id: None,
                                workflow: None,
                                cordis: None,
                                name: "workflow_probe".into(),
                                status: AgentStatus::Created,
                                started_at_ms: None,
                                finished_at_ms: None,
                                failure: None,
                                limits: Default::default(),
                            }),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .value
                .id,
        );
    }
    let mut active = Vec::new();
    for &session in &sessions {
        assert_workflow(&manager, session, WorkflowState::Quiescent).await;
        let execution = send(&manager, session).await;
        let attempt = manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, execution.id)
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
                    call_id: "probe".into(),
                    name: "workflow-probe".into(),
                    input: serde_json::json!({}),
                },
            )
            .await
            .unwrap()
            .value;
        assert_workflow(&manager, session, WorkflowState::ToolPending).await;
        active.push((session, attempt, round, tool));
    }

    for (index, (session, attempt, round, tool)) in active.iter().enumerate() {
        let interaction = tool
            .request_interaction(
                RequestId::new(),
                InteractionRequest::Permission {
                    action_key: serde_json::to_string(&PermissionAction::Tool {
                        tool_name: "workflow-probe".into(),
                        qualifier: None,
                    })
                    .unwrap(),
                    description: "Confirm the owning session".into(),
                },
            )
            .await
            .unwrap()
            .value;
        for (other_index, &other) in sessions.iter().enumerate() {
            let expected = if other == *session {
                WorkflowState::AwaitingInteraction
            } else if other_index < index {
                WorkflowState::Quiescent
            } else {
                WorkflowState::ToolPending
            };
            assert_workflow(&manager, other, expected).await;
        }
        manager
            .kernel()
            .sessions
            .reply(
                RequestId::new(),
                *session,
                interaction,
                InteractionDecision::Permission {
                    reply: agena_domain::PermissionReply {
                        request_id: interaction.get().to_string(),
                        kind: PermissionReplyKind::AllowOnce,
                        reason: None,
                        scope: None,
                    },
                    allowed: true,
                },
                None,
            )
            .await
            .unwrap();
        assert_workflow(&manager, *session, WorkflowState::ToolPending).await;
        let snapshot = manager
            .kernel()
            .reader
            .control_snapshot(*session, 128)
            .await
            .unwrap();
        tool.complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: serde_json::json!({"ok": true}),
            },
        )
        .await
        .unwrap();
        round.finish(RequestId::new(), None, true).await.unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
        assert_workflow(&manager, *session, WorkflowState::Quiescent).await;
        assert_eq!(
            SessionQueryService::execution_context(&manager, &snapshot)
                .await
                .unwrap()
                .workflow_state,
            WorkflowState::ToolPending,
            "a captured control snapshot must not reread later state",
        );
    }
}

#[tokio::test]
async fn session_tool_context_defaults_to_its_owning_workspace() {
    let (manager, _) = fixture().await;
    let workspace_path = std::path::PathBuf::from("/query-tests-secondary");
    let workspace = manager
        .kernel_runtime
        .workspaces
        .ensure_id(workspace_path.to_str().unwrap())
        .await
        .unwrap();
    let root = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Other workspace".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let seed = send(&manager, root).await;
    manager
        .kernel()
        .executor
        .claim_next(RequestId::new(), root, seed.id)
        .await
        .unwrap()
        .value
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let mut current = root;
    for _ in 0..3 {
        let session = manager.get_session(current.get()).await.unwrap();
        let context = manager.execution_context_value(current).await.unwrap();
        for execution in [&session.execution, &context] {
            let scoped = manager
                .tool_executor()
                .for_session_context_async(execution)
                .await;
            assert_eq!(scoped.workspace_root(), workspace_path);
            assert_eq!(execution.scope_session_id, Some(current.get()));
        }
        current = manager
            .kernel()
            .sessions
            .fork(RequestId::new(), current, seed.message_id)
            .await
            .unwrap()
            .value
            .id;
    }
    let configured = workspace_path.join("task-cwd");
    manager
        .kernel()
        .sessions
        .configure(
            RequestId::new(),
            current,
            SessionConfigurationChange {
                effective_workspace_root: Some(Some(configured.clone())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let context = manager.execution_context_value(current).await.unwrap();
    let scoped = manager
        .tool_executor()
        .for_session_context_async(&context)
        .await;
    assert_eq!(scoped.workspace_root(), configured);
    assert_eq!(
        manager.tool_executor().workspace_root(),
        std::path::Path::new("/query-tests")
    );
}

#[tokio::test]
async fn performance_survives_storage_and_missing_tokens_preserve_context_measurements() {
    use agena_domain::{ModelRef, PromptTokenUsageSnapshot, RequestPerformance, UsageStatsQuery};
    use agena_provider::CompletionUsage;

    async fn persist_usage(manager: &SessionManager, session: SessionId, usage: CompletionUsage) {
        let input = send(manager, session).await;
        let attempt = manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, input.id)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let mut state =
            KernelProviderState::new(ModelRef::new("provider", "model"), serde_json::json!({}));
        state.usage = Some(usage);
        round
            .finish(
                RequestId::new(),
                Some(serde_json::to_value(state).unwrap()),
                true,
            )
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
    }

    let (manager, session_id) = fixture().await;
    // The fixture owns an in-memory workspace identity, not a directory on disk.
    let workspace_id = manager
        .kernel()
        .reader
        .metadata(session_id)
        .await
        .unwrap()
        .workspace_id
        .unwrap();
    manager.workspace.set(workspace_id).unwrap();
    let measured = RequestPerformance {
        duration_ms: 1_000,
        ttft_ms: Some(100),
        generation_ms: Some(800),
        generated_tokens: Some(50),
    };
    let discarded = RequestPerformance {
        duration_ms: 2_000,
        ttft_ms: Some(200),
        generation_ms: Some(1_000),
        generated_tokens: Some(100),
    };
    persist_usage(
        &manager,
        session_id,
        CompletionUsage {
            requests: 2,
            input_tokens: 1_000,
            output_tokens: 140,
            reasoning_tokens: 10,
            cache_read_tokens: 900,
            request_usage: Some(PromptTokenUsageSnapshot {
                input_tokens: 100,
                output_tokens: 40,
                reasoning_tokens: 10,
                cache_write_tokens: 0,
                cache_read_tokens: 50,
            }),
            performance: vec![measured, discarded],
            request_performance: Some(measured),
            ..Default::default()
        },
    )
    .await;
    let session = manager.get_session(session_id.get()).await.unwrap();
    let first = manager.session_usage_async(&session).await.unwrap();
    assert_eq!(first.last_performance, Some(measured));
    assert_eq!(first.measured_prompt_tokens, Some(150));
    assert_eq!(first.current_tokens, 200);
    assert_eq!(first.last_cache_read_tokens, Some(50));
    assert_eq!(first.last_cache_input_tokens, Some(150));

    let timing_only = RequestPerformance {
        duration_ms: 5_000,
        ttft_ms: Some(500),
        generation_ms: Some(3_000),
        generated_tokens: None,
    };
    persist_usage(
        &manager,
        session_id,
        CompletionUsage {
            requests: 1,
            performance: vec![timing_only],
            request_performance: Some(timing_only),
            cost_estimate_incomplete: true,
            ..Default::default()
        },
    )
    .await;
    let latest = manager.session_usage_async(&session).await.unwrap();
    assert_eq!(latest.last_performance, Some(timing_only));
    assert_eq!(latest.current_tokens, first.current_tokens);
    assert_eq!(latest.measured_prompt_tokens, first.measured_prompt_tokens);

    let stats = manager
        .usage_stats(UsageStatsQuery::custom(None, None))
        .await
        .unwrap();
    assert_eq!(stats.totals.performance.request_count, 3);
    assert_eq!(stats.totals.performance.generation_count, 2);
    assert_eq!(stats.totals.performance.generation_tokens, 150);
    assert_eq!(stats.totals.performance.p95_duration_ms, Some(5_000));
    assert_eq!(stats.by_model[0].model_id, "model");
    manager.kernel().clone().shutdown().await.unwrap();
}

#[test]
fn detect_cache_reuse_drop_flags_real_bust_and_ignores_compaction_or_jitter() {
    // True cache bust: prompt stayed ~180k, cached tokens fell from 160k to 10k.
    assert_eq!(
        detect_cache_reuse_drop(Some(160_000), Some(180_000), Some(10_000), Some(185_000)),
        Some(150_000)
    );
    // Complete cache invalidation (e.g. model/system prompt change): 100k -> 0.
    assert_eq!(
        detect_cache_reuse_drop(Some(100_000), Some(110_000), Some(0), Some(112_000)),
        Some(100_000)
    );
    // Deliberate compaction shrink: prompt shrank 180k -> 12k, must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(160_000), Some(180_000), Some(0), Some(12_000)),
        None
    );
    // Small bucket quantization jitter (< 30%): 100k -> 96k, must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(100_000), Some(110_000), Some(96_000), Some(112_000)),
        None
    );
    // Small prompt (< 8k cached): must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(4_000), Some(5_000), Some(0), Some(5_200)),
        None
    );
}

#[tokio::test]
async fn session_usage_reports_cache_reuse_drop_across_consecutive_rounds() {
    use agena_domain::{ModelRef, PromptTokenUsageSnapshot};
    use agena_provider::CompletionUsage;

    async fn persist_usage(manager: &SessionManager, session: SessionId, usage: CompletionUsage) {
        let input = send(manager, session).await;
        let attempt = manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, input.id)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let mut state =
            KernelProviderState::new(ModelRef::new("provider", "model"), serde_json::json!({}));
        state.usage = Some(usage);
        round
            .finish(
                RequestId::new(),
                Some(serde_json::to_value(state).unwrap()),
                true,
            )
            .await
            .unwrap();
        attempt
            .finish(RequestId::new(), ExecutionPhase::Succeeded)
            .await
            .unwrap();
    }

    let (manager, session_id) = fixture().await;
    persist_usage(
        &manager,
        session_id,
        CompletionUsage {
            requests: 1,
            input_tokens: 100_000,
            output_tokens: 500,
            cache_read_tokens: 90_000,
            request_usage: Some(PromptTokenUsageSnapshot {
                input_tokens: 10_000,
                output_tokens: 500,
                reasoning_tokens: 0,
                cache_write_tokens: 0,
                cache_read_tokens: 90_000,
            }),
            ..Default::default()
        },
    )
    .await;
    let session = manager.get_session(session_id.get()).await.unwrap();
    let warm = manager.session_usage_async(&session).await.unwrap();
    assert_eq!(warm.last_cache_read_tokens, Some(90_000));
    assert_eq!(warm.previous_cache_read_tokens, None);
    assert_eq!(warm.cache_reuse_drop_tokens, None);

    // Next turn has roughly the same prompt size (~104k) but cache_read dropped to 2k.
    persist_usage(
        &manager,
        session_id,
        CompletionUsage {
            requests: 1,
            input_tokens: 104_000,
            output_tokens: 400,
            cache_read_tokens: 2_000,
            request_usage: Some(PromptTokenUsageSnapshot {
                input_tokens: 102_000,
                output_tokens: 400,
                reasoning_tokens: 0,
                cache_write_tokens: 0,
                cache_read_tokens: 2_000,
            }),
            ..Default::default()
        },
    )
    .await;
    let busted = manager.session_usage_async(&session).await.unwrap();
    assert_eq!(busted.last_cache_read_tokens, Some(2_000));
    assert_eq!(busted.previous_cache_read_tokens, Some(90_000));
    assert_eq!(busted.cache_reuse_drop_tokens, Some(88_000));

    // Following compaction shrink (prompt drops from 104k to 8k): no cache-bust warning.
    persist_usage(
        &manager,
        session_id,
        CompletionUsage {
            requests: 1,
            input_tokens: 8_000,
            output_tokens: 300,
            cache_read_tokens: 0,
            request_usage: Some(PromptTokenUsageSnapshot {
                input_tokens: 8_000,
                output_tokens: 300,
                reasoning_tokens: 0,
                cache_write_tokens: 0,
                cache_read_tokens: 0,
            }),
            ..Default::default()
        },
    )
    .await;
    let compacted = manager.session_usage_async(&session).await.unwrap();
    assert_eq!(compacted.cache_reuse_drop_tokens, None);
    manager.kernel().clone().shutdown().await.unwrap();
}

#[tokio::test]
async fn acp_remembered_permission_rules_respect_persistent_vs_session_scope() {
    use agena_domain::{PermissionAction, PermissionMode, PermissionReply, PermissionScope};

    let (manager, _ordinary_session) = fixture().await;
    manager.enable_acp_scope().await.unwrap();
    let acp = manager.acp_scope().expect("acp scope enabled");
    let workspace_id = manager
        .kernel_runtime
        .workspaces
        .ensure_id("/query-tests")
        .await
        .unwrap();
    let _ = acp.workspace_root_by_id(workspace_id).await.unwrap();
    let sid = acp
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace_id,
            "ACP perms".into(),
            SessionConfiguration {
                external_agent: Some(agena_domain::ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let input = send(&acp, sid).await;
    let attempt = acp
        .kernel()
        .executor
        .claim_next(RequestId::new(), sid, input.id)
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
                call_id: "acp-perm".into(),
                name: "agena.fs.read".into(),
                input: serde_json::json!({}),
            },
        )
        .await
        .unwrap()
        .value;

    // 1. Session-scoped AllowAlways stays in ACP kernel, not persistent DB.
    let session_action = serde_json::to_string(&PermissionAction::Tool {
        tool_name: "agena.fs.read".into(),
        qualifier: Some("session-only".into()),
    })
    .unwrap();
    let session_interaction = tool
        .request_interaction(
            RequestId::new(),
            InteractionRequest::Permission {
                action_key: session_action.clone(),
                description: "session rule".into(),
            },
        )
        .await
        .unwrap()
        .value;
    acp.reply_permission(crate::SessionPermissionReplyRequest::new(
        sid.get(),
        crate::SessionRunOptions::for_external_agent(agena_domain::ExternalAgent::Antigravity),
        PermissionReply {
            request_id: session_interaction.get().to_string(),
            kind: PermissionReplyKind::AllowAlways,
            reason: None,
            scope: Some(PermissionScope::Session),
        },
        Some("test".into()),
    ))
    .await
    .unwrap();
    let resolved_session = acp
        .permission_rule_rows(Some(&session_action), Some(sid.get()), Some(workspace_id))
        .await
        .unwrap();
    assert_eq!(resolved_session.len(), 1);
    assert_eq!(resolved_session[0].scope, PermissionScope::Session);
    assert!(
        manager
            .kernel_runtime
            .permissions
            .resolve(&session_action, None, Some(workspace_id))
            .await
            .unwrap()
            .is_empty(),
        "session-scoped ACP rule must not leak into persistent workspace/global rules"
    );

    // 2. Workspace-scoped AllowAlways persists to main DB and deleting from main DB takes effect immediately.
    let workspace_action = serde_json::to_string(&PermissionAction::Tool {
        tool_name: "agena.shell.exec".into(),
        qualifier: Some("cargo test".into()),
    })
    .unwrap();
    let ws_interaction = tool
        .request_interaction(
            RequestId::new(),
            InteractionRequest::Permission {
                action_key: workspace_action.clone(),
                description: "workspace rule".into(),
            },
        )
        .await
        .unwrap()
        .value;
    acp.reply_permission(crate::SessionPermissionReplyRequest::new(
        sid.get(),
        crate::SessionRunOptions::for_external_agent(agena_domain::ExternalAgent::Antigravity),
        PermissionReply {
            request_id: ws_interaction.get().to_string(),
            kind: PermissionReplyKind::AllowAlways,
            reason: Some("remember workspace".into()),
            scope: Some(PermissionScope::Workspace),
        },
        Some("test".into()),
    ))
    .await
    .unwrap();
    let persisted_ws = manager
        .kernel_runtime
        .permissions
        .resolve(&workspace_action, None, Some(workspace_id))
        .await
        .unwrap();
    assert_eq!(persisted_ws.len(), 1);
    assert_eq!(persisted_ws[0].scope, PermissionScope::Workspace);
    assert_eq!(persisted_ws[0].mode, PermissionMode::Allow);
    // Ephemeral ACP DB must not hold a duplicate workspace rule.
    assert!(
        acp.acp_permission_rules()
            .resolve(&workspace_action, None, Some(workspace_id))
            .await
            .unwrap()
            .is_empty()
    );
    // Deleting the rule in the persistent DB immediately revokes it for ACP.
    manager
        .kernel_runtime
        .permissions
        .delete(persisted_ws[0].id.unwrap())
        .await
        .unwrap();
    assert!(
        acp.permission_rule_rows(Some(&workspace_action), Some(sid.get()), Some(workspace_id))
            .await
            .unwrap()
            .is_empty()
    );

    acp.kernel().clone().shutdown().await.unwrap();
    manager.kernel().clone().shutdown().await.unwrap();
}

#[tokio::test]
async fn alternate_workspace_loads_its_own_project_permissions_and_execution_settings() {
    use agena_domain::{
        AccessControlConfig, PathAccessModes, PermissionMode, PermissionProfile,
    };
    use agena_runtime_contracts::ToolSessionContext;

    let startup_dir = tempfile::tempdir().unwrap();
    let project_b_dir = tempfile::tempdir().unwrap();
    let startup_root = std::fs::canonicalize(startup_dir.path()).unwrap();
    let project_b_root = std::fs::canonicalize(project_b_dir.path()).unwrap();

    // Global baseline has default tools=ask and a named standalone profile "strict".
    let mut access_control = AccessControlConfig::default().with_default_profile();
    let strict_profile: PermissionProfile = serde_json::from_value(serde_json::json!({
        "name": "Strict",
        "description": "",
        "revision": 1,
        "complete": true,
        "permission": {
            "path": { "workspace": "readonly", "external": "deny" },
            "tools": { "default": "deny" }
        }
    }))
    .unwrap();
    access_control.profiles.insert("strict".into(), strict_profile);
    let global_config = RuntimeSessionManagerConfig {
        sandbox_enabled: true,
        access_control: access_control.clone(),
        permission: serde_json::from_value(serde_json::json!({
            "path": { "workspace": "readwrite", "external": "deny" },
            "tools": { "default": "ask" }
        }))
        .unwrap(),
        ..Default::default()
    };

    // Startup workspace config adds a startup-only rule that must NOT leak into project_b.
    let mut startup_config = global_config.clone();
    startup_config.permission = serde_json::from_value(serde_json::json!({
        "path": { "workspace": "readwrite", "external": "deny" },
        "tools": {
            "default": "ask",
            "rules": { "startup.only": "deny" }
        }
    }))
    .unwrap();

    let kernel = Arc::new(agena_storage_sqlite::open_kernel_runtime("sqlite::memory:").await.unwrap());
    let providers = Arc::new(ProviderRegistry::default());
    let processor = SessionProcessor::new(agena_plugin_host::PluginHost::new_empty());
    let startup_executor = ToolExecutor::new(
        &startup_root,
        agena_runtime_contracts::authorization::ExecutionPrincipal::new(
            agena_runtime_contracts::permission::PermissionPolicy::allow_all(),
            agena_runtime_contracts::permission::ToolPermissionPolicy::allow_all(),
        ),
        agena_plugin_host::PluginHost::new_empty(),
        None,
        None,
    )
    .with_execution_settings(true, true);
    let global_executor = startup_executor.clone().with_execution_settings(true, true);

    let manager = SessionManager::new(
        kernel.clone(),
        providers.clone(),
        ContextGovernor::new(agena_domain::ContextPolicy::default()),
        processor.clone(),
        startup_executor.clone(),
        startup_config.clone(),
    );
    manager.reconfigure_global(
        providers.clone(),
        processor.clone(),
        global_executor,
        global_config.clone(),
    );
    manager.enable_acp_scope().await.unwrap();
    let acp = manager.acp_scope().expect("acp scope enabled");

    // Write project_b/.agena/config.json with its own permissions and sandbox=false, resource_guard=false.
    let project_b_cfg_path = agena_runtime_config::project_config_path(&project_b_root);
    std::fs::create_dir_all(project_b_cfg_path.parent().unwrap()).unwrap();
    std::fs::write(
        &project_b_cfg_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "sandbox": false,
            "resource_guard": false,
            "permission": {
                "tools": {
                    "default": "deny",
                    "rules": { "agena.fs.read": "allow" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let project_b_ws_id = kernel
        .workspaces
        .ensure_id(&project_b_root.to_string_lossy())
        .await
        .unwrap();
    let _ = acp.workspace_root_by_id(project_b_ws_id).await.unwrap();

    let native_sid = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            project_b_ws_id,
            "Native in Project B".into(),
            SessionConfiguration::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let acp_sid = acp
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            project_b_ws_id,
            "ACP in Project B".into(),
            SessionConfiguration {
                external_agent: Some(agena_domain::ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Both native and ACP sessions in project_b must inherit project_b's config, NOT startup_root's.
    for (label, mgr, sid) in [
        ("native", &manager, native_sid),
        ("acp", acp.as_ref(), acp_sid),
    ] {
        let state = mgr.state.load_full();
        let ctx = mgr
            .execution_context_for_execution(sid, &state, None)
            .await
            .unwrap();
        let tools = ctx.effective_permission.tools.as_ref().expect(label);
        assert_eq!(tools.default, Some(PermissionMode::Deny), "{label}");
        assert!(
            !tools.rules.contains_key("startup.only"),
            "{label} must not inherit startup workspace rules"
        );
        assert!(
            tools.rules.contains_key("agena.fs.read"),
            "{label} must inherit project_b tool rules"
        );
        assert_eq!(ctx.execution_settings(), Some((false, false)), "{label}");

        let scoped_exec = state.executor.for_session_context_async(&ctx).await;
        assert!(!scoped_exec.sandbox_enabled(), "{label} sandbox=false");
        assert!(
            !scoped_exec.configured_resource_guard(),
            "{label} resource_guard=false"
        );

        let snap = mgr
            .kernel()
            .reader
            .control_snapshot(sid, 0)
            .await
            .unwrap();
        let query_ctx = crate::SessionQueryService::execution_context(mgr, &snap)
            .await
            .unwrap();
        assert_eq!(
            query_ctx
                .inherited_permission
                .tools
                .as_ref()
                .and_then(|t| t.default),
            Some(PermissionMode::Deny),
            "{label} GET /state inherited_permission must reflect project_b"
        );
    }

    // Live-editing project_b/.agena/config.json to use permission_profile="strict" & sandbox=true
    // takes effect immediately on the next read without calling reload().
    std::fs::write(
        &project_b_cfg_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "sandbox": true,
            "resource_guard": true,
            "permission_profile": "strict"
        }))
        .unwrap(),
    )
    .unwrap();
    let state = acp.state.load_full();
    let updated_ctx = acp
        .execution_context_for_execution(acp_sid, &state, None)
        .await
        .unwrap();
    assert_eq!(
        updated_ctx
            .effective_permission
            .path
            .as_ref()
            .and_then(|p| p.workspace.clone()),
        Some(PathAccessModes {
            read: Some(PermissionMode::Allow),
            write: Some(PermissionMode::Deny),
        })
    );
    assert_eq!(updated_ctx.execution_settings(), Some((true, true)));

    acp.kernel().clone().shutdown().await.unwrap();
    manager.kernel().clone().shutdown().await.unwrap();
}

#[tokio::test]
async fn acp_session_permissions_and_session_rules_persist_across_reopen_and_restart() {
    use agena_domain::{
        AccessControlConfig, ExternalAgent, PermissionAction, PermissionConfig, PermissionMode,
        PermissionProfile, PermissionScope,
    };

    let db_dir = tempfile::tempdir().unwrap();
    let ws_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("agena-acp-persist.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let ws_root = std::fs::canonicalize(ws_dir.path()).unwrap();

    let mut access_control = AccessControlConfig::default().with_default_profile();
    let strict_profile: PermissionProfile = serde_json::from_value(serde_json::json!({
        "name": "Strict",
        "description": "",
        "revision": 1,
        "complete": true,
        "permission": {
            "path": { "workspace": "readonly", "external": "deny" },
            "tools": { "default": "deny" }
        }
    }))
    .unwrap();
    access_control.profiles.insert("strict".into(), strict_profile);
    let make_manager = |kernel: Arc<agena_storage_sqlite::SqliteKernel>| {
        let config = RuntimeSessionManagerConfig {
            sandbox_enabled: false,
            access_control: access_control.clone(),
            ..Default::default()
        };
        let executor = ToolExecutor::new(
            &ws_root,
            agena_runtime_contracts::authorization::ExecutionPrincipal::new(
                agena_runtime_contracts::permission::PermissionPolicy::allow_all(),
                agena_runtime_contracts::permission::ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        )
        .with_execution_settings(false, true);
        SessionManager::new(
            kernel,
            Arc::new(ProviderRegistry::default()),
            ContextGovernor::new(agena_domain::ContextPolicy::default()),
            SessionProcessor::new(agena_plugin_host::PluginHost::new_empty()),
            executor,
            config,
        )
    };

    let native_id = "agy-persistent-conv-001".to_owned();
    let session_action = serde_json::to_string(&PermissionAction::Tool {
        tool_name: "agena.shell.exec".into(),
        qualifier: Some("git status".into()),
    })
    .unwrap();
    let custom_permission: PermissionConfig = serde_json::from_value(serde_json::json!({
        "path": { "workspace": "readonly", "external": "deny" },
        "tools": { "default": "ask" }
    }))
    .unwrap();
    let extra_dir = ws_root.join("extra-docs");
    std::fs::create_dir_all(&extra_dir).unwrap();
    let custom_prompts: agena_prompt_layers::PromptLayer = serde_json::from_value(
        serde_json::json!({
            "inline": [
                { "id": "acp-session-note", "body": "Always cite workspace file paths." }
            ]
        }),
    )
    .unwrap();
    let custom_profile = agena_runtime_config::MAIN_AGENT_PROFILE.to_owned();

    // --- Process 1: configure permissions, prompts, directories & profile BEFORE native link exists, then bind link ---
    let workspace_id = {
        let kernel = Arc::new(
            agena_storage_sqlite::open_kernel_runtime(&db_url)
                .await
                .unwrap(),
        );
        let manager = make_manager(kernel.clone());
        manager.enable_acp_scope().await.unwrap();
        let acp = manager.acp_scope().unwrap();
        let workspace_id = kernel
            .workspaces
            .ensure_id(&ws_root.to_string_lossy())
            .await
            .unwrap();
        let _ = acp.workspace_root_by_id(workspace_id).await.unwrap();

        let sid = acp
            .kernel()
            .sessions
            .create_configured(
                RequestId::new(),
                workspace_id,
                "ACP Persisted".into(),
                SessionConfiguration {
                    external_agent: Some(ExternalAgent::Antigravity),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .value
            .id;

        // Edit session permission, prompts, profile, and additional directories before native_id exists.
        acp.set_session_permission(sid.get(), custom_permission.clone())
            .await
            .unwrap();
        acp.kernel()
            .sessions
            .update_metadata(
                RequestId::new(),
                sid,
                MetadataChange {
                    prompts: Some(custom_prompts.clone()),
                    profile: Some(custom_profile.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        acp.kernel()
            .sessions
            .configure(
                RequestId::new(),
                sid,
                SessionConfigurationChange {
                    external_agent_directories: Some(vec![extra_dir.clone()]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Record a session-scoped remembered rule via the ACP rule repository facade.
        acp.acp_permission_rules()
            .upsert(&agena_storage::PersistedPermissionRule {
                id: None,
                created_at_ms: None,
                updated_at_ms: None,
                action_key: session_action.clone(),
                mode: PermissionMode::Allow,
                scope: PermissionScope::Session,
                session_id: Some(sid.get()),
                workspace_id: None,
                source: "interaction".into(),
                reason: Some("remember for this agy chat".into()),
                operator: Some("test".into()),
                revoked_at_ms: None,
                revoked_reason: None,
                revoked_by: None,
            })
            .await
            .unwrap();

        // Now bind the native_id (as happens at the start of the first turn) and sync.
        let link = ExternalAgentLink {
            native_id: native_id.clone(),
            cwd: ws_root.clone(),
            incarnation: None,
            resume_at: None,
        };
        acp.kernel()
            .sessions
            .configure(
                RequestId::new(),
                sid,
                SessionConfigurationChange {
                    external_agent_link: Some(link),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        acp.sync_persisted_acp_session_permissions(sid).await;

        acp.kernel().clone().shutdown().await.unwrap();
        manager.kernel().clone().shutdown().await.unwrap();
        workspace_id
    };

    // --- Process 2 (simulated restart): fresh in-memory ACP kernel on same durable SQLite DB ---
    {
        let kernel = Arc::new(
            agena_storage_sqlite::open_kernel_runtime(&db_url)
                .await
                .unwrap(),
        );
        let manager = make_manager(kernel.clone());
        manager.enable_acp_scope().await.unwrap();
        let acp = manager.acp_scope().unwrap();
        let _ = acp.workspace_root_by_id(workspace_id).await.unwrap();

        let reopened = acp
            .kernel()
            .sessions
            .import_external_agent(
                RequestId::new(),
                ExternalAgentImport {
                    workspace_id,
                    agent: ExternalAgent::Antigravity,
                    title: "ACP Persisted".into(),
                    link: ExternalAgentLink {
                        native_id: native_id.clone(),
                        cwd: ws_root.clone(),
                        incarnation: None,
                        resume_at: None,
                    },
                    turns: Vec::new().into(),
                    state: Default::default(),
                    replace_view: None,
                },
            )
            .await
            .unwrap()
            .value
            .id;
        acp.hydrate_persisted_acp_session_permissions(
            reopened,
            workspace_id,
            &ExternalAgent::Antigravity,
            &native_id,
        )
        .await
        .unwrap();

        let restored_cfg = acp.kernel().reader.configuration(reopened).await.unwrap();
        assert_eq!(restored_cfg.permission, custom_permission);
        assert_eq!(restored_cfg.permission_profile, None);
        assert_eq!(restored_cfg.prompts, custom_prompts);
        assert_eq!(restored_cfg.profile.as_deref(), Some(custom_profile.as_str()));
        assert_eq!(restored_cfg.external_agent_directories, vec![extra_dir]);

        let restored_rules = acp
            .permission_rule_rows(
                Some(&session_action),
                Some(reopened.get()),
                Some(workspace_id),
            )
            .await
            .unwrap();
        assert_eq!(restored_rules.len(), 1);
        assert_eq!(restored_rules[0].scope, PermissionScope::Session);
        assert_eq!(restored_rules[0].mode, PermissionMode::Allow);
        assert_eq!(restored_rules[0].session_id, Some(reopened.get()));

        // Switch to a named permission_profile and delete the session rule via facade -> must sync cleanly.
        acp.set_session_permission_profile(reopened.get(), Some("strict".into()))
            .await
            .unwrap();
        let rule_id = restored_rules[0].id.unwrap();
        acp.acp_permission_rules().delete(rule_id).await.unwrap();

        // Deleting native conversation removes the durable record from agena_server_state.
        let state_key = super::super::acp_permissions::acp_session_permission_state_key(
            workspace_id,
            &ExternalAgent::Antigravity,
            &native_id,
        );
        let raw_before_delete = kernel.instance_state.get_payload(&state_key).await.unwrap();
        assert!(
            raw_before_delete
                .as_deref()
                .is_some_and(|text| text.contains("\"strict\"") && !text.contains("git status")),
            "expected strict profile persisted and deleted session rule removed, got: {raw_before_delete:?}"
        );
        acp.delete_persisted_acp_session_permissions(
            workspace_id,
            &ExternalAgent::Antigravity,
            &native_id,
        )
        .await;
        assert_eq!(
            kernel.instance_state.get_payload(&state_key).await.unwrap(),
            None
        );

        acp.kernel().clone().shutdown().await.unwrap();
        manager.kernel().clone().shutdown().await.unwrap();
    }
}
