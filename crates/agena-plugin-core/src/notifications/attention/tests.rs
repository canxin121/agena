//! A deterministic fault regression: deliberately discard a committed finish watch event.
//! Public notification behavior is covered by TestAgena in
//! apps/agena/tests/bundled/notifications.rs and notifications/recovery.rs.
//! Ordinary process restart cannot reliably reproduce this exact lost-event window.

use super::*;
use agena_domain::{ComposerDocument, ComposerNode};
use agena_plugin_host::sdk::{
    EventEnvelope, EventFilter, ToolInvokeOutput, host_api::EventSubscription,
};
use agena_storage::kernel::{KernelWatch, RequestId};

#[derive(Default)]
struct RecordingHost {
    notifications: std::sync::Mutex<Vec<PluginNotifyRequest>>,
}
#[async_trait::async_trait]
impl HostClient for RecordingHost {
    async fn log(
        &self,
        _: agena_plugin_host::sdk::host_api::LogLevel,
        _: String,
        _: serde_json::Value,
    ) {
    }
    async fn publish_event(&self, _: EventEnvelope) -> agena_plugin_host::sdk::Result<()> {
        Ok(())
    }
    async fn subscribe_events(
        &self,
        _: EventFilter,
    ) -> agena_plugin_host::sdk::Result<EventSubscription> {
        Ok(EventSubscription { id: "test".into() })
    }
    async fn read_config(
        &self,
        _: Option<String>,
    ) -> agena_plugin_host::sdk::Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    async fn invoke_tool(
        &self,
        _: String,
        _: serde_json::Value,
    ) -> agena_plugin_host::sdk::Result<ToolInvokeOutput> {
        unreachable!()
    }
    async fn notify(&self, request: PluginNotifyRequest) -> agena_plugin_host::sdk::Result<()> {
        self.notifications.lock().unwrap().push(request);
        Ok(())
    }
}

async fn fixture() -> (
    agena_storage_sqlite::SqliteKernel,
    Observer,
    Arc<RecordingHost>,
) {
    let kernel = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
        .await
        .unwrap();
    let host = Arc::new(RecordingHost::default());
    let observer = Observer::load(
        NotificationSource {
            reader: kernel.ports.reader.clone(),
            acp_reader: None,
            state: kernel.instance_state.clone(),
            background_processes: None,
        },
        host.clone(),
    )
    .await
    .unwrap();
    (kernel, observer, host)
}

async fn observe_pending(service: &mut Observer, watch: &mut KernelWatch) {
    while let Some(change) = watch.try_recv().unwrap() {
        service
            .observe_batch(false, [&*change], None)
            .await
            .unwrap();
    }
}

async fn session(kernel: &agena_storage_sqlite::SqliteKernel) -> SessionId {
    let workspace = kernel
        .workspaces
        .ensure_id("/tmp/agena-web-push-test")
        .await
        .unwrap();
    kernel
        .ports
        .sessions
        .create(RequestId::new(), workspace, "Push test".into())
        .await
        .unwrap()
        .value
        .id
}

