use std::{
    error::Error as StdError,
    future::{Future, poll_fn},
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Poll, Waker},
};

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

use agena_failure::diagnostic::format_error_chain_with_context;
use gcp_auth::{Error as SdkError, TokenProvider};

use crate::{GoogleAdcError, GoogleAdcErrorKind, GoogleAdcResolvedError, GoogleAdcToken};

const GOOGLE_CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
static CACHE: ProviderCache = ProviderCache::new();

type Provider = Arc<dyn TokenProvider>;
type Resolution = Result<GoogleAdcToken, GoogleAdcResolvedError>;

pub(crate) async fn resolve_token(force_refresh: bool) -> Resolution {
    CACHE.resolve(force_refresh, lookup_token).await
}

pub(crate) fn invalidate_cached_provider() {
    CACHE.invalidate();
}

async fn lookup_token(cached: Option<Provider>) -> (Option<Provider>, Resolution) {
    let provider = match cached {
        Some(provider) => provider,
        None => match gcp_auth::provider().await {
            Ok(provider) => provider,
            Err(error) => {
                return (
                    None,
                    Err(sdk_error(
                        error,
                        "failed to initialize the Google ADC provider",
                        GoogleAdcError::Provider,
                    )),
                );
            }
        },
    };

    let token = provider
        .token(&[GOOGLE_CLOUD_PLATFORM_SCOPE])
        .await
        .map(|token| GoogleAdcToken {
            access_token: token.as_str().to_owned(),
            expires_at: Some(token.expires_at().into()),
        })
        .map_err(|error| {
            sdk_error(
                error,
                "failed to obtain a Google ADC access token",
                GoogleAdcError::Token,
            )
        });
    (Some(provider), token)
}

fn sdk_error(
    error: SdkError,
    context: &str,
    wrap: fn(String) -> GoogleAdcError,
) -> GoogleAdcResolvedError {
    let cause = match &error {
        SdkError::NoAuthMethod(_, _, user) if endpoint_failure(user) => user.as_ref(),
        SdkError::NoAuthMethod(_, metadata, _)
            if endpoint_failure(metadata) && !metadata_host_missing(metadata) =>
        {
            metadata.as_ref()
        }
        _ => &error,
    };
    let mut diagnostic = format_error_chain_with_context(context, cause);
    if matches!(cause, SdkError::NoAuthMethod(..)) {
        diagnostic.push_str(
            ". Set GOOGLE_APPLICATION_CREDENTIALS to a service-account JSON file, run \
             `gcloud auth application-default login`, or attach a service account on Google Cloud",
        );
    }
    GoogleAdcResolvedError {
        kind: error_kind(cause),
        error: wrap(diagnostic),
    }
}

fn error_kind(error: &SdkError) -> GoogleAdcErrorKind {
    use GoogleAdcErrorKind::{Authentication, Configuration, Other, Transient};

    match error {
        SdkError::NoAuthMethod(..)
        | SdkError::UnsupportedExternalAccount
        | SdkError::Io("failed to open application credentials file", _)
        | SdkError::Io("failed to read application credentials file", _)
        | SdkError::Json("failed to deserialize ApplicationCredentials", _) => Configuration,
        SdkError::TokenHttpStatus {
            status: 401 | 403, ..
        }
        | SdkError::TokenHttpStatus {
            status: 400,
            credentials_rejected: true,
        }
        | SdkError::Other("failed to parse PKCS#8 RSA key pair", _)
        | SdkError::Str("invalid private key in credentials") => Authentication,
        SdkError::TokenHttpStatus {
            status: 408 | 429 | 500..=599,
            ..
        }
        | SdkError::Http(..)
        | SdkError::Other("HTTP request failed", _) => Transient,
        _ => Other,
    }
}

fn endpoint_failure(error: &SdkError) -> bool {
    matches!(
        error_kind(error),
        GoogleAdcErrorKind::Authentication | GoogleAdcErrorKind::Transient
    )
}

