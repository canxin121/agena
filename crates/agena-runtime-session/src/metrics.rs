//! Lightweight process-local runtime metrics shared by composition adapters.

use portable_atomic::AtomicU64;
use std::sync::atomic::Ordering;

/// Total number of model provider completion calls recorded since process start.
pub static PROVIDER_CALLS_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Total number of failed model provider calls recorded since process start.
pub static PROVIDER_CALLS_ERROR: AtomicU64 = AtomicU64::new(0);
/// Total number of provider streaming responses initiated since process start.
pub static PROVIDER_STREAM_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Total number of tool executions recorded since process start.
pub static TOOL_EXECUTIONS_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Total number of failed tool executions recorded since process start.
pub static TOOL_EXECUTIONS_ERROR: AtomicU64 = AtomicU64::new(0);
/// Current number of active in-flight sessions.
pub static SESSION_ACTIVE: AtomicU64 = AtomicU64::new(0);

/// Increments total provider call counters and error counters when `success` is `false`.
pub fn record_provider_call(success: bool) {
    PROVIDER_CALLS_TOTAL.fetch_add(1, Ordering::Relaxed);
    if !success {
        PROVIDER_CALLS_ERROR.fetch_add(1, Ordering::Relaxed);
    }
}
/// Increments the provider streaming call counter.
pub fn record_provider_stream() {
    PROVIDER_STREAM_TOTAL.fetch_add(1, Ordering::Relaxed);
}
/// Increments total tool execution counters and error counters when `success` is `false`.
pub fn record_tool_execution(success: bool) {
    TOOL_EXECUTIONS_TOTAL.fetch_add(1, Ordering::Relaxed);
    if !success {
        TOOL_EXECUTIONS_ERROR.fetch_add(1, Ordering::Relaxed);
    }
}
/// Increments the active session gauge when a session run starts.
pub fn session_started() {
    SESSION_ACTIVE.fetch_add(1, Ordering::Relaxed);
}
/// Decrements the active session gauge when a session run finishes.
pub fn session_finished() {
    let _ = SESSION_ACTIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_sub(1))
    });
}

#[derive(Debug, Clone, Copy, Default)]
/// Snapshot of runtime metrics.
pub struct RuntimeMetricsSnapshot {
    pub provider_calls_total: u64,
    pub provider_calls_error: u64,
    pub provider_stream_total: u64,
    pub tool_executions_total: u64,
    pub tool_executions_error: u64,
    pub session_active: u64,
}

/// Captures a point-in-time `RuntimeMetricsSnapshot` of all atomic runtime counters.
pub fn runtime_metrics_snapshot() -> RuntimeMetricsSnapshot {
    RuntimeMetricsSnapshot {
        provider_calls_total: PROVIDER_CALLS_TOTAL.load(Ordering::Relaxed),
        provider_calls_error: PROVIDER_CALLS_ERROR.load(Ordering::Relaxed),
        provider_stream_total: PROVIDER_STREAM_TOTAL.load(Ordering::Relaxed),
        tool_executions_total: TOOL_EXECUTIONS_TOTAL.load(Ordering::Relaxed),
        tool_executions_error: TOOL_EXECUTIONS_ERROR.load(Ordering::Relaxed),
        session_active: SESSION_ACTIVE.load(Ordering::Relaxed),
    }
}