async fn attempt(
    kernel: &agena_storage_sqlite::SqliteKernel,
    sid: SessionId,
) -> agena_storage::kernel::AttemptHandle {
    let execution = kernel
        .ports
        .sessions
        .send(
            RequestId::new(),
            sid,
            ComposerDocument(vec![ComposerNode::Text {
                text: "test".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    kernel
        .ports
        .executor
        .claim(RequestId::new(), sid, execution.id)
        .await
        .unwrap()
        .value
}

#[tokio::test]
async fn long_executions_and_lost_finish_events_recover_after_restart_with_stable_identity() {
    let (kernel, mut service, _host) = fixture().await;
    let sid = session(&kernel).await;
    let mut watch = kernel.ports.reader.watch_all(None).unwrap();
    let attempt = attempt(&kernel, sid).await;
    observe_pending(&mut service, &mut watch).await;
    for _ in 0..130 {
        attempt
            .notice(RequestId::new(), "progress".into())
            .await
            .unwrap();
        observe_pending(&mut service, &mut watch).await;
    }
    attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();
    let finish = watch.recv().await.unwrap();
    assert!(finish.requires_snapshot);
    // Simulate a crash before the observer handles the terminal change.
    let mut restored = Observer::load(service.source.clone(), service.host.clone())
        .await
        .unwrap();
    restored.recover(None, None, true).await.unwrap();
    restored
        .observe_batch(false, [&*finish], None)
        .await
        .unwrap();
    let state = restored.state;
    assert_eq!(state.recent.len(), 1);
    assert_eq!(
        state.recent[0].attention.as_ref().unwrap().kind,
        AttentionKind::Completed
    );
}

#[tokio::test]
async fn a_cursor_reset_recovers_executions_that_started_and_finished_in_the_gap() {
    let (kernel, mut service, host) = fixture().await;
    let sid = session(&kernel).await;
    let watch = service.watch(true).await.unwrap();
    drop(watch);
    let original = service.state.cursor.clone().unwrap();
    assert!(service.state.active.is_empty());

    let mut completed = BTreeSet::new();
    for phase in [ExecutionPhase::Succeeded, ExecutionPhase::Failed] {
        let attempt = attempt(&kernel, sid).await;
        completed.insert(format!(
            "execution:{}:{}",
            attempt.execution_id(),
            attempt.generation().get()
        ));
        attempt.finish(RequestId::new(), phase).await.unwrap();
    }

    // An old epoch cannot replay these events. Neither execution was in the
    // observer's active set, so recovery must find them from committed history.
    service.state.cursor.as_mut().unwrap().epoch = agena_domain::KernelEpoch::new();
    service.watch(false).await.unwrap();
    assert_ne!(service.state.cursor, Some(original));
    assert_eq!(
        service
            .state
            .unpublished
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        completed,
    );
    let restored = Observer::load(service.source.clone(), service.host.clone())
        .await
        .unwrap();
    assert_eq!(restored.state.cursor, service.state.cursor);
    assert_eq!(restored.state.unpublished, service.state.unpublished);
    service.flush().await.unwrap();
    service.recover(None, None, false).await.unwrap();
    service.flush().await.unwrap();
    assert_eq!(host.notifications.lock().unwrap().len(), 2);
    assert!(service.state.unpublished.is_empty());
}

#[test]
fn finalized_history_cannot_evict_live_requests() {
    let sid = SessionId::try_from(1).unwrap();
    let mut state = AttentionState::default();
    for index in 0..HISTORY_LIMIT + 16 {
        state.record(notification(
            format!("request:{index}"),
            AttentionKind::Question,
            sid,
            "Test",
            1,
        ));
        state.record(notification(
            format!("execution:{index}"),
            AttentionKind::Completed,
            sid,
            "Test",
            1,
        ));
    }
    assert_eq!(state.pending[&sid].len(), HISTORY_LIMIT + 16);
    assert_eq!(state.recent.len(), HISTORY_LIMIT);
    let mut pending = state.pending[&sid].keys().cloned().collect::<BTreeSet<_>>();
    assert!(pending.remove("request:0"));
    state.resolve_requests(sid, &pending);
    assert_eq!(state.pending[&sid].len(), HISTORY_LIMIT + 15);
    assert!(attention(&state.unpublished["request:0"]).resolved);
    assert!(attention(state.recent.back().unwrap()).resolved);
}

#[tokio::test]
async fn acp_kernel_events_notify_without_overwriting_durable_cursor_and_clean_up_on_restart() {
    let durable = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
        .await
        .unwrap();
    let acp = agena_storage_sqlite::open_acp_kernel().await.unwrap();
    let host = Arc::new(RecordingHost::default());
    let mut observer = Observer::load(
        NotificationSource {
            reader: durable.ports.reader.clone(),
            acp_reader: Some(acp.ports.reader.clone()),
            state: durable.instance_state.clone(),
            background_processes: None,
        },
        host.clone(),
    )
    .await
    .unwrap();

    let (_durable_watch, mut acp_watch) = observer.watch(true).await.unwrap();
    let durable_cursor_before = observer.state.cursor.clone();

    let acp_sid = session(&acp).await;
    assert!(agena_domain::is_acp_session_id(acp_sid.get()));
    let acp_attempt = attempt(&acp, acp_sid).await;
    let exec_id = acp_attempt.execution_id();
    let generation = acp_attempt.generation().get();
    acp_attempt
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    let acp_watch = acp_watch.as_mut().expect("acp watch");
    while let Some(change) = acp_watch.try_recv().unwrap() {
        observer
            .observe_batch(true, [&*change], None)
            .await
            .unwrap();
    }
    observer.flush().await.unwrap();

    assert_eq!(observer.state.cursor, durable_cursor_before);
    let expected_id = format!("execution:{exec_id}:{generation}");
    let emitted = host.notifications.lock().unwrap().clone();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].session_id, Some(acp_sid.get()));
    assert_eq!(attention(&emitted[0]).id, expected_id);
    assert_eq!(attention(&emitted[0]).kind, AttentionKind::Completed);

    // Simulate a server restart with a fresh in-memory ACP kernel (new epoch):
    // stale active ACP executions persisted from the prior process must be pruned cleanly.
    let stale_attempt = attempt(&acp, acp_sid).await;
    let stale_exec_id = stale_attempt.execution_id();
    while let Some(change) = acp_watch.try_recv().unwrap() {
        observer
            .observe_batch(true, [&*change], None)
            .await
            .unwrap();
    }
    assert!(observer.state.active.contains_key(&stale_exec_id));

    let fresh_acp = agena_storage_sqlite::open_acp_kernel().await.unwrap();
    let mut restarted = Observer::load(
        NotificationSource {
            reader: durable.ports.reader.clone(),
            acp_reader: Some(fresh_acp.ports.reader.clone()),
            state: durable.instance_state.clone(),
            background_processes: None,
        },
        Arc::new(RecordingHost::default()),
    )
    .await
    .unwrap();
    restarted.watch(true).await.unwrap();
    assert!(!restarted.state.active.contains_key(&stale_exec_id));
}

#[tokio::test]
async fn acp_completion_suppressed_while_background_process_running_and_notifies_after_wakeup() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let durable = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
        .await
        .unwrap();
    let acp = agena_storage_sqlite::open_acp_kernel().await.unwrap();
    let host = Arc::new(RecordingHost::default());
    let bg_running = Arc::new(AtomicBool::new(true));
    let bg_flag = Arc::clone(&bg_running);
    let mut observer = Observer::load(
        NotificationSource {
            reader: durable.ports.reader.clone(),
            acp_reader: Some(acp.ports.reader.clone()),
            state: durable.instance_state.clone(),
            background_processes: Some(Arc::new(move |sid, is_acp| {
                is_acp
                    && agena_domain::is_acp_session_id(sid.get())
                    && bg_flag.load(Ordering::SeqCst)
            })),
        },
        host.clone(),
    )
    .await
    .unwrap();

    let (_durable_watch, mut acp_watch) = observer.watch(true).await.unwrap();
    let acp_sid = session(&acp).await;

    // Generation 1 ends cleanly while an ACP background shell process is still running.
    let gen1 = attempt(&acp, acp_sid).await;
    let gen1_key = format!(
        "execution:{}:{}",
        gen1.execution_id(),
        gen1.generation().get()
    );
    gen1.finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    let acp_watch = acp_watch.as_mut().expect("acp watch");
    while let Some(change) = acp_watch.try_recv().unwrap() {
        observer
            .observe_batch(true, [&*change], None)
            .await
            .unwrap();
    }
    observer.flush().await.unwrap();

    assert!(
        host.notifications.lock().unwrap().is_empty(),
        "intermediate ACP turn waiting for background shell must not emit completion notification"
    );
    assert!(
        observer.state.seen.contains(&gen1_key),
        "suppressed generation must be marked seen so later terminal scans do not emit it retroactively"
    );

    // Background shell exits and wakes the ACP session for generation 2; when gen 2 finishes
    // with no remaining background work, completion notification must fire once for gen 2.
    bg_running.store(false, Ordering::SeqCst);
    let gen2 = attempt(&acp, acp_sid).await;
    let gen2_key = format!(
        "execution:{}:{}",
        gen2.execution_id(),
        gen2.generation().get()
    );
    gen2.finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    while let Some(change) = acp_watch.try_recv().unwrap() {
        observer
            .observe_batch(true, [&*change], None)
            .await
            .unwrap();
    }
    observer.flush().await.unwrap();

    let emitted = host.notifications.lock().unwrap().clone();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].session_id, Some(acp_sid.get()));
    assert_eq!(attention(&emitted[0]).id, gen2_key);
    assert_eq!(attention(&emitted[0]).kind, AttentionKind::Completed);
}

