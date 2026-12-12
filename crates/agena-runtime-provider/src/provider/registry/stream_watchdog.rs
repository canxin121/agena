//! Per-attempt provider stream timeout watchdog (`first_event_timeout` + `idle_timeout`).
//!
//! Guards each physical streaming attempt against two common stall modes without
//! capping the total duration of an actively streaming completion:
//! - `first_event_timeout`: provider accepted the HTTP connection but never emits stream activity.
//! - `idle_timeout`: stream stalls mid-response between consecutive stream events/chunks.

use std::future::Future;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

use crate::ProviderError;
use agena_provider::ProviderErrorKind;

pub(crate) const DEFAULT_FIRST_EVENT_TIMEOUT_MS: u64 = 60_000;
pub(crate) const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 90_000;
pub(crate) const DEFAULT_RESUME_STALL_TIMEOUT_MS: u64 = 20_000;
pub(crate) const FIRST_EVENT_TIMEOUT_ENV: &str = "AGENA_LLM_FIRST_EVENT_TIMEOUT_MS";
pub(crate) const STREAM_IDLE_TIMEOUT_ENV: &str = "AGENA_LLM_STREAM_IDLE_TIMEOUT_MS";
pub(crate) const RESUME_STALL_TIMEOUT_ENV: &str = "AGENA_LLM_RESUME_STALL_MS";
/// Wall-clock jump over monotonic clock that indicates host sleep/suspend resume.
const SYSTEM_RESUME_CLOCK_JUMP_THRESHOLD: Duration = Duration::from_secs(30);

tokio::task_local! {
    static STREAM_ACTIVITY: Arc<StreamActivity>;
}

/// Lock-free wire-level progress tracker for one streaming provider attempt.
///
/// Adapters that buffer incremental wire frames before yielding a semantic
/// [`CompletionStreamEvent`](agena_provider::CompletionStreamEvent) (for
/// example OpenAI Responses `function_call_arguments.delta`, Bedrock Converse
/// tool input deltas, or SSE progress/keepalive frames) call
/// [`record_stream_activity`] so the watchdog measures genuine transport
/// inactivity rather than semantic buffering duration.
pub(crate) struct StreamActivity {
    started: tokio::time::Instant,
    /// Elapsed milliseconds since `started` plus 1 (`0` means no progress yet).
    last_progress_ms_plus_one: AtomicU64,
}

impl StreamActivity {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            started: tokio::time::Instant::now(),
            last_progress_ms_plus_one: AtomicU64::new(0),
        })
    }

    pub(crate) fn record(&self) {
        let elapsed_ms = self
            .started
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64;
        self.last_progress_ms_plus_one
            .fetch_max(elapsed_ms + 1, Ordering::Relaxed);
    }

    pub(crate) fn last_progress(&self) -> Option<tokio::time::Instant> {
        let raw = self.last_progress_ms_plus_one.load(Ordering::Relaxed);
        raw.checked_sub(1)
            .map(|ms| self.started + Duration::from_millis(ms))
    }
}

pub(crate) async fn scope_stream_activity<F>(activity: Arc<StreamActivity>, future: F) -> F::Output
where
    F: Future,
{
    STREAM_ACTIVITY.scope(activity, future).await
}

pub(crate) fn current_stream_activity() -> Option<Arc<StreamActivity>> {
    STREAM_ACTIVITY.try_with(Arc::clone).ok()
}

/// Records wire-level progress on the currently executing provider stream
/// attempt so the stream watchdog does not treat active buffered streaming as
/// an idle stall.
pub fn record_stream_activity() {
    let _ = STREAM_ACTIVITY.try_with(|activity| activity.record());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamWatchdogConfig {
    /// `None` disables the first-event timeout.
    pub(crate) first_event_timeout: Option<Duration>,
    /// `None` disables the inter-event idle timeout.
    pub(crate) idle_timeout: Option<Duration>,
    /// Tighter timeout applied after detecting a system sleep/resume clock jump.
    pub(crate) resume_stall_timeout: Option<Duration>,
}

impl Default for StreamWatchdogConfig {
    fn default() -> Self {
        Self {
            first_event_timeout: Some(Duration::from_millis(DEFAULT_FIRST_EVENT_TIMEOUT_MS)),
            idle_timeout: Some(Duration::from_millis(DEFAULT_STREAM_IDLE_TIMEOUT_MS)),
            resume_stall_timeout: Some(Duration::from_millis(DEFAULT_RESUME_STALL_TIMEOUT_MS)),
        }
    }
}

/// Cross-platform system sleep/resume detector comparing wall-clock (`SystemTime`)
/// progression against monotonic (`Instant`) progression.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SystemResumeTracker {
    last_monotonic: Instant,
    last_wall: SystemTime,
}

