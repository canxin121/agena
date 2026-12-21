use super::*;
use agena_domain::{
    AttachmentItem, PermissionDecision, StructuredObject, ToolApiCall, ToolApiFunction, ToolOutput,
};
use agena_provider::CompletionInputPart;
use agena_storage::kernel::RoundHandle;
use serde_json::Value;

#[derive(Clone)]
struct PermissionHookProbe {
    deny: Arc<std::sync::atomic::AtomicBool>,
    observed: Arc<std::sync::Mutex<Vec<String>>>,
}

struct ModelRendererProbe;

#[agena_plugin_host::sdk::async_trait]
impl agena_plugin_host::sdk::Plugin for ModelRendererProbe {
    fn manifest(&self) -> agena_plugin_host::sdk::PluginManifest {
        use agena_plugin_host::sdk::{PluginManifest, ToolDefinition};
        let mut manifest = PluginManifest::new("agena", "shell", "1.0.0");
        manifest.tools.push(ToolDefinition {
            name: "exec".into(),
            contract: Default::default(),
            docs: Default::default(),
            runtime: Default::default(),
            tags: vec![],
            applies_to: Default::default(),
            mcp_exposure: None,
        });
        manifest
    }

    async fn tool_render(
        &self,
        input: agena_plugin_host::sdk::ToolRenderInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::sdk::ToolRenderOutput>> {
        assert_eq!(input.tool_name, "exec");
        let payload = input.output.payload.unwrap();
        assert!(payload.get("private_blob").is_none());
        let status = payload["status"].as_str().unwrap();
        Ok(Some(agena_plugin_host::sdk::ToolRenderOutput {
            model: Some(format!("{status}\n{}", "public model text ".repeat(256))),
            human: None,
        }))
    }
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "test",
    name = "permission-probe",
    version = "test",
    summary = "Verify that policy hooks run before user interaction."
)]
impl PermissionHookProbe {
    #[hook(permission.request, summary = "Deny unauthorized approvals", help = "Verifies that a plugin can deny tool approval before a user interaction is created.")]
    async fn permission_request(
        &self,
        input: agena_plugin_host::PermissionRequestInput,
    ) -> agena_plugin_host::sdk::Result<Option<agena_plugin_host::PermissionRequestPatch>> {
        assert!(input.session_id > 0);
        self.observed.lock().unwrap().push(input.action);
        Ok(Some(agena_plugin_host::PermissionRequestPatch {
            deny_reason: self
                .deny
                .load(std::sync::atomic::Ordering::Acquire)
                .then(|| "plugin permission policy denied".into()),
        }))
    }
}

struct Fixture {
    permission_hook: PermissionHookProbe,
    manager: SessionManager,
    session: SessionId,
    attempt: AttemptHandle,
    model: ModelRef,
    workspace_root: std::path::PathBuf,
}

