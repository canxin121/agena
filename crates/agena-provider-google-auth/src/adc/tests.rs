use std::{
    cell::Cell,
    env, fs,
    future::{Future, pending},
    pin::{Pin, pin},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    task::{Context, Wake},
    time::{Duration, SystemTime},
};

use super::*;

const _: fn() = || {
    fn assert_send(_: impl Send) {}
    assert_send(crate::resolve_token(false));
    assert_send(crate::access_token());
};

type SdkFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SdkError>> + Send + 'a>>;

struct TestProvider;

impl TokenProvider for TestProvider {
    fn token<'a, 'b, 'c, 'future>(
        &'a self,
        _: &'b [&'c str],
    ) -> SdkFuture<'future, Arc<gcp_auth::Token>>
    where
        'a: 'future,
        'b: 'future,
        'c: 'future,
        Self: 'future,
    {
        unreachable!("cache tests supply the token result at the lookup boundary")
    }

    fn project_id<'a, 'future>(&'a self) -> SdkFuture<'future, Arc<str>>
    where
        'a: 'future,
        Self: 'future,
    {
        unreachable!("ADC resolution does not read the project ID")
    }
}

fn ready<T>(future: impl Future<Output = T>) -> T {
    let Poll::Ready(result) = pin!(future).poll(&mut Context::from_waker(Waker::noop())) else {
        panic!("expected the future to finish without waiting");
    };
    result
}

fn resolved(
    provider: Provider,
    access_token: &str,
    expires_at: SystemTime,
) -> (Option<Provider>, Resolution) {
    (
        Some(provider),
        Ok(GoogleAdcToken {
            access_token: access_token.to_owned(),
            expires_at: Some(expires_at),
        }),
    )
}