impl SystemResumeTracker {
    pub(crate) fn now() -> Self {
        Self {
            last_monotonic: Instant::now(),
            last_wall: SystemTime::now(),
        }
    }

    pub(crate) fn detect_resume(&mut self) -> bool {
        let now_mono = Instant::now();
        let now_wall = SystemTime::now();
        let mono_elapsed = now_mono.saturating_duration_since(self.last_monotonic);
        let wall_elapsed = now_wall
            .duration_since(self.last_wall)
            .unwrap_or(Duration::ZERO);
        self.last_monotonic = now_mono;
        self.last_wall = now_wall;
        Self::is_resume_jump(mono_elapsed, wall_elapsed)
    }

    pub(crate) fn is_resume_jump(mono_elapsed: Duration, wall_elapsed: Duration) -> bool {
        wall_elapsed.saturating_sub(mono_elapsed) >= SYSTEM_RESUME_CLOCK_JUMP_THRESHOLD
    }
}

fn parse_env_timeout(raw: Option<&str>, default_timeout: Option<Duration>) -> Option<Duration> {
    match raw.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(ms) => Some(Duration::from_millis(ms)),
        None => default_timeout.filter(|timeout| !timeout.is_zero()),
    }
}

fn resolve_stream_watchdog_config_from_values(
    first: Option<&str>,
    idle: Option<&str>,
    resume: Option<&str>,
    provider_request_timeout: Option<Duration>,
) -> StreamWatchdogConfig {
    let provider_timeout = provider_request_timeout.filter(|timeout| !timeout.is_zero());
    let default_first =
        provider_timeout.or_else(|| Some(Duration::from_millis(DEFAULT_FIRST_EVENT_TIMEOUT_MS)));
    let default_idle =
        provider_timeout.or_else(|| Some(Duration::from_millis(DEFAULT_STREAM_IDLE_TIMEOUT_MS)));
    let default_resume = Some(Duration::from_millis(DEFAULT_RESUME_STALL_TIMEOUT_MS));
    StreamWatchdogConfig {
        first_event_timeout: parse_env_timeout(first, default_first),
        idle_timeout: parse_env_timeout(idle, default_idle),
        resume_stall_timeout: parse_env_timeout(resume, default_resume),
    }
}

pub(crate) fn resolve_stream_watchdog_config(
    provider_request_timeout: Option<Duration>,
) -> StreamWatchdogConfig {
    let first = std::env::var(FIRST_EVENT_TIMEOUT_ENV).ok();
    let idle = std::env::var(STREAM_IDLE_TIMEOUT_ENV).ok();
    let resume = std::env::var(RESUME_STALL_TIMEOUT_ENV).ok();
    resolve_stream_watchdog_config_from_values(
        first.as_deref(),
        idle.as_deref(),
        resume.as_deref(),
        provider_request_timeout,
    )
}

impl StreamWatchdogConfig {
    pub(crate) fn timeout_for(&self, saw_first_event: bool) -> Option<Duration> {
        if saw_first_event {
            self.idle_timeout
        } else {
            self.first_event_timeout
        }
    }

    pub(crate) fn timeout_with_resume(
        &self,
        saw_first_event: bool,
        resumed: bool,
    ) -> (Option<Duration>, bool) {
        let base = self.timeout_for(saw_first_event);
        if !resumed {
            return (base, false);
        }
        match (base, self.resume_stall_timeout) {
            (Some(b), Some(r)) if r < b => (Some(r), true),
            (None, Some(r)) => (Some(r), true),
            _ => (base, false),
        }
    }
}