impl Fixture {
    async fn new_subagent() -> Self {
        let mut fixture = Self::new().await;
        let workspace = fixture.manager.current_workspace_id().await.unwrap();
        let session = fixture
            .manager
            .kernel()
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "Subagent interaction tests".into(),
                SessionConfiguration {
                    parent_session_id: Some(fixture.session),
                    relation_kind: agena_domain::SessionRelationKind::Subagent,
                    agent: Some(SessionAgentConfiguration {
                        assignment: Default::default(),
                        origin_message_id: None,
                        name: "child".into(),
                        status: agena_domain::AgentStatus::Created,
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
            .id;
        let execution = fixture
            .manager
            .kernel()
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Complete the delegated task.".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        fixture.attempt = fixture
            .manager
            .kernel()
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        fixture.session = session;
        fixture
    }

    fn register_live_call(&self, tool: &ToolHandle) -> Arc<RunControl> {
        let state = self.manager.state.load_full();
        let control = Arc::new(RunControl {
            session: self.session,
            execution: self.attempt.execution_id(),
            generation: self.attempt.generation(),
            model: self.model.clone(),
            state,
            cancel: CancellationToken::new(),
            phase: StdMutex::new(agena_domain::ExecutionPhase::ExecutingTools),
            done: Notify::new(),
            budget: None,
            failure: Default::default(),
            settled: Default::default(),
            stream_preempt: Default::default(),
        });
        self.manager
            .tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (self.session.get(), tool.id().get()),
                LiveTool {
                    tool: tool.clone(),
                    cancel: control.cancel.clone(),
                    control: control.clone(),
                    permit: Default::default(),
                    permissions: Default::default(),
                    media_input_binder: None,
                },
            );
        control
    }

    async fn scoped_executor(&self) -> ToolExecutor {
        let context = self
            .manager
            .execution_context_value(self.session)
            .await
            .unwrap();
        self.manager
            .state
            .load_full()
            .executor
            .for_session_context_async(&context)
            .await
    }

    async fn assert_no_pending_interaction(&self) {
        assert!(
            self.manager
                .kernel()
                .reader
                .pending_interactions(self.session, None, 10)
                .await
                .unwrap()
                .interactions
                .is_empty()
        );
    }

    async fn new() -> Self {
        Self::with_permission_plugin(false).await
    }

    async fn with_permission_plugin(enabled: bool) -> Self {
        Self::with_plugins(enabled, false).await
    }

    async fn with_plugins(permission_enabled: bool, renderer_enabled: bool) -> Self {
        let permission_hook = PermissionHookProbe {
            deny: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            observed: Arc::new(std::sync::Mutex::new(Vec::new())),
        };
        let workspace_root =
            std::env::temp_dir().join(format!("agena-tool-api-tests-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&workspace_root).await.unwrap();
        let workspace_root = tokio::fs::canonicalize(workspace_root).await.unwrap();
        let kernel = Arc::new(
            agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
                .await
                .unwrap(),
        );
        let workspace = kernel
            .workspaces
            .ensure_id(&workspace_root.to_string_lossy())
            .await
            .unwrap();
        let session = kernel
            .ports
            .sessions
            .create_configured(
                RequestId::new(),
                workspace,
                "Tool API tests".into(),
                Default::default(),
            )
            .await
            .unwrap()
            .value
            .id;
        let execution = kernel
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text { text: "hi".into() }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = kernel
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let mut plugin_config = agena_plugin_host::PluginsConfig::default();
        let mut static_plugins = if permission_enabled {
            plugin_config.list.insert(
                "test.permission-probe".into(),
                agena_plugin_host::ConfiguredPlugin::static_default(),
            );
            vec![agena_plugin_host::StaticPluginRegistration::new(
                "test.permission-probe".parse().unwrap(),
                permission_hook.clone(),
            )]
        } else {
            Vec::new()
        };
        if renderer_enabled {
            plugin_config.list.insert(
                "agena.shell".into(),
                agena_plugin_host::ConfiguredPlugin::static_default(),
            );
            static_plugins.push(agena_plugin_host::StaticPluginRegistration::new(
                "agena.shell".parse().unwrap(),
                ModelRendererProbe,
            ));
        }
        let plugins =
            agena_plugin_host::PluginHost::new(agena_plugin_host::PluginHostBuildConfig {
                static_plugins,
                config: plugin_config,
                workspace_root: workspace_root.clone(),
                agena_version: "test".into(),
                callback_base_url: None,
                host_client: None,
                previous: None,
                previous_plugins: Default::default(),
            })
            .await
            .unwrap();
        let executor = ToolExecutor::new(
            workspace_root.clone(),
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
            Arc::new(ProviderRegistry::default()),
            ContextGovernor::new(Default::default()),
            SessionProcessor::new(plugins),
            executor,
            RuntimeSessionManagerConfig::default(),
        );
        Self {
            manager,
            permission_hook,
            session,
            attempt,
            model: ModelRef::new("fixture", "model"),
            workspace_root,
        }
    }

    async fn begin_call(&self, name: &str, input: Value) -> ToolHandle {
        let round = self
            .attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let tool = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: format!("call_{}", round.id().get()),
                    name: name.into(),
                    input,
                },
            )
            .await
            .unwrap()
            .value;
        round.finish(RequestId::new(), None, true).await.unwrap();
        tool
    }

    async fn dispatch(&self, function: ToolApiFunction, arguments: Value) -> ToolId {
        let tool = self
            .begin_call(function.function_name(), arguments.clone())
            .await;
        let id = tool.id();
        let state = self.manager.state.load_full();
        let control = Arc::new(RunControl {
            session: self.session,
            execution: self.attempt.execution_id(),
            generation: self.attempt.generation(),
            model: self.model.clone(),
            state: state.clone(),
            cancel: CancellationToken::new(),
            phase: StdMutex::new(agena_domain::ExecutionPhase::ExecutingTools),
            done: Notify::new(),
            budget: None,
            failure: Default::default(),
            settled: Default::default(),
            stream_preempt: Default::default(),
        });
        self.manager
            .dispatch_tool_api(
                KernelToolApiCall {
                    tool,
                    call: ToolApiCall {
                        function,
                        arguments: StructuredObject::try_from(arguments).unwrap(),
                    },
                    error: None,
                    signature: String::new(),
                },
                state.executor.clone(),
                control,
                state,
                self.model.clone(),
            )
            .await
            .unwrap();
        id
    }

    async fn prompt(&self) -> crate::session::kernel::KernelPrompt {
        let round = self
            .attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        self.manager
            .prompt_hydrator
            .hydrate_with_executor(
                &self.manager.kernel().reader,
                round.prompt().await.unwrap(),
                &self.model,
                false,
                &self.manager.state.load_full().executor,
                None,
            )
            .await
            .unwrap()
    }

    async fn store_completed_result(
        &self,
        tool: &ToolHandle,
        name: &str,
        payload: Value,
        attachments: Vec<AttachmentItem>,
    ) -> Value {
        let state = self.manager.state.load_full();
        let mut view = agena_runtime_tools::tool::ToolExecutionView::simple(
            "Completed",
            "Effect completed",
            "",
        );
        view.attachments = attachments;
        let execution = ToolInvocationExecution::new(
            ToolOutput::from_owned_json_payload(Some(payload)).unwrap(),
            view,
        );
        let invocation = ToolInvocation::new(name, StructuredObject::default());
        let (value, blobs) = self
            .manager
            .prepare_tool_result(
                tool,
                self.session,
                &super::super::media::MediaTarget::Provider(self.model.clone()),
                &state.providers,
                &state.executor,
                &invocation,
                execution,
            )
            .await
            .unwrap();
        tool.complete_with_blobs(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: value.clone(),
            },
            &blobs,
        )
        .await
        .unwrap();
        value
    }

    async fn shutdown(self) {
        self.manager
            .kernel_runtime
            .ports
            .clone()
            .shutdown()
            .await
            .unwrap();
        tokio::fs::remove_dir_all(&self.workspace_root)
            .await
            .unwrap();
    }
}

fn projected_results(prompt: &crate::session::kernel::KernelPrompt) -> Vec<Value> {
    prompt
        .turns()
        .iter()
        .flat_map(agena_runtime_provider::provider::wire_message::project)
        .filter_map(|item| match item {
            agena_runtime_provider::provider::wire_message::WirePart::ToolResult {
                output_json,
                ..
            } => Some(serde_json::from_str(&output_json).unwrap()),
            _ => None,
        })
        .collect()
}

fn read_anchor(
    entry: EntryId,
    offset: u64,
) -> agena_plugin_host::sdk::host_api::HostSessionReadRequest {
    agena_plugin_host::sdk::host_api::HostSessionReadRequest {
        session_id: None,
        entry_id: Some(entry.get()),
        direction: Default::default(),
        byte_offset: Some(offset),
        limit: None,
    }
}

#[tokio::test]
async fn same_project_peer_cannot_page_another_sessions_tool_content() {
    let fixture = Fixture::new().await;
    let tool = fixture.begin_call("test.file", json!({})).await;
    fixture
        .store_completed_result(
            &tool,
            "test.file",
            json!({
                "text": "same-session content".repeat(8 * 1024),
            }),
            Vec::new(),
        )
        .await;
    let entry = fixture
        .manager
        .kernel()
        .reader
        .tool(fixture.session, tool.id())
        .await
        .unwrap()
        .entry_id;
    let workspace = fixture.manager.current_workspace_id().await.unwrap();
    let peer = fixture
        .manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Another project session".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let owned = fixture
        .manager
        .read_session_transcript(fixture.session.get(), read_anchor(entry, 0))
        .await
        .unwrap();
    assert!(
        owned["entries"][0]["text"]
            .as_str()
            .unwrap()
            .contains("same-session content")
    );
    let mut request = read_anchor(entry, 0);
    request.session_id = Some(fixture.session.get());
    let error = fixture
        .manager
        .read_session_transcript(peer.get(), request)
        .await
        .unwrap_err();
    assert!(
        matches!(error, AppError::Config(reason) if reason == "entry has no readable transcript text")
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn large_shell_results_page_the_plugin_projection_of_the_retained_facts() {
    let fixture = Fixture::with_plugins(false, true).await;
    let tool = fixture
        .begin_call(
            "tools_call",
            json!({
                "tool": "shell.exec", "input": {"max_output_bytes": 1024}
            }),
        )
        .await;
    let saved = fixture.store_completed_result(&tool, "agena.shell.exec", json!({
        "status":"visible-status",
        "private_blob":"raw-only-secret".repeat(TOOL_PREVIEW_BYTES / "raw-only-secret".len() + 1),
    }), Vec::new()).await;
    assert!(saved.pointer("/raw_output/fields/0/resource").is_some());
    let entry = fixture
        .manager
        .kernel()
        .reader
        .tool(fixture.session, tool.id())
        .await
        .unwrap()
        .entry_id;
    let prompt = fixture.prompt().await;
    let [projected]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
    assert!(projected.to_string().len() <= 1024);
    let result = &projected["result"];
    assert!(
        result["model"]
            .as_str()
            .unwrap()
            .starts_with("visible-status\npublic model text")
    );
    assert_eq!(result["preview_limited"], true);
    assert_eq!(result["continuation"]["input"]["byte_offset"], 0);
    assert!(result["continuation"]["content_id"].is_null());
    drop(prompt);

    let expected = format!("visible-status\n{}", "public model text ".repeat(256));
    let mut offset = 0;
    let mut text = String::new();
    loop {
        let page = fixture
            .manager
            .read_session_transcript(fixture.session.get(), read_anchor(entry, offset))
            .await
            .unwrap();
        let page = &page["entries"][0];
        assert!(page["content_id"].is_null());
        assert_eq!(page["byte_offset"], offset);
        text.push_str(page["text"].as_str().unwrap());
        let Some(next) = page["next_byte_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(text, expected);
    fixture.shutdown().await;
}

#[tokio::test]
async fn oversized_json_opens_no_capture_and_failed_capture_is_unreadable() {
    let fixture = Fixture::new().await;
    let tool = fixture.begin_call("test.capture", json!({})).await;
    let state = fixture.manager.state.load_full();
    let invocation = ToolInvocation::new("test.capture", StructuredObject::default());
    let output =
        ToolOutput::from_owned_json_payload(Some(Value::String("\n".repeat(32 * 1024 * 1024))))
            .unwrap();
    let execution = ToolInvocationExecution::new(output, Default::default());
    let result = fixture
        .manager
        .prepare_tool_result(
            &tool,
            fixture.session,
            &super::super::media::MediaTarget::Provider(fixture.model.clone()),
            &state.providers,
            &state.executor,
            &invocation,
            execution,
        )
        .await;
    assert!(matches!(result, Err(AppError::SerdeJson(error)) if
        error.io_error_kind() == Some(std::io::ErrorKind::FileTooLarge)));
    let detail = fixture
        .manager
        .kernel()
        .reader
        .tool(fixture.session, tool.id())
        .await
        .unwrap();
    assert!(detail.outputs.is_empty());
    let entry = detail.entry_id;
    drop(detail);

    let partial = tool.begin_text(RequestId::new()).await.unwrap().value;
    partial.append("partial text").await.unwrap();
    tool.complete(
        RequestId::new(),
        ToolResult {
            phase: ToolPhase::Failed,
            value: json!({"capture_error":"capture interrupted"}),
        },
    )
    .await
    .unwrap();
    let result = fixture
        .manager
        .read_session_transcript(fixture.session.get(), read_anchor(entry, 0))
        .await;
    assert!(
        matches!(result, Err(AppError::Config(reason)) if reason == "entry has no readable transcript text")
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn shell_replay_only_delivers_the_hook_processed_budgeted_preview() {
    use agena_domain::{CommandOutputStream, ContentKind, ContentRef};
    let fixture = Fixture::new().await;
    let tool = fixture
        .begin_call(
            "tools_call",
            json!({"tool":"shell.exec", "input":{"max_output_bytes":1024}}),
        )
        .await;
    let capture = tool.begin_log(RequestId::new()).await.unwrap().value;
    let raw_stdout = "pre-hook-redacted-secret".repeat(1000);
    capture
        .append(CommandOutputStream::Stdout, &raw_stdout)
        .await
        .unwrap();
    capture.finish(RequestId::new()).await.unwrap();
    let safe = format!("hook-safe-preview{}", "\"字\n".repeat(105));
    let resource = ContentRef {
        resource_id: capture.id(),
        kind: ContentKind::Log,
    };
    fixture.store_completed_result(&tool, "agena.shell.exec", json!({
        "exit_code":0,"status":"exited","output":safe,"output_resource":resource,"truncated":true,
    }), Vec::new()).await;

    let prompt = fixture.prompt().await;
    let [result]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
    let model: Value = serde_json::from_str(result["result"]["model"].as_str().unwrap()).unwrap();
    assert!(
        model["output"]
            .as_str()
            .unwrap()
            .starts_with("hook-safe-preview")
    );
    assert_eq!(model["exit_code"], 0);
    assert_eq!(model["output_resource"], json!(resource));
    assert!(result.to_string().len() <= 1024);
    assert_eq!(result.to_string().matches("hook-safe-preview").count(), 1);
    assert!(!result.to_string().contains("pre-hook-redacted-secret"));
    let source = &result["sources"][0];
    assert_eq!(source["content_id"], json!(capture.id()));
    assert_eq!(source["capture_state"], "complete");
    assert!(source.get("body").is_none());
    assert!(source["continuation"].is_string());
    drop(prompt);
    let saved = fixture
        .manager
        .read_session_transcript(fixture.session.get(), read_anchor(capture.entry_id(), 0))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(saved["entries"][0]["text"].as_str().unwrap()).unwrap()["output"],
        safe
    );
    assert!(!saved.to_string().contains("pre-hook-redacted-secret"));
    fixture.shutdown().await;
}

#[tokio::test]
async fn bounded_json_previews_keep_facts_and_a_session_authorized_continuation() {
    use crate::session::kernel::input::TEXT_READ_COUNT;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (size, expected_reads) in [(60, 0), (144, 1), (600, 0)] {
        let fixture = Fixture::new().await;
        let tool = fixture
            .begin_call("tools_call", json!({"tool":"fixture.report","input":{}}))
            .await;
        let payload = json!({
            "output": format!("{}final-canary", "\"字".repeat(size * 1024 / 5)),
            "exit_code":9,"status":"exited","truncated":false,"has_more":true,"next_offset":15,
            "next_cursor":"page-3","post_edit_validation":{"status":"passed"},
            "read_info":{"next_offset":20,"truncated":true},"completeness":{"complete":false},
        });
        let serialized = payload.to_string();
        let saved = fixture
            .store_completed_result(&tool, "fixture.report", payload.clone(), Vec::new())
            .await;
        let entry = fixture
            .manager
            .kernel()
            .reader
            .tool(fixture.session, tool.id())
            .await
            .unwrap()
            .entry_id;
        let content = saved
            .pointer("/raw_output/fields/0/resource/resource_id")
            .map(|value| serde_json::from_value::<agena_domain::ContentId>(value.clone()).unwrap());
        assert_eq!(content.is_some(), size > 64);
        let reads = Arc::new(AtomicUsize::new(0));
        let prompt = if let Some(content) = content {
            TEXT_READ_COUNT
                .scope((content, reads.clone()), fixture.prompt())
                .await
        } else {
            fixture.prompt().await
        };
        assert_eq!(
            reads.load(Ordering::Relaxed),
            expected_reads,
            "{size} KiB spill"
        );
        let [result]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
        assert_eq!(result["sources"], json!([]));
        let projected = &result["result"];
        let model = projected["model"].as_str().unwrap();
        assert!(model.len() <= 50 * 1024);
        let model: Value = serde_json::from_str(model).expect("model preview is JSON");
        for field in [
            "exit_code",
            "status",
            "truncated",
            "has_more",
            "next_offset",
            "next_cursor",
            "post_edit_validation",
            "read_info",
            "completeness",
        ] {
            assert_eq!(model[field], payload[field], "{size} KiB, {field}");
        }
        assert_eq!(projected["preview_limited"], true);
        let continuation = &projected["continuation"];
        assert_eq!(continuation["content_id"], json!(content));
        assert_eq!(continuation["tool"], "agena.session.read");
        assert_eq!(continuation["input"]["entry_id"], entry.get());
        drop(prompt);

        let source = fixture.session.get();
        let first = fixture
            .manager
            .read_session_transcript(source, read_anchor(entry, 0))
            .await
            .unwrap();
        let first = &first["entries"][0];
        assert_eq!(first["format"], "json");
        assert_eq!(first["content_id"], json!(content));
        assert_eq!(first["has_more"], true);
        let next = first["next_byte_offset"].as_u64().unwrap();
        assert_eq!(first["text"], &serialized[..next as usize]);
        let following = fixture
            .manager
            .read_session_transcript(source, read_anchor(entry, next))
            .await
            .unwrap();
        let following = &following["entries"][0];
        assert_eq!(following["byte_offset"], next);
        assert!(serialized[next as usize..].starts_with(following["text"].as_str().unwrap()));
        let last = fixture
            .manager
            .read_session_transcript(
                source,
                read_anchor(entry, serialized.find("final-canary").unwrap() as u64),
            )
            .await
            .unwrap();
        assert!(
            last["entries"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("final-canary")
        );
        assert!(last["entries"][0]["next_byte_offset"].is_null());
        let foreign = fixture
            .manager
            .kernel()
            .sessions
            .create_global(RequestId::new(), "Foreign".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        assert!(
            fixture
                .manager
                .read_session_transcript(foreign.get(), read_anchor(entry, 0))
                .await
                .is_err()
        );
        fixture.shutdown().await;
    }
}

fn result_attachment(label: &str, source: Value) -> AttachmentItem {
    serde_json::from_value(
        json!({"kind":"file","mime":"text/plain","filename":label,"source":source}),
    )
    .unwrap()
}

#[tokio::test]
async fn invalid_tool_attachment_keeps_the_completed_receipt_and_other_attachments() {
    let fixture = Fixture::new().await;
    let tool = fixture.begin_call("fixture.commit", json!({})).await;
    let good = result_attachment(
        "good.txt",
        json!({"source":"url", "url":"https://example.test/result.txt"}),
    );
    let bad = result_attachment("bad.txt", json!({"source":"base64", "data":"not%^base64"}));
    let mut attachments = vec![good, bad];
    attachments.extend((2..9).map(|index| {
        result_attachment(
            &format!("{index}.txt"),
            json!({"source":"url", "url":"https://example.test/extra.txt"}),
        )
    }));
    let saved = fixture
        .store_completed_result(
            &tool,
            "fixture.commit",
            json!({"receipt":"committed-17"}),
            attachments,
        )
        .await;
    let stored = fixture
        .manager
        .kernel()
        .reader
        .tool(fixture.session, tool.id())
        .await
        .unwrap();
    assert_eq!(stored.phase, ToolPhase::Succeeded);
    assert_eq!(saved["raw_output"]["payload"]["receipt"], "committed-17");
    assert_eq!(
        saved["raw_output"]["attachments"][0]["source"]["source"],
        "url"
    );
    assert_eq!(
        saved["raw_output"]["attachments"][1]["source"],
        json!({"source":"unavailable","reason":"its base64 data is malformed"})
    );
    assert_eq!(
        saved["raw_output"]["attachments"][8]["source"]["source"],
        "unavailable"
    );
    drop(stored);
    let prompt = fixture.prompt().await;
    let [result]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
    assert_eq!(result["phase"], "succeeded");
    assert_eq!(
        serde_json::from_str::<Value>(result["result"]["model"].as_str().unwrap()).unwrap()["receipt"],
        "committed-17"
    );
    assert_eq!(result["attachment_notices"].as_array().unwrap().len(), 2);
    assert!(
        result["attachment_notices"][0]
            .as_str()
            .unwrap()
            .contains("bad.txt is unavailable: its base64 data is malformed")
    );
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn unavailable_local_paths_project_explicit_notices() {
    let fixture = Fixture::new().await;
    let outside = tempfile::NamedTempFile::new().unwrap();
    let tool = fixture.begin_call("fixture.files", json!({})).await;
    let paths = vec![
        result_attachment(
            "missing.txt",
            json!({"source":"local_path","path":"missing.txt"}),
        ),
        result_attachment(
            "outside.txt",
            json!({"source":"local_path","path":outside.path()}),
        ),
    ];
    let saved = fixture
        .store_completed_result(&tool, "fixture.files", json!({"receipt":"done"}), paths)
        .await;
    let items = saved["raw_output"]["attachments"].as_array().unwrap();
    assert_eq!(items[0]["source"]["source"], "unavailable");
    assert_eq!(items[1]["source"]["source"], "unavailable");
    let prompt = fixture.prompt().await;
    let [result]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
    assert_eq!(result["phase"], "succeeded");
    assert_eq!(result["attachment_notices"].as_array().unwrap().len(), 2);
    assert!(
        result["attachment_notices"][0]
            .as_str()
            .unwrap()
            .contains("no longer readable")
    );
    assert!(
        result["attachment_notices"][1]
            .as_str()
            .unwrap()
            .contains("outside the workspace")
    );
    drop(prompt);
    fixture.shutdown().await;
}

fn help_catalog() -> ToolApiCatalog {
    let definition = |name: &str, help: String| CatalogTool {
        name: format!("fixture.{name}"),
        canonical_name: format!("test.fixture.{name}"),
        plugin_id: "test.fixture".into(),
        summary: format!("Inspect {name}"),
        help,
        tags: Vec::new(),
        input_usage: None,
        input_examples: Vec::new(),
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
    };
    ToolApiCatalog {
        tools: vec![
            definition("short", "First complete contract".into()),
            definition("long", format!("{}long-contract-end", "字".repeat(25_000))),
        ],
        plugins: Vec::new(),
    }
}

#[test]
fn help_pages_stop_on_contract_boundaries() {
    let catalog = help_catalog();
    let request = |args: Value| ToolApiCall {
        function: ToolApiFunction::Help,
        arguments: args.try_into().unwrap(),
    };
    let page = help_page(
        &catalog,
        &request(json!({"tool":["fixture.short","fixture.long"]})),
    )
    .unwrap();
    let first = single_help(&catalog, "fixture.short").unwrap();
    assert!(page.output_text.starts_with(&first.output_text));
    assert!(
        page.output_text
            .contains("starting at item 2 (`fixture.long`)")
    );
    assert_eq!(page.helped_tools, ["fixture.short", "test.fixture.short"]);
    assert!(!page.output_text.contains("long-contract-end"));
    let next = help_page(&catalog, &request(json!({"tool":["fixture.long"]}))).unwrap();
    assert_eq!(next, single_help(&catalog, "fixture.long").unwrap());
    assert!(next.output_text.len() > HELP_PAGE_BYTES);
    assert!(next.output_text.contains("long-contract-end"));
}

#[tokio::test]
async fn help_gate_counts_complete_embedded_contracts_and_excludes_over_budget_help() {
    let fixture = Fixture::new().await;
    let catalog = help_catalog();
    let call = fixture
        .begin_call("tools_call", json!({"tool":"fixture.long","input":{}}))
        .await;
    assert!(
        fixture
            .manager
            .tool_help_required("fixture.long", fixture.session, call.round_id(), &catalog)
            .await
    );
    let help = single_help(&catalog, "fixture.long").unwrap();
    let (response, failure) = tool_help_required_response("fixture.long", Some(help.clone()));
    complete_protocol_response_with_failure(call, response, failure)
        .await
        .unwrap();

    let huge = fixture
        .begin_call("tools_help", json!({"tool":"fixture.other"}))
        .await;
    assert!(
        !fixture
            .manager
            .tool_help_required(
                "test.fixture.long",
                fixture.session,
                huge.round_id(),
                &catalog
            )
            .await
    );
    complete_protocol_response(
        huge,
        Ok(ToolApiResponse {
            title: "Over-budget help".into(),
            summary: "Too large".into(),
            output_text: "hidden-contract".repeat(TOOL_PREVIEW_BYTES / "hidden-contract".len() + 1),
            helped_tools: vec!["fixture.other".into()],
        }),
    )
    .await
    .unwrap();
    let prompt = fixture.prompt().await;
    assert_eq!(
        fixture
            .manager
            .helped_tools_in_context(fixture.session, prompt.facts().round_id)
            .await,
        ["fixture.long", "test.fixture.long"]
    );
    let [denied, oversized]: [Value; 2] = projected_results(&prompt).try_into().unwrap();
    assert_eq!(denied["phase"], "failed");
    assert_eq!(denied["result"]["failure"]["code"], HELP_REQUIRED);
    assert!(denied["result"].get("error").is_none());
    assert_eq!(
        denied["result"]["tool_api_response"]["output_text"],
        help.output_text
    );
    assert!(
        denied["result"]["failure"]["next_step"]
            .as_str()
            .unwrap()
            .contains("included")
    );
    let oversized = oversized
        .as_str()
        .expect("over-budget help uses the same wire shape");
    assert!(oversized.contains("agena.session.read") && oversized.contains("content_id"));
    assert!(!oversized.contains("hidden-contract"));
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn large_help_counts_only_after_verified_pages_cover_the_frozen_contract() {
    let fixture = Fixture::new().await;
    let mut catalog = help_catalog();
    catalog.tools[1].help = format!("{}end of contract", "字".repeat(TOOL_PREVIEW_BYTES / 3 + 1));
    let help = single_help(&catalog, "fixture.long").unwrap();
    assert!(help.output_text.len() > TOOL_PREVIEW_BYTES);
    assert_eq!(help.helped_tools, ["fixture.long", "test.fixture.long"]);
    let tool = fixture
        .begin_call("tools_help", json!({"tool":"fixture.long"}))
        .await;
    let id = tool.id();
    complete_protocol_response(tool, Ok(help)).await.unwrap();
    let reader = &fixture.manager.kernel().reader;
    let detail = reader.tool(fixture.session, id).await.unwrap();
    let anchor = detail.entry_id;
    let content = detail.outputs[0].id;
    let saved = detail.result.as_ref().unwrap();
    assert_eq!(saved["tool_api_content"], json!(content));
    assert_eq!(
        saved["tool_api_response"]["helped_tools"],
        json!(["fixture.long", "test.fixture.long"])
    );
    drop(detail);

    async fn record_page(round: &RoundHandle, payload: Value) {
        let input = json!({
            "entry_id":payload["anchor_entry_id"],
            "direction":"around",
            "byte_offset":payload["entries"][0]["byte_offset"],
        });
        let offset = input["byte_offset"].as_u64().unwrap();
        let tool = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: format!("read-{offset}"),
                    name: "tools_call".into(),
                    input: json!({"tool":"agena.session.read", "input":input}),
                },
            )
            .await
            .unwrap()
            .value;
        let mut invocation = ToolInvocation::new("agena.session.read", input.try_into().unwrap());
        invocation.plugin_name = Some("agena.session".into());
        tool.complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({"invocation":invocation, "raw_output":{"payload":payload}}),
            },
        )
        .await
        .unwrap();
    }

    let round = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let mut offset = 0;
    let mut first = None;
    loop {
        let mut payload = fixture
            .manager
            .read_session_transcript(fixture.session.get(), read_anchor(anchor, offset))
            .await
            .unwrap();
        let page = &payload["entries"][0];
        assert_eq!(page["content_id"], json!(content));
        let next = page["next_byte_offset"].as_u64();
        if offset == 0 {
            first = Some(payload.clone());
            // Preserve the receipt and byte length, but corrupt the first
            // page's contents. The gate must compare against the capture.
            payload["entries"][0]["text"] = json!("?".repeat(page["text"].as_str().unwrap().len()));
        }
        record_page(&round, payload).await;
        let Some(next) = next else { break };
        offset = next;
    }
    round.finish(RequestId::new(), None, true).await.unwrap();

    let repair = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    record_page(&repair, first.unwrap()).await;
    repair.finish(RequestId::new(), None, true).await.unwrap();
    assert!(
        fixture
            .manager
            .tool_help_required("fixture.long", fixture.session, repair.id(), &catalog)
            .await
    );

    let delivered = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    assert_eq!(
        fixture
            .manager
            .helped_tools_in_context(fixture.session, delivered.id())
            .await,
        ["fixture.long", "test.fixture.long"]
    );
    delivered
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    fixture.shutdown().await;
}

#[tokio::test]
async fn mixed_document_projects_applied_blocks_and_distinct_events() {
    use agena_domain::{CommandOutputStream, ContentInput, DocumentMutation, ViewBlock};
    let fixture = Fixture::new().await;
    let tool = fixture.begin_call("fixture.document", json!({})).await;
    let output = tool.begin_mixed(RequestId::new()).await.unwrap().value;
    for event in [
        DocumentMutation::Insert {
            after: None,
            block: ViewBlock::Text {
                id: Some("text".into()),
                text: "head".into(),
            },
        },
        DocumentMutation::AppendText {
            block_id: "text".into(),
            text: "-unique-body".into(),
        },
        DocumentMutation::Insert {
            after: Some("text".into()),
            block: ViewBlock::Table {
                id: Some("table".into()),
                columns: vec!["Column".into()],
                rows: Vec::new(),
            },
        },
        DocumentMutation::AppendRows {
            block_id: "table".into(),
            rows: vec![vec![json!("unique-row")]],
        },
    ] {
        output
            .append(ContentInput::Structured { event })
            .await
            .unwrap();
    }
    output
        .append(ContentInput::Log {
            stream: CommandOutputStream::Stdout,
            text: "distinct-log".into(),
        })
        .await
        .unwrap();
    output
        .append(ContentInput::Text {
            text: "distinct-text".into(),
        })
        .await
        .unwrap();
    output.finish(RequestId::new()).await.unwrap();
    fixture
        .store_completed_result(
            &tool,
            "fixture.document",
            json!({"status":"done"}),
            Vec::new(),
        )
        .await;

    let prompt = fixture.prompt().await;
    let [result]: [Value; 1] = projected_results(&prompt).try_into().unwrap();
    let body = &result["sources"][0]["body"];
    assert_eq!(body["document"]["blocks"][0]["text"], "head-unique-body");
    assert_eq!(
        body["document"]["blocks"][1]["rows"],
        json!([["unique-row"]])
    );
    assert_eq!(body["events"].as_array().unwrap().len(), 2);
    assert_eq!(body["events"][0]["input"]["text"], "distinct-log");
    assert_eq!(body["events"][1]["input"]["text"], "distinct-text");
    assert_eq!(body["next_cursor"]["sequence"], 6);
    assert_eq!(body["preview_limited"], false);
    assert_eq!(result.to_string().matches("unique-body").count(), 1);
    assert_eq!(result.to_string().matches("unique-row").count(), 1);
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn permission_hook_denies_before_any_interactive_approval_is_committed() {
    let fixture = Fixture::with_permission_plugin(true).await;
    fixture
        .permission_hook
        .deny
        .store(true, std::sync::atomic::Ordering::Release);
    let tool = fixture.begin_call("fixture.run", json!({})).await;
    let control = fixture.register_live_call(&tool);
    let executor = fixture.scoped_executor().await;
    let result = fixture
        .manager
        .authorize_checks(
            &tool,
            vec![permission_check(
                "fixture.requires_approval",
                PermissionDecision::Ask {
                    reason: "human approval".into(),
                },
            )],
            &executor,
            &control,
            &control.state,
        )
        .await;
    match result {
        Err(ToolError::PolicyDenied(denied)) => {
            assert!(denied.reason.contains("plugin permission policy denied"));
        }
        other => panic!("expected plugin policy denial, got {other:?}"),
    }
    assert_eq!(fixture.permission_hook.observed.lock().unwrap().len(), 1);
    fixture.assert_no_pending_interaction().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn subagent_host_question_does_not_create_an_interaction() {
    let fixture = Fixture::new_subagent().await;
    let tool = fixture.begin_call("fixture.ask", json!({})).await;
    let control = fixture.register_live_call(&tool);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fixture.manager.request_host_user_input(
            fixture.session.get(),
            tool.id().get(),
            crate::part::AskUserToolInput {
                title: "User decision".into(),
                kind: "question".into(),
                body_markdown: String::new(),
                auto_resolution_ms: None,
                questions: Vec::new(),
            },
        ),
    )
    .await
    .expect("subagent input must fail without waiting for the user");
    match result {
        Err(AppError::CapabilityUnavailable(error)) => {
            assert_eq!(error.capability, "user_interaction");
            assert!(error.reason.contains("parent agent"));
        }
        other => panic!("expected a capability error, got {other:?}"),
    }
    fixture.assert_no_pending_interaction().await;
    assert_eq!(
        *control.phase.lock().unwrap(),
        agena_domain::ExecutionPhase::ExecutingTools
    );
    fixture.shutdown().await;
}

fn permission_check(name: &str, decision: PermissionDecision) -> agena_tool::ToolPermissionCheck {
    agena_tool::ToolPermissionCheck {
        action: agena_domain::PermissionAction::Tool {
            tool_name: name.into(),
            qualifier: None,
        },
        decision,
    }
}

#[tokio::test]
async fn subagent_permission_question_does_not_create_an_interaction() {
    let fixture = Fixture::new_subagent().await;
    let tool = fixture.begin_call("fixture.run", json!({})).await;
    let control = fixture.register_live_call(&tool);
    let executor = fixture.scoped_executor().await;
    assert!(executor.session_relation_kind().is_subagent());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fixture.manager.authorize_checks(
            &tool,
            vec![permission_check(
                "fixture.requires_approval",
                PermissionDecision::Ask {
                    reason: "This action requires user approval.".into(),
                },
            )],
            &executor,
            &control,
            &control.state,
        ),
    )
    .await
    .expect("subagent approval must fail without waiting for the user");
    match result {
        Err(ToolError::CapabilityUnavailable(error)) => {
            assert_eq!(error.capability, "user_interaction");
            assert!(error.reason.contains("requires user approval"));
            assert!(error.reason.contains("parent agent"));
        }
        other => panic!("expected a capability error, got {other:?}"),
    }
    fixture.assert_no_pending_interaction().await;
    assert_eq!(
        *control.phase.lock().unwrap(),
        agena_domain::ExecutionPhase::ExecutingTools
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn subagent_permission_grants_and_denials_are_preserved() {
    let fixture = Fixture::new_subagent().await;
    let tool = fixture.begin_call("fixture.run", json!({})).await;
    let control = fixture.register_live_call(&tool);
    let executor = fixture.scoped_executor().await;
    for decision in [
        PermissionDecision::Allow,
        PermissionDecision::Ask {
            reason: "Reuse the existing grant for this action.".into(),
        },
    ] {
        fixture
            .manager
            .authorize_checks(
                &tool,
                vec![permission_check("fixture.granted", decision)],
                &executor,
                &control,
                &control.state,
            )
            .await
            .unwrap();
    }

    let denied = fixture
        .manager
        .authorize_checks(
            &tool,
            vec![permission_check(
                "fixture.granted",
                PermissionDecision::Deny {
                    reason: "A new deny must override the earlier grant.".into(),
                },
            )],
            &executor,
            &control,
            &control.state,
        )
        .await;
    assert!(matches!(denied, Err(ToolError::PolicyDenied(_))));

    let other_action = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fixture.manager.authorize_checks(
            &tool,
            vec![permission_check(
                "fixture.not_granted",
                PermissionDecision::Ask {
                    reason: "This action has not been authorized.".into(),
                },
            )],
            &executor,
            &control,
            &control.state,
        ),
    )
    .await
    .expect("a new action must fail without waiting for the user");
    assert!(matches!(
        other_action,
        Err(ToolError::CapabilityUnavailable(_))
    ));
    fixture.assert_no_pending_interaction().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn discovery_persists_and_replays_without_any_plugin_or_execution_tool() {
    let fixture = Fixture::new().await;
    assert!(
        catalog(&fixture.manager.state.load_full().executor)
            .await
            .tools
            .is_empty()
    );
    for function in [ToolApiFunction::List, ToolApiFunction::PluginsList] {
        let id = fixture.dispatch(function, json!({})).await;
        let tool = fixture
            .manager
            .kernel()
            .reader
            .tool(fixture.session, id)
            .await
            .unwrap();
        assert_eq!(tool.phase, ToolPhase::Succeeded);
        let result = tool.result.as_ref().unwrap();
        assert!(result.get("invocation").is_none());
        assert!(result.get("raw_output").is_none());
        assert!(
            result["tool_api_response"]["output_text"]
                .as_str()
                .unwrap()
                .contains("returned 0 of 0")
        );
    }
    let prompt = fixture.prompt().await;
    let responses = prompt
        .turns()
        .iter()
        .flat_map(|run| &run.parts)
        .filter_map(|part| match part {
            CompletionInputPart::ToolResult {
                function,
                output_json,
                ..
            } => Some((function, output_json)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[0].0.gateway_function(),
        Some(ToolApiFunction::List)
    );
    assert_eq!(
        responses[1].0.gateway_function(),
        Some(ToolApiFunction::PluginsList)
    );
    for (_, output_json) in responses {
        let text: String = serde_json::from_str(output_json).unwrap();
        assert!(text.contains("returned 0 of 0"));
    }
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn invalid_protocol_envelopes_never_become_execution_results() {
    for arguments in [
        json!({"tool":"fs.read","input":"{}","extra":true}),
        json!({"tool":"fs.read","input":"{"}),
        json!({"tool":"fs.read","input":"[]"}),
        json!({"tool":"fs.read","input":[]}),
    ] {
        let fixture = Fixture::new().await;
        let id = fixture.dispatch(ToolApiFunction::Call, arguments).await;
        let tool = fixture
            .manager
            .kernel()
            .reader
            .tool(fixture.session, id)
            .await
            .unwrap();
        assert_eq!(tool.phase, ToolPhase::Failed);
        let result = tool.result.as_ref().unwrap();
        assert!(result.get("failure").is_some());
        assert!(result.get("invocation").is_none());
        assert!(result.get("raw_output").is_none());
        drop(tool);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn large_protocol_text_survives_content_storage_and_model_history() {
    let fixture = Fixture::new().await;
    let tool = fixture
        .begin_call("tools_help", json!({"tool":"fixture.large"}))
        .await;
    let id = tool.id();
    let text = format!("开始\n{}\n完整结尾", "字".repeat(25_000));
    complete_protocol_response(
        tool,
        Ok(ToolApiResponse {
            title: "Large help".into(),
            summary: "Full contract".into(),
            output_text: text.clone(),
            helped_tools: vec!["fixture.large".into()],
        }),
    )
    .await
    .unwrap();
    let tool = fixture
        .manager
        .kernel()
        .reader
        .tool(fixture.session, id)
        .await
        .unwrap();
    assert_eq!(tool.phase, ToolPhase::Succeeded);
    assert_eq!(tool.outputs.len(), 1);
    assert_eq!(
        tool.result.as_ref().unwrap()["tool_api_response"]["output_text"],
        ""
    );
    drop(tool);
    let prompt = fixture.prompt().await;
    let output_json = prompt
        .turns()
        .iter()
        .flat_map(|run| &run.parts)
        .find_map(|part| match part {
            CompletionInputPart::ToolResult { output_json, .. } => Some(output_json),
            _ => None,
        })
        .unwrap();
    let output: Value = serde_json::from_str(output_json).unwrap();
    assert_eq!(
        output.as_str(),
        Some(text.as_str()),
        "a spilled help contract must use the same wire shape as inline help",
    );
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn operator_execution_history_uses_an_explicit_protocol_envelope() {
    let fixture = Fixture::new().await;
    let input = json!({"file_path":"a.txt"});
    let tool = fixture.begin_call("agena.fs.read", input.clone()).await;
    tool.complete(
        RequestId::new(),
        ToolResult {
            phase: ToolPhase::Succeeded,
            value: json!({}),
        },
    )
    .await
    .unwrap();
    let prompt = fixture.prompt().await;
    let calls = prompt
        .turns()
        .iter()
        .flat_map(|run| &run.parts)
        .filter_map(|part| match part {
            CompletionInputPart::ToolCall {
                function,
                arguments_json,
                ..
            } => Some((function, arguments_json)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.gateway_function(), Some(ToolApiFunction::Call));
    assert_eq!(
        serde_json::from_str::<Value>(calls[0].1).unwrap(),
        json!({"tool":"agena.fs.read","input":input})
    );
    drop(prompt);
    fixture.shutdown().await;
}

#[tokio::test]
async fn failed_inline_ui_feedback_survives_current_history_hydration() {
    for (name, report, expected) in [
        (
            "agena.inline_ui.prepare",
            json!({
                "code":"invalid_ui", "applied":false, "truncated":false,
                "issues":[{"path":"document.blocks[0].program.nodes[2].props.style",
                    "reason":"unsupported property", "fix":"Remove the unsupported property."}]
            }),
            vec![
                "document.blocks[0].program.nodes[2].props.style",
                "Remove the unsupported property.",
                "invalid_ui",
            ],
        ),
        (
            "agena.inline_ui.update",
            json!({
                "code":"revision_conflict", "applied":false, "truncated":false,
                "expected_revision":1, "current_revision":2,
                "issues":[{"path":"update.expected_revision", "reason":"expected 1, current 2",
                    "fix":"Read current UI and reconcile before retrying."}]
            }),
            vec![
                "revision_conflict",
                "update.expected_revision",
                "expected 1",
                "current 2",
                "reconcile",
            ],
        ),
    ] {
        let mut sdk = agena_plugin_host::sdk::PluginError::invalid_params_with_data(
            "private-diagnostic-sentinel",
            json!({"agena_inline_ui_error":report, "private_detail":"private-payload-sentinel"}),
        );
        sdk.failure.user = agena_failure::UserPresentation::validated(
            "inline_ui.error",
            "The plugin input is invalid.",
        );
        let failure =
            super::super::tool_error(crate::tool::ToolError::from_plugin_error(sdk)).failure();
        let fixture = Fixture::new().await;
        let tool = fixture
            .begin_call(
                ToolApiFunction::Call.function_name(),
                json!({"tool":name,"input":{}}),
            )
            .await;
        tool.complete(RequestId::new(), ToolResult {
            phase: ToolPhase::Failed,
            value: json!({
                "error":agena_failure::UserProblem::from(&failure), "failure":failure,
                "invocation":agena_domain::ToolInvocation::new(name, Default::default()), "metadata":{},
            }),
        }).await.unwrap();
        let prompt = fixture.prompt().await;
        let output_json = prompt
            .turns()
            .iter()
            .flat_map(agena_runtime_provider::provider::wire_message::project)
            .find_map(|part| match part {
                agena_runtime_provider::provider::wire_message::WirePart::ToolResult {
                    status,
                    output_json,
                    ..
                } => {
                    assert_eq!(
                        status,
                        agena_provider::CompletionInputToolResultStatus::Failed
                    );
                    Some(output_json)
                }
                _ => None,
            })
            .expect("the current kernel must retain the failed protocol result");
        let output: Value = serde_json::from_str(&output_json).unwrap();
        let failure = &output["result"]["failure"];
        let restored: agena_failure::Failure = serde_json::from_value(failure.clone()).unwrap();
        let feedback = restored
            .model
            .expect("reviewed corrective feedback survives replay");
        assert_eq!(
            feedback.kind,
            agena_failure::ModelFeedbackKind::InvalidInput
        );
        let model_text = feedback.message();
        for expected in expected {
            assert!(model_text.contains(expected), "{model_text}");
            assert!(output_json.contains(expected), "{output_json}");
        }
        assert!(model_text.len() < 450);
        assert!(!output_json.contains("agena_inline_ui_error"));
        assert!(!output_json.contains("private-diagnostic-sentinel"));
        assert!(!output_json.contains("private-payload-sentinel"));
        assert!(output["result"].get("error").is_none());
        drop(prompt);
        fixture.shutdown().await;
    }
}

/// A `tools_help` response teaches only the tools it actually rendered.
#[tokio::test]
async fn helped_tools_in_context_reads_only_rendered_contracts() {
    let fixture = Fixture::new().await;
    let executor = fixture.scoped_executor().await;
    assert!(catalog(&executor).await.tools.is_empty());
    let round = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let round_id = round.id();
    round.finish(RequestId::new(), None, true).await.unwrap();
    assert!(
        fixture
            .manager
            .helped_tools_in_context(fixture.session, round_id)
            .await
            .is_empty()
    );
    fixture.shutdown().await;
}

/// A held `tools_help` result stops counting once compaction cuts it from the
/// model context, even though it stays in the transcript.
#[tokio::test]
async fn compaction_removes_helped_tools_from_the_current_context() {
    let fixture = Fixture::new().await;
    // A round freezes the transcript at the moment its model request is made,
    // so the help call and its result must be committed inside the round they
    // belong to, and inspected through the next round.
    let help_round = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let tool = help_round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call_help".into(),
                name: ToolApiFunction::Help.function_name().into(),
                input: json!({"tool":"agena.fs.read"}),
            },
        )
        .await
        .unwrap()
        .value;
    tool.complete(
        RequestId::new(),
        ToolResult {
            phase: ToolPhase::Succeeded,
            value: json!({"tool_api_response":{
                "title":"Inspect","summary":"ok","output_text":"contract",
                "helped_tools":["fs.read","agena.fs.read"],
            }}),
        },
    )
    .await
    .unwrap();
    help_round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();

    let inspected_round = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let inspected_id = inspected_round.id();
    inspected_round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .manager
            .helped_tools_in_context(fixture.session, inspected_id)
            .await,
        ["agena.fs.read", "fs.read"]
    );

    // Compacting that prefix must evict the help with it.
    let compact = fixture
        .attempt
        .begin_compaction(RequestId::new(), 8)
        .await
        .unwrap()
        .value;
    let through = compact
        .prompt()
        .await
        .unwrap()
        .entries
        .iter()
        .rev()
        .find(|entry| !matches!(entry.entry.payload, EntryPayload::Compaction { .. }))
        .map(|entry| entry.entry.id)
        .expect("a compactable prefix");
    let summary = compact
        .begin_text(RequestId::new(), false)
        .await
        .unwrap()
        .value;
    super::super::results::append_text_chunks(&summary, "checkpoint summary")
        .await
        .unwrap();
    compact
        .commit_compaction(RequestId::new(), summary.id(), through, None)
        .await
        .unwrap();

    let next = fixture
        .attempt
        .begin_current_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let next_id = next.id();
    assert!(
        next.prompt()
            .await
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.tool.is_none()),
        "the compacted help result must leave the live context"
    );
    next.finish(RequestId::new(), None, true).await.unwrap();
    assert!(
        fixture
            .manager
            .helped_tools_in_context(fixture.session, next_id)
            .await
            .is_empty()
    );
    fixture.shutdown().await;
}
