use std::{future::Future, sync::Arc};

use agena_domain::{ContentInput, DocumentMutation};
use agena_mcp_client::{
    McpProgressUpdate,
    protocol::{Task, TaskStatus},
};
use agena_plugin_host::sdk::{ToolStreamChunk, ToolStreamSink};
use tokio::sync::watch;

use super::output::excerpt;

// Both MCP notification sources update the same transcript block. One watch
// slot keeps the newest mutation while a previous chunk is in flight.
pub(super) fn channel() -> (
    watch::Sender<Option<DocumentMutation>>,
    watch::Receiver<Option<DocumentMutation>>,
) {
    watch::channel(None)
}

pub(super) fn task_progress(
    sender: &watch::Sender<Option<DocumentMutation>>,
    step: u64,
    task: &Task,
) {
    let fallback = match task.status {
        TaskStatus::InputRequired => "MCP task needs input",
        TaskStatus::Completed => "MCP task completed",
        TaskStatus::Failed => "MCP task failed",
        TaskStatus::Cancelled => "MCP task cancelled",
        _ => "MCP task running",
    };
    publish(
        sender,
        phase(task.status_message.as_deref(), fallback),
        step,
        None,
        Some("updates".into()),
    );
}

pub(super) fn notifications(
    sender: watch::Sender<Option<DocumentMutation>>,
) -> Arc<dyn Fn(McpProgressUpdate) + Send + Sync> {
    Arc::new(move |update| {
        let (completed, total, unit) = normalize_mcp_progress(update.progress, update.total);
        publish(
            &sender,
            phase(update.message.as_deref(), "MCP tool running"),
            completed,
            total,
            unit,
        );
    })
}

fn phase(message: Option<&str>, fallback: &str) -> String {
    excerpt(
        message
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback),
        256,
    )
}

fn publish(
    sender: &watch::Sender<Option<DocumentMutation>>,
    phase: String,
    completed: u64,
    total: Option<u64>,
    unit: Option<String>,
) {
    let _ = sender.send(Some(DocumentMutation::Progress {
        block_id: "mcp-progress".into(),
        phase,
        completed,
        total,
        unit,
    }));
}

pub(super) async fn stream<T>(
    sink: &ToolStreamSink,
    mut updates: watch::Receiver<Option<DocumentMutation>>,
    call: impl Future<Output = T>,
) -> T {
    let forward = async {
        while updates.changed().await.is_ok() {
            let event = updates.borrow_and_update().clone();
            if let Some(event) = event {
                sink.chunk(ToolStreamChunk {
                    stream_id: sink.stream_id().to_owned(),
                    payload: ContentInput::Structured { event },
                })
                .await;
            }
        }
    };
    tokio::pin!(call);
    tokio::select! {
        biased;
        result = &mut call => result,
        () = forward => call.await,
    }
}

fn normalize_mcp_progress(progress: f64, total: Option<f64>) -> (u64, Option<u64>, Option<String>) {
    let safe_progress = if progress.is_finite() && progress > 0.0 {
        progress
    } else {
        0.0
    };
    let safe_total = total.filter(|value| value.is_finite() && *value > 0.0);
    if let Some(total_value) = safe_total {
        if total_value <= 1.0 && safe_progress <= 1.0 {
            let pct = (safe_progress / total_value * 100.0)
                .round()
                .clamp(0.0, 100.0) as u64;
            return (pct, Some(100), Some("%".into()));
        }
        let completed = safe_progress.round() as u64;
        let total_u64 = (total_value.round() as u64).max(completed);
        return (completed, Some(total_u64), None);
    }
    (safe_progress.round() as u64, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn progress_coalesces_and_a_full_sink_cannot_delay_completion() {
        let (sender, mut updates) = channel();
        for step in 0..10_000 {
            publish(&sender, "Working".into(), step, None, None);
        }
        assert!(matches!(
            updates.borrow_and_update().as_ref(),
            Some(DocumentMutation::Progress { block_id, completed: 9_999, .. })
                if block_id == "mcp-progress"
        ));
        assert!(!updates.has_changed().unwrap());

        let (tx, mut chunks) = mpsc::channel(1);
        let sink = ToolStreamSink::new("stream".into(), tx);
        sink.text("occupy the only slot").await;
        publish(&sender, "Working".into(), 10_000, None, None);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            stream(&sink, updates, async {
                tokio::task::yield_now().await;
                42
            }),
        )
        .await
        .unwrap();
        assert_eq!(result, 42);
        assert!(matches!(
            chunks.try_recv().unwrap().payload,
            ContentInput::Text { .. }
        ));
        assert!(chunks.try_recv().is_err());
    }
}
