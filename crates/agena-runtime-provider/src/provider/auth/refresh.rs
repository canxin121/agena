use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use agena_provider::{
    AuthData, AuthRefreshStrategy, CredentialIssuer, OAuthTokenResponse, ProviderErrorKind,
};

use crate::{ProviderError, provider::utils::same_provider_origin};

use super::{AuthStore, refresh_gitlab_token, refresh_openai_token, run_auth_store_operation};

type RefreshKey = (String, String, CredentialIssuer);
type RefreshLocks = HashMap<RefreshKey, Weak<AsyncMutex<Option<RefreshFailure>>>>;
static REFRESH_LOCKS: LazyLock<Mutex<RefreshLocks>> = LazyLock::new(Mutex::default);
static ACTIVE_REFRESHES: Semaphore = Semaphore::const_new(8);

struct RefreshFailure {
    expected: AuthData,
    kind: ProviderErrorKind,
    retryable: bool,
    retry_after: Option<Duration>,
    should_retry: Option<bool>,
}

impl RefreshFailure {
    fn new(expected: AuthData, error: &ProviderError) -> Self {
        Self {
            expected,
            kind: error
                .provider_error_kind()
                .unwrap_or(ProviderErrorKind::Internal),
            retryable: error.retryable(),
            retry_after: error.retry_after(),
            should_retry: error.should_retry(),
        }
    }

    fn error(&self, provider_id: &str) -> ProviderError {
        let message = if self.kind == ProviderErrorKind::Authentication {
            "OAuth refresh was rejected. Sign in again to renew the provider credential."
        } else {
            "Concurrent provider OAuth refresh failed."
        };
        ProviderError::ProviderClassified {
            provider: provider_id.to_owned(),
            kind: self.kind,
            message: message.to_owned(),
            retryable: self.retryable,
            retry_after: self.retry_after,
            should_retry: self.should_retry,
        }
    }
}

pub(crate) async fn refresh_oauth_credential(
    store: Arc<dyn AuthStore>,
    provider_id: String,
    expected: AuthData,
    strategy: AuthRefreshStrategy,
) -> Result<AuthData, ProviderError> {
    refresh_with(
        store,
        provider_id,
        expected,
        strategy,
        |refresh, strategy| async move {
            match strategy {
                AuthRefreshStrategy::OpenAiOAuth => refresh_openai_token(&refresh).await,
                AuthRefreshStrategy::GitlabOAuth { instance_url } => {
                    refresh_gitlab_token(&instance_url, &refresh).await
                }
                _ => unreachable!("refresh strategy checked before admission"),
            }
        },
    )
    .await
}

