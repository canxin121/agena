use std::{
    future::poll_fn,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
    time::{Duration, Instant, SystemTime},
};

use crate::{AwsCredentials, BedrockCredentialProviderError};

type CredentialResult = Result<AwsCredentials, BedrockCredentialProviderError>;
const EXPIRYLESS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(super) struct CredentialCache(Mutex<CacheState>);

#[derive(Default)]
struct CacheState {
    credentials: Option<CachedCredentials>,
    refresh: Option<Arc<Refresh>>,
}

struct CachedCredentials {
    credentials: AwsCredentials,
    cache_expires_at: Instant,
}

impl CachedCredentials {
    fn is_fresh(&self) -> bool {
        self.credentials.expiry().map_or_else(
            || self.cache_expires_at > Instant::now(),
            |expiry| expiry > SystemTime::now(),
        )
    }
}

impl CredentialCache {
    pub(super) async fn resolve(
        &self,
        force_refresh: bool,
        fetch: impl Future<Output = CredentialResult> + Send,
    ) -> CredentialResult {
        let in_flight = {
            let mut state = self.0.lock().expect("Bedrock credential cache poisoned");
            if let Some(refresh) = &state.refresh {
                Some(refresh.clone())
            } else {
                if !force_refresh
                    && let Some(credentials) = &state.credentials
                    && credentials.is_fresh()
                {
                    return Ok(credentials.credentials.clone());
                }
                state.credentials = None;
                state.refresh = Some(Arc::new(Refresh(Mutex::new(RefreshState::Pending(
                    Vec::new(),
                )))));
                None
            }
        };
        if let Some(refresh) = in_flight {
            return refresh.wait().await;
        }

        let mut leader = RefreshLeader {
            cache: self,
            finished: false,
        };
        let result = fetch.await.and_then(|credentials| {
            if is_valid(&credentials) {
                Ok(credentials)
            } else {
                Err(BedrockCredentialProviderError::Authentication(
                    "AWS credential provider chain returned expired credentials".to_owned(),
                ))
            }
        });
        leader.publish(&result);
        result
    }
}

fn is_valid(credentials: &AwsCredentials) -> bool {
    credentials
        .expiry()
        .is_none_or(|expiry| expiry > SystemTime::now())
}

struct Refresh(Mutex<RefreshState>);

enum RefreshState {
    Pending(Vec<Waker>),
    Complete(CredentialResult),
}

impl Refresh {
    async fn wait(&self) -> CredentialResult {
        poll_fn(|cx| {
            let mut state = self.0.lock().expect("Bedrock credential refresh poisoned");
            match &mut *state {
                RefreshState::Complete(result) => Poll::Ready(result.clone()),
                RefreshState::Pending(waiters) => {
                    if !waiters.iter().any(|waker| waker.will_wake(cx.waker())) {
                        waiters.push(cx.waker().clone());
                    }
                    Poll::Pending
                }
            }
        })
        .await
    }

    fn complete(&self, result: CredentialResult) {
        let pending = std::mem::replace(
            &mut *self.0.lock().expect("Bedrock credential refresh poisoned"),
            RefreshState::Complete(result),
        );
        let RefreshState::Pending(waiters) = pending else {
            unreachable!("each refresh has one leader");
        };
        for waker in waiters {
            waker.wake();
        }
    }
}

/// Publish the same outcome to waiters if the task driving a refresh is dropped.
struct RefreshLeader<'a> {
    cache: &'a CredentialCache,
    finished: bool,
}

impl RefreshLeader<'_> {
    fn publish(&mut self, result: &CredentialResult) {
        let refresh = {
            let mut state = self
                .cache
                .0
                .lock()
                .expect("Bedrock credential cache poisoned");
            state.credentials = result.as_ref().ok().map(|credentials| CachedCredentials {
                credentials: credentials.clone(),
                cache_expires_at: Instant::now() + EXPIRYLESS_CACHE_TTL,
            });
            state.refresh.take().expect("the leader owns this refresh")
        };
        self.finished = true;
        refresh.complete(result.clone());
    }
}

