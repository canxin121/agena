//! Per-attempt provider stream timeout watchdog (`first_event_timeout` + `idle_timeout`).
//!
//! Guards each physical streaming attempt against two common stall modes without
//! waiting for the outer multi-minute request deadline:
//! - `first_event_timeout`: provider accepted the HTTP connection but never emits the first event.
//! - `idle_timeout`: stream stalls mid-response between consecutive events.

use std::future::Future;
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

fn parse_env_timeout(raw: Option<&str>, default_ms: u64) -> Option<Duration> {
    match raw.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(ms) => Some(Duration::from_millis(ms)),
        None => (default_ms > 0).then(|| Duration::from_millis(default_ms)),
    }
}

pub(crate) fn resolve_stream_watchdog_config() -> StreamWatchdogConfig {
    let first = std::env::var(FIRST_EVENT_TIMEOUT_ENV).ok();
    let idle = std::env::var(STREAM_IDLE_TIMEOUT_ENV).ok();
    let resume = std::env::var(RESUME_STALL_TIMEOUT_ENV).ok();
    StreamWatchdogConfig {
        first_event_timeout: parse_env_timeout(first.as_deref(), DEFAULT_FIRST_EVENT_TIMEOUT_MS),
        idle_timeout: parse_env_timeout(idle.as_deref(), DEFAULT_STREAM_IDLE_TIMEOUT_MS),
        resume_stall_timeout: parse_env_timeout(resume.as_deref(), DEFAULT_RESUME_STALL_TIMEOUT_MS),
    }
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
/// `ProviderErrorKind::Timeout` if the stream stalls.
pub(crate) async fn await_with_watchdog<F, T>(
    provider_id: &str,
    saw_first_event: bool,
    timeout: Option<Duration>,
    future: F,
) -> Result<T, ProviderError>
where
    F: Future<Output = T>,
{
    let Some(limit) = timeout else {
        return Ok(future.await);
    };
    tokio::time::timeout(limit, future).await.map_err(|_| {
        let phase = if saw_first_event {
            "between stream events (idle)"
        } else {
            "waiting for first stream event"
        };
        ProviderError::classified(
            provider_id,
            ProviderErrorKind::Timeout,
            format!(
                "LLM stream timed out {} after {}ms",
                phase,
                limit.as_millis()
            ),
            true,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_timeout_supports_zero_disable_and_fallback() {
        assert_eq!(parse_env_timeout(Some("0"), 60_000), None);
        assert_eq!(
            parse_env_timeout(Some("15000"), 60_000),
            Some(Duration::from_millis(15_000))
        );
        assert_eq!(
            parse_env_timeout(Some("invalid"), 60_000),
            Some(Duration::from_millis(60_000))
        );
        assert_eq!(
            parse_env_timeout(None, 90_000),
            Some(Duration::from_millis(90_000))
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
            std::future::pending::<()>(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.provider_error_kind(), Some(ProviderErrorKind::Timeout));
        assert!(err.retryable());
        assert!(err.to_string().contains("idle"));
    }
}
