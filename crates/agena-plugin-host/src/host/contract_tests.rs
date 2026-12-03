use super::*;
use crate::sdk::{Plugin, ToolContract, ToolDefinition, configuration::DurationSpec};
use crate::transport::PluginTransport;
use crate::transport::quiescent::QuiescentTransport;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

struct ContractPlugin {
    calls: Arc<AtomicUsize>,
    definition: ToolDefinition,
    payload: Option<serde_json::Value>,
}

#[async_trait::async_trait]
impl Plugin for ContractPlugin {
    fn manifest(&self) -> PluginManifest {
        let mut manifest = PluginManifest::new("test", "contracts", "1.0.0");
        manifest.tools = vec![self.definition.clone()];
        manifest
    }

    async fn tool_invoke(&self, _: ToolInvokeInput) -> crate::sdk::Result<ToolInvokeOutput> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(ToolInvokeOutput::from_parts(
            "Run",
            "Completed",
            "",
            self.payload.clone(),
            BTreeMap::new(),
            vec![],
        ))
    }
}

fn fixture(
    payload: Option<serde_json::Value>,
) -> (Arc<PluginHost>, RegisteredTool, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let plugin = ContractPlugin {
        calls: calls.clone(),
        definition: ToolDefinition {
            name: "run".into(),
            contract: ToolContract {
                input_schema: json!({"type":"object","properties":{"count":{"type":"integer","minimum":1}},"required":["count"]}),
                output_schema: json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}),
            },
            docs: Default::default(),
            runtime: Default::default(),
            tags: vec![],
            applies_to: Default::default(),
            mcp_exposure: None,
        },
        payload,
    };
    let (host, tool) = load_fixture(plugin, None);
    (host, tool, calls)
}

fn load_fixture(
    plugin: impl Plugin,
    tool_timeout: Option<Duration>,
) -> (Arc<PluginHost>, RegisteredTool) {
    let manifest = plugin.manifest();
    load_transport_fixture(
        manifest,
        Arc::new(InProcessTransport::new(plugin)),
        tool_timeout,
    )
}

fn load_transport_fixture(
    manifest: PluginManifest,
    transport: Arc<dyn PluginTransport>,
    tool_timeout: Option<Duration>,
) -> (Arc<PluginHost>, RegisteredTool) {
    let key: PluginKey = "test.contracts".parse().unwrap();
    let tool = RegisteredTool::new(key.clone(), manifest.tools[0].clone()).unwrap();
    let mut host = PluginHost::new_empty();
    let mutable = Arc::get_mut(&mut host).unwrap();
    mutable.timeouts.tool_invoke = tool_timeout.map(DurationSpec);
    let owner = mutable._host_handle.begin_plugin_instance(key.clone());
    let loaded = Arc::new(LoadedPlugin::new_with_scope(
        "inproc",
        Default::default(),
        QuiescentTransport::wrap(transport),
        owner,
        manifest,
        "test".into(),
        vec![],
    ));
    mutable.plugins.push(loaded.clone());
    mutable.plugins_by_id.insert(key, loaded);
    (host, tool)
}

struct UnaryContractTransport(InProcessTransport<ContractPlugin>);