async fn wait_until(released: &Cell<bool>) {
    poll_fn(|_| {
        if released.get() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

#[test]
fn reuses_provider_and_returns_current_token_expiry() {
    let cache = ProviderCache::new();
    let first_provider: Provider = Arc::new(TestProvider);
    let first_expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
    let first = ready(cache.resolve(false, async |cached| {
        assert!(cached.is_none());
        resolved(first_provider.clone(), "first-test-token", first_expiry)
    }))
    .unwrap();
    assert_eq!(first.access_token, "first-test-token");
    assert_eq!(first.expires_at, Some(first_expiry));
    assert!(!format!("{first:?}").contains(&first.access_token));

    let next_expiry = first_expiry + Duration::from_secs(3600);
    let next = ready(cache.resolve(false, async |cached| {
        let provider = cached.expect("the first provider should still be cached");
        assert!(Arc::ptr_eq(&provider, &first_provider));
        resolved(provider, "rotated-test-token", next_expiry)
    }))
    .unwrap();
    assert_eq!(next.access_token, "rotated-test-token");
    assert_eq!(next.expires_at, Some(next_expiry));

    for force in [true, false] {
        if !force {
            cache.invalidate();
        }
        let refreshed = ready(cache.resolve(force, async |cached| {
            assert!(cached.is_none());
            resolved(Arc::new(TestProvider), "fresh-test-token", next_expiry)
        }))
        .unwrap();
        assert_eq!(refreshed.access_token, "fresh-test-token");
    }
}

#[test]
fn force_refresh_coalesces_and_discards_a_result_from_the_old_provider() {
    // A force refresh must never return a token from the provider it is replacing.
    let cache = ProviderCache::new();
    let expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
    let _ = ready(cache.resolve(false, async |_| {
        resolved(Arc::new(TestProvider), "old", expiry)
    }))
    .unwrap();

    let old_released = Cell::new(false);
    let fresh_released = Cell::new(false);
    let mut normal = pin!(cache.resolve(false, async |cached| match cached {
        Some(old) => {
            wait_until(&old_released).await;
            resolved(old, "old", expiry)
        }
        None => {
            wait_until(&fresh_released).await;
            resolved(Arc::new(TestProvider), "fresh", expiry)
        }
    }));
    let mut first_force =
        pin!(cache.resolve(true, async |_| panic!("unexpected duplicate lookup")));
    let mut second_force =
        pin!(cache.resolve(true, async |_| panic!("unexpected duplicate lookup")));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(normal.as_mut().poll(&mut cx).is_pending());
    assert!(first_force.as_mut().poll(&mut cx).is_pending());
    assert!(second_force.as_mut().poll(&mut cx).is_pending());

    old_released.set(true);
    assert!(normal.as_mut().poll(&mut cx).is_pending());
    assert!(first_force.as_mut().poll(&mut cx).is_pending());
    assert!(second_force.as_mut().poll(&mut cx).is_pending());

    fresh_released.set(true);
    for result in [ready(normal), ready(first_force), ready(second_force)] {
        assert_eq!(result.unwrap().access_token, "fresh");
    }
}

#[test]
fn invalidation_discards_initialization_already_in_progress() {
    let cache = ProviderCache::new();
    let released = Cell::new(false);
    let attempts = Cell::new(0);
    let expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
    let mut resolve = pin!(cache.resolve(false, async |cached| {
        assert!(cached.is_none());
        attempts.set(attempts.get() + 1);
        let token = if attempts.get() == 1 {
            wait_until(&released).await;
            "discarded"
        } else {
            "fresh"
        };
        resolved(Arc::new(TestProvider), token, expiry)
    }));
    assert!(
        resolve
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    cache.invalidate();
    released.set(true);
    assert_eq!(ready(resolve).unwrap().access_token, "fresh");
    assert_eq!(attempts.get(), 2);
}

#[test]
fn concurrent_callers_share_failure_and_the_next_call_can_retry() {
    let cache = ProviderCache::new();
    let released = Cell::new(false);
    let mut leader = pin!(cache.resolve(false, async |cached| {
        assert!(cached.is_none());
        wait_until(&released).await;
        (None, Err(token_error(503, false)))
    }));
    let mut follower = pin!(cache.resolve(false, async |_| panic!("unexpected duplicate lookup")));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(leader.as_mut().poll(&mut cx).is_pending());
    assert!(follower.as_mut().poll(&mut cx).is_pending());

    released.set(true);
    let error = ready(leader).unwrap_err();
    let shared_error = ready(follower).unwrap_err();
    assert!(error.is_retryable());
    assert_eq!(shared_error.kind, error.kind);
    assert_eq!(shared_error.to_string(), error.to_string());

    let retry = ready(cache.resolve(false, async |cached| {
        assert!(cached.is_none());
        resolved(Arc::new(TestProvider), "retried", SystemTime::UNIX_EPOCH)
    }));
    assert_eq!(retry.unwrap().access_token, "retried");
}

#[test]
fn retains_a_provider_after_its_token_request_fails() {
    let cache = ProviderCache::new();
    let provider: Provider = Arc::new(TestProvider);
    let error = ready(cache.resolve(false, async |_| {
        (Some(provider.clone()), Err(token_error(503, false)))
    }))
    .unwrap_err();
    assert!(error.is_retryable());

    let retry = ready(cache.resolve(false, async |cached| {
        let cached = cached.expect("the successfully initialized provider should be reused");
        assert!(Arc::ptr_eq(&cached, &provider));
        resolved(cached, "retried", SystemTime::UNIX_EPOCH)
    }));
    assert_eq!(retry.unwrap().access_token, "retried");
}

#[test]
fn cancelling_leader_wakes_waiters() {
    // Dropping an in-flight lookup must release the singleflight slot.
    #[derive(Default)]
    struct WakeCount(AtomicUsize);
    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let cache = ProviderCache::new();
    let mut leader = Box::pin(cache.resolve(false, async |_| pending().await));
    let mut follower = pin!(cache.resolve(false, async |cached| {
        assert!(cached.is_none());
        resolved(Arc::new(TestProvider), "recovered", SystemTime::UNIX_EPOCH)
    }));
    let count = Arc::new(WakeCount::default());
    let waker = Waker::from(count.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(leader.as_mut().poll(&mut cx).is_pending());
    assert!(follower.as_mut().poll(&mut cx).is_pending());
    assert!(follower.as_mut().poll(&mut cx).is_pending());
    drop(leader);
    assert_eq!(count.0.load(Ordering::Relaxed), 1);
    assert_eq!(ready(follower).unwrap().access_token, "recovered");
}

fn token_error(status: u16, credentials_rejected: bool) -> GoogleAdcResolvedError {
    sdk_error(
        SdkError::TokenHttpStatus {
            status,
            credentials_rejected,
        },
        "failed to obtain a Google ADC access token",
        GoogleAdcError::Token,
    )
}

#[test]
fn classifies_endpoint_statuses_and_preserves_legacy_error() {
    use GoogleAdcErrorKind::{Authentication, Other, Transient};

    for (status, credentials_rejected, expected) in [
        (400, true, Authentication),
        (400, false, Other),
        (401, false, Authentication),
        (403, false, Authentication),
        (408, false, Transient),
        (429, false, Transient),
        (500, false, Transient),
        (503, false, Transient),
    ] {
        let failure = token_error(status, credentials_rejected);
        assert_eq!(failure.kind, expected);
        assert_eq!(failure.is_authentication(), expected == Authentication);
        assert_eq!(failure.is_retryable(), expected == Transient);
        assert!(!failure.is_configuration());
        assert!(matches!(failure.error, GoogleAdcError::Token(_)));
        assert_eq!(failure.source().unwrap().to_string(), failure.to_string());
        assert!(failure.to_string().contains(&format!("HTTP {status}")));
    }
}

#[test]
fn distinguishes_missing_adc_from_endpoint_errors_during_discovery() {
    fn missing_file() -> SdkError {
        SdkError::Io(
            "failed to open application credentials file",
            io::ErrorKind::NotFound.into(),
        )
    }
    fn transport(kind: io::ErrorKind) -> SdkError {
        SdkError::Other("HTTP request failed", Box::new(io::Error::from(kind)))
    }
    fn discover(metadata: SdkError, user: SdkError) -> GoogleAdcResolvedError {
        sdk_error(
            SdkError::NoAuthMethod(
                Box::new(SdkError::Io(
                    "failed to run `gcloud`",
                    io::ErrorKind::NotFound.into(),
                )),
                Box::new(metadata),
                Box::new(user),
            ),
            "failed to initialize the Google ADC provider",
            GoogleAdcError::Provider,
        )
    }

    let missing = discover(transport(io::ErrorKind::NotFound), missing_file());
    assert!(missing.is_configuration());
    assert!(
        missing
            .to_string()
            .contains("GOOGLE_APPLICATION_CREDENTIALS")
    );
    assert!(matches!(missing.error, GoogleAdcError::Provider(_)));
    assert!(discover(transport(io::ErrorKind::TimedOut), missing_file()).is_retryable());
    assert!(discover(transport(io::ErrorKind::ConnectionReset), missing_file()).is_retryable());
    assert!(
        discover(
            SdkError::TokenHttpStatus {
                status: 503,
                credentials_rejected: false
            },
            missing_file()
        )
        .is_retryable()
    );
    assert!(
        discover(
            transport(io::ErrorKind::NotFound),
            SdkError::TokenHttpStatus {
                status: 400,
                credentials_rejected: true
            }
        )
        .is_authentication()
    );
    assert_eq!(
        error_kind(&SdkError::Str("invalid private key in credentials")),
        GoogleAdcErrorKind::Authentication
    );
}

#[test]
fn detects_external_account_in_google_application_credentials() {
    const CHILD: &str = "AGENA_TEST_ADC_EXTERNAL_ACCOUNT_CHILD";
    if env::var_os(CHILD).is_some() {
        let error = ready(crate::resolve_token(false)).unwrap_err();
        assert!(error.is_configuration());
        assert!(error.to_string().contains("Workload Identity Federation"));
        assert!(error.to_string().contains("GOOGLE_APPLICATION_CREDENTIALS"));
        assert!(
            matches!(ready(crate::access_token()), Err(GoogleAdcError::Provider(message)) if message.contains("external_account"))
        );
        return;
    }

    // Set the credentials environment only in a fresh test process.
    let directory = env::temp_dir().join(format!(
        "agena-adc-test-{}-{}",
        std::process::id(),
        SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos(),
    ));
    fs::create_dir(&directory).unwrap();
    let path = directory.join("credentials.json");
    fs::write(
        &path,
        r#"{"type":"external_account","credential_source":{"file":"unused"}}"#,
    )
    .unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "adc::tests::detects_external_account_in_google_application_credentials",
        ])
        .env_clear()
        .env(CHILD, "1")
        .env("GOOGLE_APPLICATION_CREDENTIALS", path)
        .current_dir(&directory)
        .output();
    fs::remove_dir_all(directory).unwrap();
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}