#[tokio::test]
async fn pending_waking_delivery_suppresses_intermediate_completion_notification() {
    let (kernel, mut observer, host) = fixture().await;
    let (mut watch, _) = observer.watch(true).await.unwrap();
    let sid = session(&kernel).await;

    let first = attempt(&kernel, sid).await;
    // Simulate a background completion delivery arriving right before the observer reconciles Succeeded.
    kernel
        .ports
        .executor
        .deliver(
            RequestId::new(),
            sid,
            "shell:done:1".into(),
            serde_json::json!({ "kind": "system_notification", "wake": true }),
        )
        .await
        .unwrap();
    first
        .finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    observe_pending(&mut observer, &mut watch).await;
    observer.flush().await.unwrap();

    assert!(
        host.notifications.lock().unwrap().is_empty(),
        "turn with pending waking delivery must not emit completion notification"
    );
}

#[tokio::test]
async fn imported_acp_history_turns_do_not_spam_notifications_on_watch_recovery() {
    use agena_domain::ExternalAgent;
    use agena_storage::kernel::{
        ExternalAgentHistoryPart, ExternalAgentHistoryTurn, ExternalAgentImport,
        ExternalAgentLink, ExternalAgentState,
    };

    let durable = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
        .await
        .unwrap();
    let acp = agena_storage_sqlite::open_acp_kernel().await.unwrap();
    let host = Arc::new(RecordingHost::default());
    let mut observer = Observer::load(
        NotificationSource {
            reader: durable.ports.reader.clone(),
            acp_reader: Some(acp.ports.reader.clone()),
            state: durable.instance_state.clone(),
            background_processes: None,
        },
        host.clone(),
    )
    .await
    .unwrap();

    // Start observing before the ACP session is imported so acp_reconcile_since_ms
    // is earlier than the imported turns' `created_at_ms = now`.
    let (_durable_watch, _acp_watch) = observer.watch(true).await.unwrap();

    let workspace = acp
        .workspaces
        .ensure_id("/tmp/agena-acp-import-test")
        .await
        .unwrap();
    let turns: Vec<_> = (0..25)
        .map(|i| ExternalAgentHistoryTurn {
            user: ComposerDocument(vec![ComposerNode::Text {
                text: format!("historical prompt {i}"),
            }]),
            cursor: None,
            blobs: Vec::new(),
            prelude: Vec::new(),
            response: vec![ExternalAgentHistoryPart::Text {
                text: format!("historical reply {i}"),
                reasoning: false,
            }],
        })
        .collect();
    let imported_sid = acp
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "Conversation 15171c11".into(),
                link: ExternalAgentLink {
                    native_id: "15171c11-0000-0000-0000-000000000000".into(),
                    cwd: "/tmp/agena-acp-import-test".into(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(turns),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    assert!(agena_domain::is_acp_session_id(imported_sid.get()));

    // Force an ACP snapshot recovery (as happens after WatchError::Reset / ring lag).
    observer
        .recover(None, Some((None, now_ms())), false)
        .await
        .unwrap();
    observer.flush().await.unwrap();

    assert!(
        host.notifications.lock().unwrap().is_empty(),
        "imported historical ACP turns must never emit completion notifications"
    );
    assert!(
        observer.state.seen.is_empty(),
        "imported historical turns should not bloat the seen ring"
    );

    // A genuine live turn on the same imported ACP session MUST still notify
    // even when observed via snapshot recovery (lost watch event).
    let live = attempt(&acp, imported_sid).await;
    let live_id = format!("execution:{}:{}", live.execution_id(), live.generation().get());
    live.finish(RequestId::new(), ExecutionPhase::Succeeded)
        .await
        .unwrap();

    observer
        .recover(None, Some((None, now_ms())), false)
        .await
        .unwrap();
    observer.flush().await.unwrap();

    let emitted = host.notifications.lock().unwrap().clone();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].session_id, Some(imported_sid.get()));
    assert_eq!(attention(&emitted[0]).id, live_id);
    assert_eq!(attention(&emitted[0]).kind, AttentionKind::Completed);
}