async fn refresh_with<F, Fut>(
    store: Arc<dyn AuthStore>,
    provider_id: String,
    expected: AuthData,
    strategy: AuthRefreshStrategy,
    exchange: F,
) -> Result<AuthData, ProviderError>
where
    F: FnOnce(String, AuthRefreshStrategy) -> Fut + Send + 'static,
    Fut: Future<Output = Result<OAuthTokenResponse, ProviderError>> + Send + 'static,
{
    let issuer = refresh_issuer(&strategy)
        .ok_or_else(|| ProviderError::Config("credential has no OAuth refresh flow".into()))?;
    validate_oauth_refresh_target(&provider_id, &expected, &strategy)?;
    let key = (
        store
            .refresh_scope()
            .unwrap_or_else(|| format!("auth-store:{:p}", Arc::as_ptr(&store))),
        provider_id.clone(),
        issuer,
    );
    let lock = {
        let mut locks = REFRESH_LOCKS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        locks.retain(|_, lock| lock.strong_count() != 0);
        match locks.get(&key).and_then(Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(AsyncMutex::new(None));
                locks.insert(key, Arc::downgrade(&lock));
                lock
            }
        }
    };
    let mut flight = lock.lock_owned().await;
    let current = {
        let store = Arc::clone(&store);
        let id = provider_id.clone();
        run_auth_store_operation(move || store.get(&id))
            .await?
            .ok_or_else(|| missing_credential(&provider_id))?
    };
    validate_oauth_refresh_target(&provider_id, &current, &strategy)?;
    if current != expected {
        return Ok(current);
    }
    if let Some(failure) = flight
        .as_ref()
        .filter(|failure| failure.expected == current)
    {
        return Err(failure.error(&provider_id));
    }

    if !matches!(&current, AuthData::OAuth { refresh, .. } if !refresh.trim().is_empty()) {
        return Err(ProviderError::Config(format!(
            "{provider_id} OAuth refresh token is empty"
        )));
    }
    let permit = ACTIVE_REFRESHES
        .acquire()
        .await
        .map_err(|_| ProviderError::Internal("provider OAuth refresh coordinator closed".into()))?;
    // An exchange can rotate the refresh token as soon as the issuer receives
    // it. Own the flight through the conditional commit even if the original
    // request stops polling. Admission also bounds detached tasks.
    tokio::spawn(async move {
        let failure_generation = current.clone();
        let result = async move {
            let _permit = permit;
            let AuthData::OAuth {
                refresh,
                id_token,
                account_id,
                chatgpt_account_is_fedramp,
                enterprise_url,
                user,
                ..
            } = &current
            else {
                return Err(missing_credential(&provider_id));
            };
            let token = exchange(refresh.clone(), strategy.clone()).await?;
            if token.access.trim().is_empty() {
                return Err(ProviderError::classified(
                    &provider_id,
                    ProviderErrorKind::MalformedResponse,
                    "OAuth refresh response did not include an access token",
                    false,
                ));
            }
            let updated = AuthData::OAuth {
                issuer: Some(issuer),
                refresh: if token.refresh.trim().is_empty() {
                    refresh.clone()
                } else {
                    token.refresh
                },
                access: token.access,
                id_token: token.id_token.or_else(|| id_token.clone()),
                expires_at_ms: token.expires_at_ms,
                account_id: token.account_id.or_else(|| account_id.clone()),
                chatgpt_account_is_fedramp: token.chatgpt_account_is_fedramp
                    || *chatgpt_account_is_fedramp,
                enterprise_url: match &strategy {
                    AuthRefreshStrategy::GitlabOAuth { instance_url } => Some(instance_url.clone()),
                    _ => enterprise_url.clone(),
                },
                user: token.user.or_else(|| user.clone()),
            };

            let id = provider_id.clone();
            let auth =
                run_auth_store_operation(move || store.replace_if_current(&id, &expected, updated))
                    .await?
                    .ok_or_else(|| missing_credential(&provider_id))?;
            validate_oauth_refresh_target(&provider_id, &auth, &strategy)?;
            Ok(auth)
        }
        .await;
        *flight = result
            .as_ref()
            .err()
            .map(|error| RefreshFailure::new(failure_generation, error));
        result
    })
    .await
    .map_err(|error| {
        ProviderError::Internal(format!("provider OAuth refresh task failed: {error}"))
    })?
}

fn missing_credential(provider_id: &str) -> ProviderError {
    ProviderError::Config(format!("{provider_id} OAuth credential not found"))
}

fn refresh_issuer(strategy: &AuthRefreshStrategy) -> Option<CredentialIssuer> {
    match strategy {
        AuthRefreshStrategy::OpenAiOAuth => Some(CredentialIssuer::OpenaiChatgpt),
        AuthRefreshStrategy::GitlabOAuth { .. } => Some(CredentialIssuer::Gitlab),
        _ => None,
    }
}

