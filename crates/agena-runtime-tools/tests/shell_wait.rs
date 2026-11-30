#![cfg(unix)]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use agena_domain::{ComposerDocument, ComposerNode, ProcessStatus, ProcessSummary};
use agena_runtime_tools::{
    MonitorListener, MonitorRegistry, MonitorService, MonitorStartParams, ShellWakeReason,
    TerminalOwner, TerminalRegistry, TerminalStartParams,
};
use agena_storage::kernel::{RequestId, ToolStart};

#[derive(Debug, Default)]
struct RecordingListener {
    finished_events: Mutex<Vec<(String, ProcessStatus, bool)>>,
    notify_count: AtomicUsize,
}

impl MonitorListener for RecordingListener {
    fn on_finished(&self, summary: &ProcessSummary) {
        self.on_finished_with_notification(summary, true);
    }

    fn on_finished_with_notification(&self, summary: &ProcessSummary, notify: bool) {
        self.finished_events.lock().unwrap().push((
            summary.process_id.clone(),
            summary.status,
            notify,
        ));
        if notify {
            self.notify_count.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn start_bg(
    registry: &MonitorRegistry,
    workdir: &std::path::Path,
    command: &str,
) -> String {
    let params = MonitorStartParams {
        output: None,
        argv: None,
        owner: Some(TerminalOwner {
            workspace: workdir.to_path_buf(),
            session_id: Some(1),
        }),
        process_id: None,
        command: command.to_owned(),
        description: "shell.wait test".to_owned(),
        workdir: workdir.to_path_buf(),
        timeout_ms: Some(20_000),
        persistent: false,
        monitored: false,
        watch: None,
        include_pattern: None,
        success_pattern: None,
        failure_pattern: None,
        quiet_period_ms: None,
        max_buffered_lines: None,
        capture_stderr: true,
        env: std::env::vars().collect(),
    };
    registry.start(params).unwrap().summary.process_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_ignores_intermediate_chatter_and_returns_on_exit() {
    let dir = tempfile::tempdir().unwrap();
    let listener = Arc::new(RecordingListener::default());
    let registry = MonitorRegistry::from_handle(tokio::runtime::Handle::current())
        .with_monitor_listener(listener.clone());

    let pid = start_bg(
        &registry,
        dir.path(),
        "echo line1; sleep 0.15; echo line2; sleep 0.15; echo done",
    );
    let mut handle = registry.wait_handle(&pid).unwrap();
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
        .await
        .expect("process should exit before timeout");
    let waited_ms = started.elapsed().as_millis() as u64;
    let snapshot = handle.collect_snapshot(ShellWakeReason::Exited, None, waited_ms);
    drop(handle);

    assert_eq!(snapshot.wake_reason, ShellWakeReason::Exited);
    assert_eq!(snapshot.read.status, ProcessStatus::Exited);
    assert_eq!(snapshot.read.exit_code, Some(0));
    let combined: String = snapshot
        .read
        .events
        .iter()
        .map(|e| e.line.as_str())
        .collect();
    assert!(combined.contains("line1"), "missing line1: {combined}");
    assert!(combined.contains("line2"), "missing line2: {combined}");
    assert!(combined.contains("done"), "missing done: {combined}");

    // Completion was collected directly by wait, so async notification must be suppressed.
    assert_eq!(listener.notify_count.load(Ordering::SeqCst), 0);
    let recorded = listener.finished_events.lock().unwrap();
    assert!(
        recorded
            .iter()
            .any(|(id, status, notify)| id == &pid && *status == ProcessStatus::Exited && !notify),
        "expected activity observer to receive finished event with notify=false, got {recorded:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_timeout_keeps_process_running_and_returns_latest_tail() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MonitorRegistry::from_handle(tokio::runtime::Handle::current());

    let pid = start_bg(
        &registry,
        dir.path(),
        "for i in $(seq 1 80); do printf 'step-%03d %0120d\\n' \"$i\" 0; done; sleep 0.8; echo FINAL_MARKER",
    );

    // Wait until the initial burst is captured so the bounded-tail assertion is deterministic.
    let burst_deadline = Instant::now() + Duration::from_secs(5);
    while registry
        .summary(&pid)
        .is_some_and(|summary| summary.buffered_lines == 0 && summary.status == ProcessStatus::Running)
        && Instant::now() < burst_deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // First wait times out early while the job is still running and keeps the tail within a small budget.
    {
        let mut handle = registry.wait_handle(&pid).unwrap();
        let started = Instant::now();
        let wake = tokio::select! {
            _ = handle.wait_exited() => ShellWakeReason::Exited,
            _ = tokio::time::sleep(Duration::from_millis(250)) => ShellWakeReason::Timeout,
        };
        assert_eq!(wake, ShellWakeReason::Timeout);
        let snap = handle.collect_snapshot(wake, Some(1024), started.elapsed().as_millis() as u64);
        assert_eq!(snap.wake_reason, ShellWakeReason::Timeout);
        assert_eq!(snap.read.status, ProcessStatus::Running);
        assert!(
            snap.omitted_events > 0,
            "expected earlier chatter to be omitted from bounded tail (total_unread={}, events={})",
            snap.total_unread_events,
            snap.read.events.len()
        );
        let tail: String = snap.read.events.iter().map(|e| e.line.as_str()).collect();
        assert!(
            tail.contains("step-080") || tail.contains("step-07"),
            "expected latest progress lines in tail, got: {tail}"
        );
    }

    // Second wait observes natural completion after the first timeout.
    let mut handle = registry.wait_handle(&pid).unwrap();
    tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
        .await
        .expect("process should finish");
    let snap = handle.collect_snapshot(ShellWakeReason::Exited, None, 0);
    assert_eq!(snap.wake_reason, ShellWakeReason::Exited);
    assert_eq!(snap.read.status, ProcessStatus::Exited);
    let tail: String = snap.read.events.iter().map(|e| e.line.as_str()).collect();
    assert!(
        tail.contains("FINAL_MARKER"),
        "expected final marker after completion, got: {tail}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_waiter_replays_suppressed_completion_notification() {
    let dir = tempfile::tempdir().unwrap();
    let listener = Arc::new(RecordingListener::default());
    let registry = MonitorRegistry::from_handle(tokio::runtime::Handle::current())
        .with_monitor_listener(listener.clone());

    let pid = start_bg(&registry, dir.path(), "sleep 0.1; echo hello_after_cancel");
    let mut handle = registry.wait_handle(&pid).unwrap();
    tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
        .await
        .expect("process should exit");

    // Process exited while handle was active, so initial notification was suppressed.
    assert_eq!(listener.notify_count.load(Ordering::SeqCst), 0);

    // Dropping the handle without calling collect_snapshot (simulating cancellation)
    // must replay the completion notification so it is never lost.
    drop(handle);
    assert_eq!(listener.notify_count.load(Ordering::SeqCst), 1);

    // Inline tail helper should also expose the process's recent output.
    let tail = registry.recent_output_tail(&pid, 2048).unwrap_or_default();
    assert!(
        tail.contains("hello_after_cancel"),
        "expected recent_output_tail to contain output, got: {tail}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_wait_supports_timeout_screen_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(TerminalRegistry::default());
    let owner = TerminalOwner {
        workspace: dir.path().to_path_buf(),
        session_id: Some(7),
    };
    let params = TerminalStartParams {
        output: None,
        process_id: None,
        owner: owner.clone(),
        command: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo PTY_READY; sleep 0.4; echo PTY_DONE".into(),
        ],
        display_command: "pty wait test".into(),
        description: "pty wait test".into(),
        workdir: dir.path().to_path_buf(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
        timeout_ms: Some(15_000),
    };
    let worker = registry.clone();
    let started = tokio::task::spawn_blocking(move || worker.start(params, 50))
        .await
        .unwrap()
        .unwrap();
    let pid = started.summary.process_id;

    // Short timeout snapshot keeps PTY alive and includes screen.
    let mut handle = registry.wait_handle(&pid, &owner).unwrap();
    let wake = tokio::select! {
        _ = handle.wait_exited() => ShellWakeReason::Exited,
        _ = tokio::time::sleep(Duration::from_millis(120)) => ShellWakeReason::Timeout,
    };
    assert_eq!(wake, ShellWakeReason::Timeout);
    let mid = handle.collect_snapshot(wake, None, true, 120);
    assert_eq!(mid.read.summary.status, ProcessStatus::Running);
    assert!(
        mid.read.screen.text.contains("PTY_READY") || mid.read.output.contains("PTY_READY"),
        "expected PTY_READY in screen or output"
    );

    // Subsequent wait wakes cleanly on PTY exit.
    tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
        .await
        .expect("pty should exit");
    let done = handle.collect_snapshot(ShellWakeReason::Exited, None, false, 300);
    assert_eq!(done.wake_reason, ShellWakeReason::Exited);
    assert_eq!(done.read.summary.status, ProcessStatus::Exited);
    assert_eq!(done.read.summary.exit_code, Some(0));
    assert!(
        done.read.output.contains("PTY_DONE"),
        "expected PTY_DONE in output, got: {}",
        done.read.output
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_handle_wait_for_queued_user_input_wakes_on_steer() {
    let dir = tempfile::tempdir().unwrap();
    let database_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("steer_wait.db").display()
    );
    let runtime = agena_storage_sqlite::open_kernel_runtime(&database_url)
        .await
        .unwrap();
    let workspace = runtime
        .workspaces
        .create(dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let kernel = runtime.ports;
    let session = kernel
        .sessions
        .create(RequestId::new(), workspace.id, "steer wait".into())
        .await
        .unwrap()
        .value
        .id;
    let first_exec = kernel
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "start long job".into(),
            }]),
        )
        .await
        .unwrap()
        .value;
    let attempt = kernel
        .executor
        .claim(RequestId::new(), session, first_exec.id)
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
                call_id: "wait-1".into(),
                name: "shell.wait".into(),
                input: serde_json::json!({"process_id": "proc_1"}),
            },
        )
        .await
        .unwrap()
        .value;

    let waiter = tokio::spawn(async move { tool.wait_for_queued_user_input().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished(), "waiter should block before user steer");

    kernel
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "actually stop and check something else".into(),
            }]),
        )
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .expect("waiter should wake immediately on queued user input")
        .unwrap()
        .unwrap();
}