impl Drop for RefreshLeader<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.publish(&Err(BedrockCredentialProviderError::Transient(
                "AWS credential refresh was cancelled".to_owned(),
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::atomic::{AtomicBool, Ordering},
        task::{Context, Wake},
        time::UNIX_EPOCH,
    };

    use super::*;

    fn temporary_credentials(key: &str, expiry: SystemTime) -> AwsCredentials {
        AwsCredentials::new(
            key,
            "test-secret",
            Some("test-token".into()),
            Some(expiry),
            "test",
        )
    }

    fn resolve_ready(future: impl Future<Output = CredentialResult>) -> CredentialResult {
        let Poll::Ready(result) = pin!(future).poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("credential resolution should be ready");
        };
        result
    }

    #[test]
    fn valid_credentials_are_cached_and_forced_refresh_replaces_them() {
        let cache = CredentialCache::default();
        let expiry = SystemTime::now() + Duration::from_secs(600);
        for (force, key) in [(false, "first"), (true, "refreshed")] {
            resolve_ready(cache.resolve(force, async { Ok(temporary_credentials(key, expiry)) }))
                .unwrap();
            let cached = resolve_ready(cache.resolve(false, async {
                panic!("valid credentials should be cached");
            }))
            .unwrap();
            assert_eq!(cached.access_key_id(), key);
            assert_eq!(cached.expiry(), Some(expiry));
        }
    }

    #[test]
    fn credentials_without_expiry_refresh_after_the_cache_ttl() {
        let cache = CredentialCache::default();
        let resolve_profile = |key| async move {
            Ok(AwsCredentials::new(
                key,
                "profile-secret",
                None,
                None,
                "test",
            ))
        };
        let original = resolve_ready(cache.resolve(false, resolve_profile("old-key"))).unwrap();
        assert_eq!(original.expiry(), None);
        let cached = resolve_ready(cache.resolve(false, async {
            panic!("recently resolved profile credentials should be cached");
        }))
        .unwrap();
        assert_eq!(cached.access_key_id(), "old-key");

        cache
            .0
            .lock()
            .unwrap()
            .credentials
            .as_mut()
            .unwrap()
            .cache_expires_at = Instant::now();
        let rotated = resolve_ready(cache.resolve(false, resolve_profile("new-key"))).unwrap();
        assert_eq!(rotated.access_key_id(), "new-key");
        assert_eq!(rotated.expiry(), None);
    }

    #[test]
    fn expired_credentials_refresh_and_expired_results_fail() {
        let cache = CredentialCache::default();
        let expired = temporary_credentials("expired", UNIX_EPOCH);
        cache.0.lock().unwrap().credentials = Some(CachedCredentials {
            credentials: expired.clone(),
            cache_expires_at: Instant::now(),
        });
        let result = resolve_ready(cache.resolve(false, async { Ok(expired) }));
        assert!(matches!(
            result,
            Err(BedrockCredentialProviderError::Authentication(detail)) if detail.contains("expired")
        ));
        let current = temporary_credentials("new", SystemTime::now() + Duration::from_secs(600));
        let result = resolve_ready(cache.resolve(false, async { Ok(current) })).unwrap();
        assert_eq!(result.access_key_id(), "new");
    }

    #[derive(Default)]
    struct Notified(AtomicBool);

    impl Wake for Notified {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn concurrent_forced_refreshes_share_the_failure_and_wake() {
        let cache = CredentialCache::default();
        let mut leader = pin!(cache.resolve(true, {
            let mut polled = false;
            poll_fn(move |cx| {
                if polled {
                    Poll::Ready(Err(BedrockCredentialProviderError::Transient(
                        "STS 503".into(),
                    )))
                } else {
                    polled = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
        }));
        let mut follower = pin!(cache.resolve(true, async {
            panic!("concurrent forced refresh must join the pending one");
        }));
        let notified = Arc::new(Notified::default());
        let waker = Waker::from(notified.clone());
        let mut leader_context = Context::from_waker(Waker::noop());
        let mut follower_context = Context::from_waker(&waker);
        assert!(leader.as_mut().poll(&mut leader_context).is_pending());
        assert!(follower.as_mut().poll(&mut follower_context).is_pending());
        assert!(matches!(
            leader.as_mut().poll(&mut leader_context),
            Poll::Ready(Err(BedrockCredentialProviderError::Transient(detail))) if detail == "STS 503"
        ));
        assert!(notified.0.load(Ordering::Relaxed));
        assert!(matches!(
            follower.as_mut().poll(&mut follower_context),
            Poll::Ready(Err(BedrockCredentialProviderError::Transient(detail))) if detail == "STS 503"
        ));
    }

    #[test]
    fn cancelling_the_leader_releases_waiters_and_allows_retry() {
        let cache = CredentialCache::default();
        let mut leader = Box::pin(cache.resolve(false, std::future::pending()));
        let mut follower = pin!(cache.resolve(false, async {
            panic!("concurrent resolution must join the pending one");
        }));
        let notified = Arc::new(Notified::default());
        let waker = Waker::from(notified.clone());
        let mut follower_context = Context::from_waker(&waker);
        assert!(
            leader
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert!(follower.as_mut().poll(&mut follower_context).is_pending());
        drop(leader);
        assert!(notified.0.load(Ordering::Relaxed));
        assert!(matches!(
            follower.as_mut().poll(&mut follower_context),
            Poll::Ready(Err(BedrockCredentialProviderError::Transient(detail))) if detail.contains("cancelled")
        ));
        let credentials = resolve_ready(cache.resolve(false, async {
            Ok(temporary_credentials(
                "after-cancellation",
                SystemTime::now() + Duration::from_secs(600),
            ))
        }))
        .unwrap();
        assert_eq!(credentials.access_key_id(), "after-cancellation");
    }
}