/// Awaits `future` bounded by an optional watchdog timeout, returning a retryable
/// `ProviderErrorKind::Timeout` if the stream stalls without wire-level progress.
pub(crate) async fn await_with_watchdog<F, T>(
    provider_id: &str,
    saw_first_event: bool,
    timeout: Option<Duration>,
    activity: Option<&StreamActivity>,
    future: F,
) -> Result<T, ProviderError>
where
    F: Future<Output = T>,
{
    let Some(limit) = timeout else {
        return Ok(future.await);
    };
    tokio::pin!(future);
    let mut deadline = tokio::time::Instant::now() + limit;
    loop {
        match tokio::time::timeout_at(deadline, &mut future).await {
            Ok(value) => return Ok(value),
            Err(_) => {
                if let Some(last) = activity.and_then(StreamActivity::last_progress) {
                    let now = tokio::time::Instant::now();
                    let next_deadline = last + limit;
                    if next_deadline > now {
                        deadline = next_deadline;
                        continue;
                    }
                }
                let phase = if saw_first_event {
                    "between stream events (idle)"
                } else {
                    "waiting for first stream event"
                };
                return Err(ProviderError::classified(
                    provider_id,
                    ProviderErrorKind::Timeout,
                    format!(
                        "LLM stream timed out {} after {}ms",
                        phase,
                        limit.as_millis()
                    ),
                    true,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_timeout_supports_zero_disable_and_fallback() {
        let default_first = Some(Duration::from_millis(60_000));
        let default_idle = Some(Duration::from_millis(90_000));
        assert_eq!(parse_env_timeout(Some("0"), default_first), None);
        assert_eq!(
            parse_env_timeout(Some("15000"), default_first),
            Some(Duration::from_millis(15_000))
        );
        assert_eq!(
            parse_env_timeout(Some("invalid"), default_first),
            Some(Duration::from_millis(60_000))
        );
        assert_eq!(
            parse_env_timeout(None, default_idle),
            Some(Duration::from_millis(90_000))
        );
    }

    #[test]
    fn provider_request_timeout_configures_watchdog_unless_env_overrides() {
        let configured = resolve_stream_watchdog_config_from_values(
            None,
            None,
            None,
            Some(Duration::from_secs(120)),
        );
        assert_eq!(
            configured.first_event_timeout,
            Some(Duration::from_secs(120))
        );
        assert_eq!(configured.idle_timeout, Some(Duration::from_secs(120)));
        assert_eq!(
            configured.resume_stall_timeout,
            Some(Duration::from_millis(DEFAULT_RESUME_STALL_TIMEOUT_MS))
        );

        let extended = resolve_stream_watchdog_config_from_values(
            None,
            None,
            None,
            Some(Duration::from_secs(300)),
        );
        assert_eq!(extended.first_event_timeout, Some(Duration::from_secs(300)));
        assert_eq!(extended.idle_timeout, Some(Duration::from_secs(300)));

        let env_override = resolve_stream_watchdog_config_from_values(
            Some("15000"),
            Some("0"),
            Some("5000"),
            Some(Duration::from_secs(300)),
        );
        assert_eq!(
            env_override.first_event_timeout,
            Some(Duration::from_secs(15))
        );
        assert_eq!(env_override.idle_timeout, None);
        assert_eq!(
            env_override.resume_stall_timeout,
            Some(Duration::from_secs(5))
        );

        let fallback = resolve_stream_watchdog_config_from_values(None, None, None, None);
        assert_eq!(
            fallback.first_event_timeout,
            Some(Duration::from_millis(DEFAULT_FIRST_EVENT_TIMEOUT_MS))
        );
        assert_eq!(
            fallback.idle_timeout,
            Some(Duration::from_millis(DEFAULT_STREAM_IDLE_TIMEOUT_MS))
        );
    }

    #[test]
    fn timeout_selection_switches_after_first_event() {
        let cfg = StreamWatchdogConfig {
            first_event_timeout: Some(Duration::from_secs(10)),
            idle_timeout: Some(Duration::from_secs(30)),
            resume_stall_timeout: Some(Duration::from_secs(20)),
        };
        assert_eq!(
            cfg.timeout_with_resume(true, true),
            (Some(Duration::from_secs(20)), true)
        );
        assert!(SystemResumeTracker::is_resume_jump(
            Duration::from_secs(1),
            Duration::from_secs(45)
        ));
        assert!(!SystemResumeTracker::is_resume_jump(
            Duration::from_secs(10),
            Duration::from_secs(12)
        ));
        assert_eq!(cfg.timeout_for(false), Some(Duration::from_secs(10)));
        assert_eq!(cfg.timeout_for(true), Some(Duration::from_secs(30)));
    }

    #[tokio::test]
    async fn watchdog_returns_retryable_timeout_error_on_stall() {
        let err = await_with_watchdog(
            "test-provider",
            true,
            Some(Duration::from_millis(15)),
            None,
            std::future::pending::<()>(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.provider_error_kind(), Some(ProviderErrorKind::Timeout));
        assert!(err.retryable());
        assert!(err.to_string().contains("idle"));
    }

    #[tokio::test]
    async fn watchdog_extends_while_wire_activity_progresses_and_times_out_when_stalled() {
        let activity = StreamActivity::new();
        let value = scope_stream_activity(
            activity.clone(),
            await_with_watchdog(
                "test-provider",
                true,
                Some(Duration::from_millis(120)),
                Some(activity.as_ref()),
                async {
                    for _ in 0..5 {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        record_stream_activity();
                    }
                    "completed-after-300ms"
                },
            ),
        )
        .await
        .expect("wire progress every 60ms must prevent a 120ms idle timeout over 300ms");
        assert_eq!(value, "completed-after-300ms");

        let stalled = StreamActivity::new();
        let err = scope_stream_activity(
            stalled.clone(),
            await_with_watchdog(
                "test-provider",
                true,
                Some(Duration::from_millis(100)),
                Some(stalled.as_ref()),
                async {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    record_stream_activity();
                    std::future::pending::<()>().await
                },
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err.provider_error_kind(), Some(ProviderErrorKind::Timeout));
        assert!(err.retryable());
    }
}