fn metadata_host_missing(error: &SdkError) -> bool {
    // An unresolved metadata hostname during discovery is expected outside GCP.
    let SdkError::Other("HTTP request failed", error) = error else {
        return false;
    };
    let mut cause = Some(error.as_ref() as &(dyn StdError + 'static));
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<io::Error>() {
            let message = error.to_string();
            return error.kind() == io::ErrorKind::NotFound
                || [
                    "Name or service not known",
                    "nodename nor servname provided",
                    "No address associated with hostname",
                    "No such host is known",
                ]
                .iter()
                .any(|missing| message.contains(missing));
        }
        cause = error.source();
    }
    false
}

// The SDK owns token freshness. Share one lookup so simultaneous callers that
// encounter an expiring token do not all refresh it.
struct ProviderCache(Mutex<CacheState>);

struct CacheState {
    provider: Option<Provider>,
    active: Option<ActiveFlight>,
}

struct ActiveFlight {
    flight: Arc<Flight>,
    invalidated: bool,
}

impl CacheState {
    fn invalidate(&mut self) {
        self.provider = None;
        if let Some(active) = &mut self.active {
            active.invalidated = true;
        }
    }
}

impl ProviderCache {
    const fn new() -> Self {
        Self(Mutex::new(CacheState {
            provider: None,
            active: None,
        }))
    }

    fn invalidate(&self) {
        lock_unpoisoned(&self.0).invalidate();
    }

    async fn resolve<F>(
        &self,
        mut force_refresh: bool,
        mut lookup: impl FnMut(Option<Provider>) -> F,
    ) -> Resolution
    where
        F: Future<Output = (Option<Provider>, Resolution)>,
    {
        loop {
            let outcome = match self.begin(force_refresh) {
                Turn::Follow(flight) => flight.wait().await,
                Turn::Lead(mut leader, provider) => {
                    let completed = lookup(provider).await;
                    leader.finish(Some(completed))
                }
            };
            if let Some(result) = outcome {
                return result;
            }
            // A cancelled or invalidated attempt can be replaced by any caller.
            force_refresh = false;
        }
    }

    fn begin(&self, force_refresh: bool) -> Turn<'_> {
        let mut cache = lock_unpoisoned(&self.0);
        if force_refresh && cache.provider.is_some() {
            cache.invalidate();
        }
        if let Some(active) = &cache.active {
            return Turn::Follow(active.flight.clone());
        }

        cache.active = Some(ActiveFlight {
            flight: Arc::new(Flight(Mutex::new(FlightState::Pending(Vec::new())))),
            invalidated: false,
        });
        Turn::Lead(Leader(Some(self)), cache.provider.clone())
    }
}

enum Turn<'a> {
    Follow(Arc<Flight>),
    Lead(Leader<'a>, Option<Provider>),
}

struct Leader<'a>(Option<&'a ProviderCache>);

impl Leader<'_> {
    fn finish(&mut self, completed: Option<(Option<Provider>, Resolution)>) -> Option<Resolution> {
        let mut cache = lock_unpoisoned(&self.0.take()?.0);
        let active = cache
            .active
            .take()
            .expect("resolution has an active flight");
        let result = completed
            .filter(|_| !active.invalidated)
            .map(|(provider, result)| {
                cache.provider = provider;
                result
            });
        let waiters = active.flight.finish(result.clone());
        drop(cache);
        for waiter in waiters {
            waiter.wake();
        }
        result
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        let _ = self.finish(None);
    }
}

struct Flight(Mutex<FlightState>);

enum FlightState {
    Pending(Vec<Waker>),
    Finished(Option<Resolution>),
}

impl Flight {
    async fn wait(&self) -> Option<Resolution> {
        poll_fn(|cx| match &mut *lock_unpoisoned(&self.0) {
            FlightState::Pending(waiters) => {
                if !waiters.iter().any(|waiter| waiter.will_wake(cx.waker())) {
                    waiters.push(cx.waker().clone());
                }
                Poll::Pending
            }
            FlightState::Finished(result) => Poll::Ready(result.clone()),
        })
        .await
    }

    fn finish(&self, result: Option<Resolution>) -> Vec<Waker> {
        let mut flight = lock_unpoisoned(&self.0);
        match std::mem::replace(&mut *flight, FlightState::Finished(result)) {
            FlightState::Pending(waiters) => waiters,
            FlightState::Finished(_) => unreachable!("only the leader finishes the flight"),
        }
    }
}

#[cfg(test)]
mod tests;