#[async_trait::async_trait]
impl PluginTransport for UnaryContractTransport {
    async fn dispatch(
        &self,
        method: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, crate::error::TransportError> {
        self.0.dispatch(method, input).await
    }

    async fn invoke_tool(
        &self,
        input: ToolInvokeInput,
    ) -> Result<ToolInvokeOutput, crate::error::TransportError> {
        self.0.invoke_tool(input).await
    }
}

#[tokio::test]
async fn unary_native_and_emulated_streams_normalize_explicit_null() {
    for native in [true, false] {
        let plugin = ContractPlugin {
            calls: Arc::new(AtomicUsize::new(0)),
            definition: ToolDefinition {
                name: "run".into(),
                contract: ToolContract {
                    input_schema: json!({"type":"object"}),
                    output_schema: json!({"type":"null"}),
                },
                docs: Default::default(),
                runtime: Default::default(),
                tags: vec![],
                applies_to: Default::default(),
                mcp_exposure: None,
            },
            payload: Some(serde_json::Value::Null),
        };
        let manifest = plugin.manifest();
        let transport = InProcessTransport::new(plugin);
        let transport: Arc<dyn PluginTransport> = if native {
            Arc::new(transport)
        } else {
            Arc::new(UnaryContractTransport(transport))
        };
        let (host, registered) = load_transport_fixture(manifest, transport, None);
        let unary = host
            .invoke_tool(&registered, input(json!({})), None)
            .await
            .unwrap();
        assert_eq!(unary.payload, None);
        let stream = host
            .invoke_tool_stream(&registered, input(json!({})))
            .await
            .unwrap();
        assert_eq!(stream.stream_id.starts_with("emu-"), !native);
        assert_eq!(stream.end.await.unwrap().unwrap().payload, None);
    }
}

fn input(value: serde_json::Value) -> ToolInvokeInput {
    ToolInvokeInput {
        caller: None,
        tool_name: "run".into(),
        session_id: 1,
        call_id: 1,
        workspace_root: ".".into(),
        input: value,
    }
}

fn assert_output_violation(error: PluginError) {
    assert_eq!(
        error.failure.code.as_str(),
        "tool.output_contract_violation"
    );
    assert_eq!(error.failure.retry, agena_failure::RetryDirective::Never);
    assert_eq!(
        error.failure.impact,
        agena_failure::FailureImpact::PartialSuccess
    );
    assert_eq!(
        error.diagnostic.data.unwrap()["agena_public_problem"],
        crate::schema::OUTPUT_CONTRACT_VIOLATION_MARKER,
    );
}

#[tokio::test]
async fn invalid_input_is_rejected_before_either_plugin_entry_point() {
    let (host, tool, calls) = fixture(Some(json!({"ok":true})));
    let error = host
        .invoke_tool(&tool, input(json!({"count":0})), None)
        .await
        .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
    let error = host
        .invoke_tool_stream(&tool, input(json!({"count":"invalid"})))
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn ordinary_and_streaming_results_validate_business_payloads() {
    let (host, tool, calls) = fixture(Some(json!({"ok":"invalid"})));
    let error = host
        .invoke_tool(&tool, input(json!({"count":1})), None)
        .await
        .unwrap_err();
    assert_output_violation(error);
    let stream = host
        .invoke_tool_stream(&tool, input(json!({"count":1})))
        .await
        .unwrap();
    let error = stream.end.await.unwrap().unwrap_err();
    assert_output_violation(error);
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    let (host, tool, _) = fixture(Some(json!({"ok":true})));
    assert!(
        host.invoke_tool(&tool, input(json!({"count":1})), None)
            .await
            .is_ok()
    );
    let stream = host
        .invoke_tool_stream(&tool, input(json!({"count":1})))
        .await
        .unwrap();
    assert_eq!(
        stream.end.await.unwrap().unwrap().payload,
        Some(json!({"ok":true}))
    );
}

struct ToolProbe {
    entered: mpsc::UnboundedSender<ObservedInvocation>,
}

struct ObservedInvocation {
    context: HostCallbackContext,
    input_address: usize,
    cancellation: CancellationToken,
    worker_dropped: CancellationToken,
}

#[async_trait::async_trait]
impl Plugin for ToolProbe {
    fn manifest(&self) -> PluginManifest {
        let mut manifest = PluginManifest::new("test", "contracts", "1.0.0");
        manifest.tools.push(ToolDefinition {
            name: "run".into(),
            contract: ToolContract {
                input_schema: json!({"type":"string"}),
                ..Default::default()
            },
            docs: Default::default(),
            runtime: Default::default(),
            tags: vec![],
            applies_to: Default::default(),
            mcp_exposure: None,
        });
        manifest
    }

    async fn tool_invoke(&self, input: ToolInvokeInput) -> crate::sdk::Result<ToolInvokeOutput> {
        let cancellation = input.context().cancellation;
        let serde_json::Value::String(text) = input.input else {
            unreachable!("the host validates the input schema")
        };
        let worker_dropped = CancellationToken::new();
        let _drop_signal = worker_dropped.clone().drop_guard();
        assert!(current_plugin_call_completion().is_some());
        self.entered
            .send(ObservedInvocation {
                context: host_api::current_host_callback_context().unwrap(),
                input_address: text.as_ptr() as usize,
                cancellation,
                worker_dropped,
            })
            .unwrap();
        match text.as_str() {
            "panic" => panic!("panic in typed tool worker"),
            "hold" => std::future::pending().await,
            "review" => {
                crate::sdk::permission_wait::waiting(tokio::time::sleep(Duration::from_millis(
                    350,
                )))
                .await;
            }
            _ => {}
        }
        Ok(ToolInvokeOutput::text(text))
    }
}

fn probe_fixture(
    budget: Duration,
) -> (
    Arc<PluginHost>,
    RegisteredTool,
    mpsc::UnboundedReceiver<ObservedInvocation>,
) {
    let (entered, invocations) = mpsc::unbounded_channel();
    let (host, tool) = load_fixture(ToolProbe { entered }, Some(budget));
    (host, tool, invocations)
}

fn probe_input(text: &str) -> ToolInvokeInput {
    static NEXT_CALL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(100);
    ToolInvokeInput {
        tool_name: "contracts.run".into(),
        session_id: 13,
        call_id: NEXT_CALL.fetch_add(1, Ordering::Relaxed),
        caller: Some(crate::sdk::CallerIdentity {
            actor: "fixture".into(),
            ..Default::default()
        }),
        ..input(json!(text))
    }
}

const TEST_DEADLINE: Duration = Duration::from_secs(3);

#[tokio::test]
async fn typed_unary_keeps_input_and_output_allocations_through_the_loaded_transport() {
    let (host, tool, mut invocations) = probe_fixture(TEST_DEADLINE);
    let input = probe_input("an owned string crossing both boundaries");
    let input_address = input.input.as_str().unwrap().as_ptr() as usize;
    let call_id = input.call_id;
    let result = host.invoke_tool(&tool, input, None).await.unwrap();
    let call = invocations.try_recv().unwrap();
    // The same owned string travels through both boundaries without a Value
    // round-trip, which would copy it while the original is still alive.
    assert_eq!(call.input_address, input_address);
    assert_eq!(result.output_text.as_ptr() as usize, call.input_address);
    assert_eq!(call.context.tool_name.as_deref(), Some("run"));
    assert_eq!(call.context.session_id, Some(13));
    assert_eq!(call.context.call_id, Some(call_id));
    assert_eq!(call.context.caller.unwrap().actor, "fixture");
}

#[tokio::test]
async fn typed_unary_contains_worker_panics_and_remains_callable() {
    let (host, tool, _invocations) = probe_fixture(TEST_DEADLINE);
    let error = host
        .invoke_tool(&tool, probe_input("panic"), None)
        .await
        .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::Internal);
    assert!(
        error
            .diagnostic_message()
            .contains("transport panicked: panic in typed tool worker")
    );
    let output = host
        .invoke_tool(&tool, probe_input("next call"), None)
        .await
        .unwrap();
    assert_eq!(output.output_text, "next call");
}

#[tokio::test]
async fn typed_unary_cancellation_drops_the_worker_and_revokes_callback_authority() {
    let (host, tool, mut invocations) = probe_fixture(TEST_DEADLINE);
    let cancel = CancellationToken::new();
    let invoke = host.invoke_tool(&tool, probe_input("hold"), Some(cancel.clone()));
    tokio::pin!(invoke);
    let call = tokio::select! {
        entered = timeout(TEST_DEADLINE, invocations.recv()) => entered.unwrap().unwrap(),
        result = &mut invoke => panic!("tool returned before cancellation: {result:?}"),
    };
    let validate = || {
        host._host_handle
            .validated_callback_context(Some(tool.plugin_full_name()), Some(call.context.clone()))
    };
    assert!(validate().is_ok());
    cancel.cancel();
    assert_eq!(invoke.await.unwrap_err().kind, PluginErrorKind::Cancelled);
    assert_eq!(validate().unwrap_err().kind, PluginErrorKind::PolicyDenied);
    timeout(TEST_DEADLINE, call.worker_dropped.cancelled())
        .await
        .unwrap();
    assert!(call.cancellation.is_cancelled());
}

#[tokio::test]
async fn native_stream_enforces_caller_and_plugin_deadlines_through_terminal_delivery() {
    let short = Duration::from_millis(200);
    for caller_limited in [false, true] {
        let budget = if caller_limited { TEST_DEADLINE } else { short };
        let (host, tool, mut invocations) = probe_fixture(budget);
        let deadline = caller_limited.then(|| Instant::now() + short);
        let stream = host
            .invoke_tool_stream_with_deadline(&tool, probe_input("hold"), deadline)
            .await
            .unwrap();
        let call = timeout(TEST_DEADLINE, invocations.recv())
            .await
            .unwrap()
            .unwrap();
        drop(stream.chunks);
        let error = timeout(TEST_DEADLINE, stream.end)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::Timeout);
        assert!(error.diagnostic_message().contains(if caller_limited {
            "caller's deadline"
        } else {
            "execution budget"
        }));
        timeout(TEST_DEADLINE, call.worker_dropped.cancelled())
            .await
            .unwrap();
        assert!(call.cancellation.is_cancelled());
    }
}