pub(crate) fn validate_oauth_refresh_target(
    provider_id: &str,
    auth: &AuthData,
    strategy: &AuthRefreshStrategy,
) -> Result<(), ProviderError> {
    let Some(expected_issuer) = refresh_issuer(strategy) else {
        return Ok(());
    };
    let AuthData::OAuth {
        issuer,
        enterprise_url,
        ..
    } = auth
    else {
        return Err(missing_credential(provider_id));
    };
    if let AuthRefreshStrategy::GitlabOAuth { instance_url } = strategy {
        let verified_origin = enterprise_url
            .as_deref()
            .and_then(|issued_by| url::Url::parse(issued_by).ok())
            .zip(url::Url::parse(instance_url).ok())
            .is_some_and(|(saved, target)| same_provider_origin(&target, &saved));
        if *issuer != Some(expected_issuer) || !verified_origin {
            return Err(ProviderError::classified(
                provider_id,
                ProviderErrorKind::Authentication,
                "GitLab OAuth credential origin could not be verified for this instance. Sign in again.",
                false,
            ));
        }
    } else if *issuer != Some(expected_issuer) {
        return Err(ProviderError::Config(format!(
            "{provider_id} OAuth credential does not match the requested refresh issuer"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    struct Store(Mutex<Option<AuthData>>);

    impl AuthStore for Store {
        fn get(&self, _: &str) -> Result<Option<AuthData>, ProviderError> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn set(&self, _: &str, credential: AuthData) -> Result<(), ProviderError> {
            *self.0.lock().unwrap() = Some(credential);
            Ok(())
        }
        fn remove(&self, _: &str) -> Result<(), ProviderError> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }

    fn credential(access: &str, refresh: &str) -> AuthData {
        AuthData::OAuth {
            issuer: Some(CredentialIssuer::OpenaiChatgpt),
            access: access.to_owned(),
            refresh: refresh.to_owned(),
            expires_at_ms: 0,
            id_token: None,
            account_id: None,
            chatgpt_account_is_fedramp: false,
            enterprise_url: None,
            user: None,
        }
    }

    #[tokio::test]
    async fn gitlab_refresh_rejects_credentials_without_a_matching_issuing_origin() {
        for issued_by in [None, Some("https://gitlab.example.test:8443")] {
            let mut auth = credential("old-access", "old-refresh");
            if let AuthData::OAuth {
                issuer,
                enterprise_url,
                ..
            } = &mut auth
            {
                *issuer = Some(CredentialIssuer::Gitlab);
                *enterprise_url = issued_by.map(str::to_owned);
            }
            let store = Arc::new(Store(Mutex::new(Some(auth.clone()))));
            let error = refresh_with(
                store.clone(),
                "gitlab".to_owned(),
                auth.clone(),
                AuthRefreshStrategy::GitlabOAuth {
                    instance_url: "https://gitlab.example.test".to_owned(),
                },
                |_, _| async { panic!("unverified credentials must never reach the exchange") },
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.provider_error_kind(),
                Some(ProviderErrorKind::Authentication)
            );
            assert!(error.to_string().contains("Sign in again"));
            assert!(!error.retryable());
            assert_eq!(store.get("gitlab").unwrap(), Some(auth));
        }
    }

    async fn held_refresh(
        store: Arc<Store>,
        expected: AuthData,
    ) -> (
        tokio::task::JoinHandle<Result<AuthData, ProviderError>>,
        oneshot::Sender<()>,
    ) {
        let (entered, entered_rx) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let task = tokio::spawn(refresh_with(
            store,
            "fixture".to_owned(),
            expected,
            AuthRefreshStrategy::OpenAiOAuth,
            |refresh, _| async move {
                assert_eq!(refresh, "initial-refresh");
                entered.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(OAuthTokenResponse {
                    access: "rotated-access".into(),
                    refresh: "rotated-refresh".into(),
                    id_token: None,
                    expires_at_ms: 0,
                    account_id: None,
                    chatgpt_account_is_fedramp: false,
                    user: None,
                })
            },
        ));
        entered_rx.await.unwrap();
        (task, release)
    }

    #[tokio::test]
    async fn cancelling_refresh_waiter_preserves_rotation_and_reuses_it() {
        // The issuer can rotate the token after the caller stops waiting.
        let initial = credential("initial-access", "initial-refresh");
        let store = Arc::new(Store(Mutex::new(Some(initial.clone()))));
        let (task, release) = held_refresh(store.clone(), initial.clone()).await;
        task.abort();
        release.send(()).unwrap();
        let current = refresh_with(
            store.clone(),
            "fixture".to_owned(),
            initial,
            AuthRefreshStrategy::OpenAiOAuth,
            |_, _| async { panic!("the rejected generation has already rotated") },
        )
        .await
        .unwrap();
        let expected = credential("rotated-access", "rotated-refresh");
        assert_eq!(current, expected);
        assert_eq!(store.get("fixture").unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn refresh_commit_does_not_replace_a_newer_login() {
        // A new login may finish while the earlier issuer exchange is in flight.
        let initial = credential("initial-access", "initial-refresh");
        let store = Arc::new(Store(Mutex::new(Some(initial.clone()))));
        let (task, release) = held_refresh(store.clone(), initial).await;
        let new_login = credential("new-login-access", "new-login-refresh");
        store.commit_login("fixture", new_login.clone()).unwrap();
        release.send(()).unwrap();
        assert_eq!(task.await.unwrap().unwrap(), new_login);
        assert_eq!(store.get("fixture").unwrap(), Some(new_login));
    }
}