#[tokio::test]
async fn expired_stream_caller_deadline_prevents_setup() {
    let (host, tool, mut invocations) = probe_fixture(TEST_DEADLINE);
    let error = host
        .invoke_tool_stream_with_deadline(&tool, probe_input("hold"), Some(Instant::now()))
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, PluginErrorKind::Timeout);
    assert!(matches!(
        invocations.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn unary_and_streaming_keep_their_budgets_paused_during_permission_review() {
    let (host, tool, _invocations) = probe_fixture(Duration::from_millis(200));
    let result = host
        .invoke_tool(&tool, probe_input("review"), None)
        .await
        .unwrap();
    assert_eq!(result.output_text, "review");
    let stream = host
        .invoke_tool_stream(&tool, probe_input("review"))
        .await
        .unwrap();
    let end = timeout(TEST_DEADLINE, stream.end)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(end.output_text, "review");
}

fn alias_tool(name: &str, summary: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        contract: Default::default(),
        docs: crate::sdk::ToolDocs {
            summary: Some(summary.into()),
            ..Default::default()
        },
        runtime: Default::default(),
        tags: vec![],
        applies_to: Default::default(),
        mcp_exposure: None,
    }
}

#[tokio::test]
async fn compact_aliases_overlay_the_same_key_and_reject_distinct_visible_keys() {
    let host = PluginHost::new_empty();
    let plugin: PluginKey = "test.files".parse().unwrap();
    let base = host
        .tool_registry
        .write()
        .unwrap()
        .upsert_from_plugin(&plugin, alias_tool("read", "manifest"))
        .unwrap();
    let owner = host._host_handle.begin_plugin_instance(plugin.clone());
    let scoped = host._host_handle.scoped_tool_registry();
    let parent = PluginScopeKey::session(1);
    let child = PluginScopeKey::session(2);
    scoped.set_parent(child.clone(), parent.clone()).unwrap();
    let scoped_value =
        |summary| RegisteredTool::new(plugin.clone(), alias_tool("read", summary)).unwrap();
    let global = scoped
        .register(
            &owner,
            None,
            base.tool_key().clone(),
            scoped_value("global"),
            "global",
        )
        .unwrap();
    scoped
        .register(
            &owner,
            Some(parent.clone()),
            base.tool_key().clone(),
            scoped_value("parent"),
            "parent",
        )
        .unwrap();

    let assert_summary = |scope, summary| {
        let tool = host
            .lookup_tool_for_name_scope("files.read", scope)
            .unwrap();
        assert_eq!(tool.tool_key(), base.tool_key());
        assert_eq!(tool.summary_text(), Some(summary));
    };
    assert_summary(None, "global");
    assert_summary(Some(&child), "parent");
    scoped
        .register(
            &owner,
            Some(child.clone()),
            base.tool_key().clone(),
            scoped_value("child"),
            "child",
        )
        .unwrap();
    assert_summary(Some(&child), "child");

    let other: PluginKey = "other.files".parse().unwrap();
    let other_owner = host._host_handle.begin_plugin_instance(other.clone());
    let collision = RegisteredTool::new(other, alias_tool("read", "collision")).unwrap();
    let sibling = PluginScopeKey::session(3);
    scoped
        .register(
            &other_owner,
            Some(sibling.clone()),
            collision.tool_key().clone(),
            collision.clone(),
            "sibling",
        )
        .unwrap();
    assert_summary(Some(&child), "child");
    assert!(
        host.lookup_tool_for_name_scope("files.read", Some(&sibling))
            .is_none()
    );

    let inherited_collision = scoped
        .register(
            &other_owner,
            Some(parent.clone()),
            collision.tool_key().clone(),
            collision,
            "ancestor",
        )
        .unwrap();
    assert!(
        host.lookup_tool_for_name_scope("files.read", Some(&child))
            .is_none()
    );
    assert_eq!(
        host.lookup_tool_for_name_scope("test.files.read", Some(&child))
            .unwrap()
            .summary_text(),
        Some("child")
    );
    inherited_collision.dispose().await.unwrap();
    assert_summary(Some(&child), "child");
    scoped.clear_scope_tree(&parent);
    assert_summary(Some(&child), "global");
    global.dispose().await.unwrap();
    assert_summary(Some(&child), "manifest");
}

#[test]
fn canonical_names_win_over_compact_aliases_and_global_removals_update_the_index() {
    let host = PluginHost::new_empty();
    let canonical: PluginKey = "test.files".parse().unwrap();
    let alias: PluginKey = "other.test".parse().unwrap();
    let ambiguous: PluginKey = "extra.test".parse().unwrap();
    {
        let mut registry = host.tool_registry.write().unwrap();
        registry
            .upsert_from_plugin(&canonical, alias_tool("read", "canonical"))
            .unwrap();
        registry
            .upsert_from_plugin(&alias, alias_tool("files.read", "dotted alias"))
            .unwrap();
        registry
            .upsert_from_plugin(&ambiguous, alias_tool("files.read", "other dotted alias"))
            .unwrap();
        registry
            .upsert_from_plugin(&alias, alias_tool("test", "repeated name"))
            .unwrap();
    }
    assert_eq!(
        host.lookup_tool_for_name("test").unwrap().tool_name(),
        "test"
    );
    assert_eq!(
        host.lookup_tool_for_name("test.files.read")
            .unwrap()
            .plugin_key(),
        &canonical
    );
    host.tool_registry
        .write()
        .unwrap()
        .remove_from_plugin(&canonical, "read")
        .unwrap();
    assert!(host.lookup_tool_for_name("test.files.read").is_none());
    host.tool_registry
        .write()
        .unwrap()
        .remove_plugin(&ambiguous);
    assert_eq!(
        host.lookup_tool_for_name("test.files.read")
            .unwrap()
            .plugin_key(),
        &alias
    );
}
