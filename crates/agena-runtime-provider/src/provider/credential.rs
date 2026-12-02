use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, LazyLock, Weak, atomic::Ordering},
};

use portable_atomic::AtomicU64;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::{
    ProviderError,
    config_support::ProviderSecretCredentialStore,
    provider::{
        auth::{
            AuthStore, refresh_oauth_credential, run_auth_store_operation,
            validate_oauth_refresh_target,
        },
        utils,
    },
};
use agena_provider::{AuthData, AuthRefreshStrategy, AuthSecretSelector, SapAiCoreServiceKey};
use agena_provider_google_auth::{GoogleAdcErrorKind, GoogleAdcResolvedError};

const EAGER_REFRESH_BUFFER_MS: i64 = 5 * 60 * 1_000;
static CREDENTIAL_IDENTITY_FAILURE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
/// A managed provider credential.
pub struct ManagedCredential {
    inner: Arc<ManagedCredentialInner>,
}

struct ManagedCredentialInner {
    label: String,
    source: CredentialSource,
    cached: Mutex<Option<CachedCredential>>,
}

#[derive(Clone)]
pub(crate) struct CachedCredential {
    pub(crate) secret: String,
    expires_at_ms: Option<i64>,
    refresh_at_ms: Option<i64>,
    generation: Option<[u8; 32]>,
}

enum CredentialSource {
    Static(String),
    Env {
        provider_id: String,
        field: &'static str,
        env_key: String,
    },
    AuthData {
        provider_id: String,
        auth: Arc<Mutex<AuthData>>,
        observer: Option<Arc<Mutex<AuthData>>>,
        selector: AuthSecretSelector,
        refresh: AuthRefreshStrategy,
        store: Option<Arc<dyn AuthStore>>,
    },
    GoogleAdc {
        provider_id: String,
    },
    SapAiCore {
        client: reqwest::Client,
        provider_id: String,
        service_key: SapAiCoreServiceKey,
    },
}

#[derive(Debug, Deserialize)]
struct SapAiCoreTokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

impl ManagedCredential {
    pub fn static_value(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self::new(label.into(), CredentialSource::Static(value.into()))
    }

    pub fn environment(
        label: impl Into<String>,
        provider_id: impl Into<String>,
        field: &'static str,
        env_key: impl Into<String>,
    ) -> Self {
        Self::new(
            label.into(),
            CredentialSource::Env {
                provider_id: provider_id.into(),
                field,
                env_key: env_key.into(),
            },
        )
    }

    pub fn auth_data_shared(
        label: impl Into<String>,
        provider_id: impl Into<String>,
        auth: Arc<Mutex<AuthData>>,
        selector: AuthSecretSelector,
        refresh: AuthRefreshStrategy,
    ) -> Self {
        let provider_id = provider_id.into();
        let shared = shared_inline_oauth(&provider_id, &auth, &refresh);
        let observer = (!Arc::ptr_eq(&shared, &auth)).then_some(auth);
        Self::new(
            label.into(),
            CredentialSource::AuthData {
                provider_id,
                auth: shared,
                observer,
                selector,
                refresh,
                store: None,
            },
        )
    }

    pub fn auth_data_shared_persistent(
        label: impl Into<String>,
        provider_id: impl Into<String>,
        auth: Arc<Mutex<AuthData>>,
        selector: AuthSecretSelector,
        refresh: AuthRefreshStrategy,
    ) -> Self {
        Self::auth_data_shared_with_store(
            label,
            provider_id,
            auth,
            selector,
            refresh,
            ProviderSecretCredentialStore::new(),
        )
    }

    pub fn auth_data_shared_with_store(
        label: impl Into<String>,
        provider_id: impl Into<String>,
        auth: Arc<Mutex<AuthData>>,
        selector: AuthSecretSelector,
        refresh: AuthRefreshStrategy,
        store: impl AuthStore + 'static,
    ) -> Self {
        Self::new(
            label.into(),
            CredentialSource::AuthData {
                provider_id: provider_id.into(),
                auth,
                observer: None,
                selector,
                refresh,
                store: Some(Arc::new(store)),
            },
        )
    }

    pub fn google_adc(label: impl Into<String>, provider_id: impl Into<String>) -> Self {
        Self::new(
            label.into(),
            CredentialSource::GoogleAdc {
                provider_id: provider_id.into(),
            },
        )
    }

    pub fn sap_ai_core(
        label: impl Into<String>,
        client: reqwest::Client,
        provider_id: impl Into<String>,
        service_key: SapAiCoreServiceKey,
    ) -> Self {
        Self::new(
            label.into(),
            CredentialSource::SapAiCore {
                client,
                provider_id: provider_id.into(),
                service_key,
            },
        )
    }

    pub async fn resolve(&self) -> Result<String, ProviderError> {
        Ok(self.resolve_snapshot().await?.secret)
    }

    pub(crate) async fn resolve_snapshot(&self) -> Result<CachedCredential, ProviderError> {
        self.resolve_cached(false, None).await
    }

    pub async fn force_refresh(&self) -> Result<String, ProviderError> {
        let previous = self.inner.cached.lock().await.clone();
        Ok(self.resolve_cached(true, previous.as_ref()).await?.secret)
    }

    /// Reload or refresh after a rejected token, and return a replacement
    /// only when it changes what will be sent to the provider.
    pub async fn refresh_rejected(&self, rejected: &str) -> Result<Option<String>, ProviderError> {
        let rejected = CachedCredential::new(rejected.to_owned(), None);
        self.refresh_rejected_snapshot(&rejected).await
    }

    pub(crate) async fn refresh_rejected_snapshot(
        &self,
        rejected: &CachedCredential,
    ) -> Result<Option<String>, ProviderError> {
        if matches!(self.inner.source, CredentialSource::Static(_)) {
            return Ok(None);
        }
        let current = self.resolve_cached(true, Some(rejected)).await?;
        Ok((current.secret != rejected.secret).then_some(current.secret))
    }

    pub fn prompt_cache_scope(&self) -> String {
        format!(
            "label={};source={}",
            self.inner.label,
            self.inner.source.prompt_cache_scope()
        )
    }

    fn new(label: String, source: CredentialSource) -> Self {
        Self {
            inner: Arc::new(ManagedCredentialInner {
                label,
                source,
                cached: Mutex::new(None),
            }),
        }
    }

    async fn resolve_cached(
        &self,
        force_refresh: bool,
        rejected: Option<&CachedCredential>,
    ) -> Result<CachedCredential, ProviderError> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut cached = self.inner.cached.lock().await;
        // Store-backed credentials check their version on every resolve.
        if !matches!(self.inner.source, CredentialSource::AuthData { .. })
            && let Some(entry) = cached.as_ref()
            && ((!force_refresh && entry.is_fresh(now))
                || rejected.is_some_and(|rejected| !entry.matches_rejection(rejected)))
        {
            return Ok(entry.clone());
        }

        let resolved = self
            .inner
            .source
            .resolve(force_refresh, rejected, cached.as_ref())
            .await?;
        if resolved.secret.trim().is_empty() {
            return Err(ProviderError::Config(format!(
                "{} resolved to an empty credential",
                self.inner.label
            )));
        }

        *cached = self
            .inner
            .source
            .should_cache(&resolved)
            .then(|| resolved.clone());
        Ok(resolved)
    }
}

impl fmt::Debug for ManagedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedCredential")
            .field("label", &self.inner.label)
            .finish_non_exhaustive()
    }
}

impl CachedCredential {
    fn new(secret: String, expires_at_ms: Option<i64>) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            secret,
            expires_at_ms,
            refresh_at_ms: expires_at_ms.map(|expiry| {
                let remaining = expiry.saturating_sub(now).max(0);
                expiry.saturating_sub((remaining / 10).min(EAGER_REFRESH_BUFFER_MS))
            }),
            generation: None,
        }
    }

    fn is_fresh(&self, now_ms: i64) -> bool {
        !self.secret.trim().is_empty()
            && self
                .refresh_at_ms
                .is_none_or(|refresh_at| refresh_at > now_ms)
    }

    fn matches_rejection(&self, rejected: &Self) -> bool {
        self.secret == rejected.secret
            && rejected
                .generation
                .is_none_or(|generation| self.generation == Some(generation))
    }

    fn reuse_freshness(&mut self, previous: Option<&Self>) {
        if let Some(previous) = previous.filter(|previous| {
            self.matches_rejection(previous) && self.expires_at_ms == previous.expires_at_ms
        }) {
            self.refresh_at_ms = previous.refresh_at_ms;
        }
    }
}

impl CredentialSource {
    fn prompt_cache_scope(&self) -> String {
        match self {
            Self::Static(secret) => format!(
                "static:sha256={}",
                prompt_cache_secret_fingerprint(secret.as_str())
            ),
            Self::Env {
                provider_id,
                field,
                env_key,
            } => {
                let mut scope = format!("env:{provider_id}:{field}:{env_key}");
                if let Ok(secret) = std::env::var(env_key) {
                    let secret = secret.trim();
                    if !secret.is_empty() {
                        scope.push_str(":sha256=");
                        scope.push_str(prompt_cache_secret_fingerprint(secret).as_str());
                    }
                }
                scope
            }
            Self::AuthData {
                provider_id,
                auth,
                selector,
                refresh,
                ..
            } => {
                let mut scope = format!(
                    "auth_data:{provider_id}:{}:{}",
                    auth_secret_selector_key(*selector),
                    auth_refresh_strategy_key(refresh)
                );
                if let Some(identity) = auth
                    .try_lock()
                    .ok()
                    .as_deref()
                    .and_then(auth_data_prompt_cache_identity)
                {
                    scope.push(':');
                    scope.push_str(identity.as_str());
                }
                scope
            }
            Self::GoogleAdc { provider_id } => google_adc_prompt_cache_scope(provider_id.as_str()),
            Self::SapAiCore {
                provider_id,
                service_key,
                ..
            } => format!(
                "sap_ai_core:{provider_id}:{}:clientid={}",
                service_key.url.trim_end_matches('/'),
                service_key.clientid.trim()
            ),
        }
    }

    async fn resolve(
        &self,
        force_refresh: bool,
        rejected: Option<&CachedCredential>,
        cached: Option<&CachedCredential>,
    ) -> Result<CachedCredential, ProviderError> {
        match self {
            Self::Static(secret) => Ok(CachedCredential::new(secret.clone(), None)),
            Self::Env {
                provider_id,
                field,
                env_key,
            } => {
                let value = std::env::var(env_key)
                    .ok()
                    .and_then(normalize_optional_text)
                    .ok_or_else(|| {
                        ProviderError::Config(format!(
                            "{provider_id} is missing required environment variable `{env_key}` for `{field}`"
                        ))
                    })?;
                Ok(CachedCredential::new(value, None))
            }
            Self::AuthData {
                provider_id,
                auth,
                observer,
                selector,
                refresh,
                store,
            } => {
                let resolved = resolve_auth_credential(
                    auth,
                    provider_id,
                    *selector,
                    refresh,
                    store.as_ref(),
                    force_refresh,
                    rejected,
                    cached,
                )
                .await?;
                if let Some(observer) = observer {
                    let current = auth.lock().await.clone();
                    *observer.lock().await = current;
                }
                Ok(resolved)
            }
            Self::GoogleAdc { provider_id } => {
                let token = agena_provider_google_auth::resolve_token(force_refresh)
                    .await
                    .map_err(|error| google_adc_error(provider_id, error))?;
                let expires_at_ms = token
                    .expires_at
                    .map(|expiry| chrono::DateTime::<chrono::Utc>::from(expiry).timestamp_millis());
                Ok(CachedCredential::new(token.access_token, expires_at_ms))
            }
            Self::SapAiCore {
                client,
                provider_id,
                service_key,
            } => resolve_sap_ai_core_credential(client, provider_id.as_str(), service_key).await,
        }
    }

    fn should_cache(&self, credential: &CachedCredential) -> bool {
        if credential.expires_at_ms.is_some() {
            return true;
        }

        matches!(self, Self::Static(_) | Self::SapAiCore { .. })
    }
}

fn google_adc_error(provider_id: &str, error: GoogleAdcResolvedError) -> ProviderError {
    use agena_provider::ProviderErrorKind;

    match error.kind {
        GoogleAdcErrorKind::Configuration => ProviderError::Config(format!(
            "{provider_id} requires Google ADC credentials: {error}"
        )),
        GoogleAdcErrorKind::Authentication => ProviderError::classified(
            provider_id,
            ProviderErrorKind::Authentication,
            error.to_string(),
            false,
        ),
        GoogleAdcErrorKind::Transient => ProviderError::classified(
            provider_id,
            ProviderErrorKind::Unavailable,
            error.to_string(),
            true,
        ),
        GoogleAdcErrorKind::Other => ProviderError::Provider(format!("{provider_id}: {error}")),
    }
}

fn prompt_cache_secret_fingerprint(secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

fn google_adc_prompt_cache_scope(provider_id: &str) -> String {
    let mut scope = format!("google_adc:{provider_id}");
    if let Some(identity) = google_adc_prompt_cache_identity() {
        scope.push(':');
        scope.push_str(identity.as_str());
    }
    scope
}

fn google_adc_prompt_cache_identity() -> Option<String> {
    if let Some(path) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
        .ok()
        .and_then(normalize_optional_text)
    {
        let mut parts = vec![
            "source=application_credentials_env".to_owned(),
            format!("path={path}"),
        ];
        if let Some((payload_fingerprint, fields)) =
            prompt_cache_json_identity(std::path::Path::new(path.as_str()))
        {
            parts.push(format!("payload_sha256={payload_fingerprint}"));
            parts.extend(fields);
        }
        return Some(parts.join(";"));
    }

    if let Some(path) = google_adc_default_credentials_path() {
        let path_text = path.to_string_lossy().trim().to_owned();
        let mut parts = vec![
            "source=config_default_credentials".to_owned(),
            format!("path={path_text}"),
        ];
        if let Some((payload_fingerprint, fields)) = prompt_cache_json_identity(path.as_path()) {
            parts.push(format!("payload_sha256={payload_fingerprint}"));
            parts.extend(fields);
        }
        return Some(parts.join(";"));
    }

    let mut parts = Vec::new();
    for (env_key, field_key) in [
        ("GOOGLE_CLOUD_PROJECT", "google_cloud_project"),
        ("GCLOUD_PROJECT", "gcloud_project"),
        ("GCP_PROJECT", "gcp_project"),
        ("GOOGLE_PROJECT_ID", "google_project_id"),
        ("CLOUDSDK_CORE_PROJECT", "cloudsdk_core_project"),
    ] {
        if let Some(value) = std::env::var(env_key)
            .ok()
            .and_then(normalize_optional_text)
        {
            parts.push(format!("{field_key}={value}"));
        }
    }

    (!parts.is_empty()).then(|| {
        let mut identity = vec!["source=ambient".to_owned()];
        identity.extend(parts);
        identity.join(";")
    })
}

fn google_adc_default_credentials_path() -> Option<std::path::PathBuf> {
    #[cfg(target_family = "unix")]
    {
        let home = std::env::var("HOME")
            .ok()
            .and_then(normalize_optional_text)?;
        let mut path = std::path::PathBuf::from(home);
        path.push(".config/gcloud/application_default_credentials.json");
        prompt_cache_existing_credential_path(path)
    }

    #[cfg(target_family = "windows")]
    {
        let app_data = std::env::var("APPDATA")
            .ok()
            .and_then(normalize_optional_text)?;
        let mut path = std::path::PathBuf::from(app_data);
        path.push("gcloud/application_default_credentials.json");
        prompt_cache_existing_credential_path(path)
    }
}

fn prompt_cache_existing_credential_path(path: std::path::PathBuf) -> Option<std::path::PathBuf> {
    match path.try_exists() {
        Ok(true) => Some(path),
        Ok(false) => None,
        Err(error) => {
            tracing::error!(
                path = %path.display(),
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "inspect provider credential path for prompt-cache identity",
                    &error,
                ),
                "provider credential path could not be inspected"
            );
            // Keep the path in the identity flow so the subsequent read emits
            // a one-use failure fingerprint instead of collapsing to a shared
            // cache shape.
            Some(path)
        }
    }
}

fn prompt_cache_json_identity(path: &std::path::Path) -> Option<(String, Vec<String>)> {
    let payload = match std::fs::read_to_string(path) {
        Ok(payload) => payload,
        Err(error) => {
            let sequence = CREDENTIAL_IDENTITY_FAILURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            tracing::error!(
                path = %path.display(),
                sequence,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "read provider credential JSON for prompt-cache identity",
                    &error,
                ),
                "provider credential identity is using a one-use fingerprint"
            );
            return Some((
                format!("credential-read-failure-{sequence}"),
                vec!["credential_json_unreadable=true".to_owned()],
            ));
        }
    };
    let fingerprint = utils::request_shape_fingerprint(&payload);
    let json: serde_json::Value = match serde_json::from_str(payload.as_str()) {
        Ok(json) => json,
        Err(error) => {
            let sequence = CREDENTIAL_IDENTITY_FAILURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            tracing::error!(
                path = %path.display(),
                sequence,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "decode provider credential JSON for prompt-cache identity",
                    &error,
                ),
                "provider credential identity is using a one-use fingerprint"
            );
            return Some((
                format!("credential-decode-failure-{sequence}"),
                vec!["credential_json_invalid=true".to_owned()],
            ));
        }
    };

    let mut fields = Vec::new();
    if let Some(project_id) = json
        .get("project_id")
        .and_then(|value| value.as_str())
        .and_then(|value| normalize_optional_text(value.to_owned()))
    {
        fields.push(format!("project_id={project_id}"));
    }
    if let Some(quota_project_id) = json
        .get("quota_project_id")
        .and_then(|value| value.as_str())
        .and_then(|value| normalize_optional_text(value.to_owned()))
    {
        fields.push(format!("quota_project_id={quota_project_id}"));
    }
    if let Some(client_email) = json
        .get("client_email")
        .and_then(|value| value.as_str())
        .and_then(|value| normalize_optional_text(value.to_owned()))
    {
        fields.push(format!("client_email={client_email}"));
    }
    if let Some(client_id) = json
        .get("client_id")
        .and_then(|value| value.as_str())
        .and_then(|value| normalize_optional_text(value.to_owned()))
    {
        fields.push(format!(
            "client_id_sha256={}",
            utils::request_shape_fingerprint(&client_id)
        ));
    }

    Some((fingerprint, fields))
}

fn auth_secret_selector_key(selector: AuthSecretSelector) -> &'static str {
    match selector {
        AuthSecretSelector::AccessOrApiKey => "access_or_api_key",
        AuthSecretSelector::RefreshOrAccess => "refresh_or_access",
    }
}

fn auth_refresh_strategy_key(strategy: &AuthRefreshStrategy) -> String {
    match strategy {
        AuthRefreshStrategy::None => "none".to_owned(),
        AuthRefreshStrategy::ReloadFromStore => "reload_from_store".to_owned(),
        AuthRefreshStrategy::OpenAiOAuth => "openai_oauth".to_owned(),
        AuthRefreshStrategy::GitlabOAuth { instance_url } => {
            format!("gitlab_oauth:{}", instance_url.trim_end_matches('/'))
        }
    }
}

fn auth_data_prompt_cache_identity(auth: &AuthData) -> Option<String> {
    match auth {
        AuthData::Api { key } => Some(format!(
            "api;key_sha256={}",
            prompt_cache_secret_fingerprint(key.as_str())
        )),
        AuthData::WellKnown { key, .. } => Some(format!(
            "well_known;key_sha256={}",
            prompt_cache_secret_fingerprint(key.as_str())
        )),
        AuthData::OAuth {
            account_id,
            enterprise_url,
            user,
            ..
        } => {
            let mut parts = vec!["oauth".to_owned()];
            if let Some(account_id) = account_id
                .as_ref()
                .and_then(|value| normalize_optional_text(value.clone()))
            {
                parts.push(format!("account_id={account_id}"));
            }
            if let Some(enterprise_url) = enterprise_url
                .as_ref()
                .and_then(|value| normalize_optional_text(value.clone()))
            {
                parts.push(format!(
                    "enterprise_url={}",
                    enterprise_url.trim_end_matches('/')
                ));
            }
            if let Some(username) = user
                .as_ref()
                .and_then(|user| normalize_optional_text(user.username.clone()))
            {
                parts.push(format!("username={username}"));
            }
            Some(parts.join(";"))
        }
    }
}

type InlineOAuthKey = (String, String, [u8; 32]);
type InlineOAuthStates = HashMap<InlineOAuthKey, Weak<Mutex<AuthData>>>;
static INLINE_OAUTH_STATES: LazyLock<std::sync::Mutex<InlineOAuthStates>> =
    LazyLock::new(std::sync::Mutex::default);

fn shared_inline_oauth(
    provider_id: &str,
    auth: &Arc<Mutex<AuthData>>,
    strategy: &AuthRefreshStrategy,
) -> Arc<Mutex<AuthData>> {
    if !matches!(
        strategy,
        AuthRefreshStrategy::OpenAiOAuth | AuthRefreshStrategy::GitlabOAuth { .. }
    ) {
        return auth.clone();
    }
    let Ok(current) = auth.try_lock() else {
        return auth.clone();
    };
    let AuthData::OAuth { refresh, .. } = &*current else {
        return auth.clone();
    };
    if refresh.trim().is_empty() {
        return auth.clone();
    }
    let key = (
        provider_id.to_owned(),
        auth_refresh_strategy_key(strategy),
        Sha256::digest(refresh.as_bytes()).into(),
    );
    let mut states = INLINE_OAUTH_STATES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    states.retain(|_, state| state.strong_count() != 0);
    if let Some(shared) = states.get(&key).and_then(Weak::upgrade) {
        return shared;
    }
    states.insert(key, Arc::downgrade(auth));
    auth.clone()
}

struct InlineAuthStore(Arc<Mutex<AuthData>>);

impl AuthStore for InlineAuthStore {
    fn get(&self, _: &str) -> Result<Option<AuthData>, ProviderError> {
        Ok(Some(self.0.blocking_lock().clone()))
    }

    fn set(&self, _: &str, auth: AuthData) -> Result<(), ProviderError> {
        *self.0.blocking_lock() = auth;
        Ok(())
    }

    fn remove(&self, _: &str) -> Result<(), ProviderError> {
        Err(ProviderError::Internal(
            "cannot remove inline credentials".into(),
        ))
    }

    fn refresh_scope(&self) -> Option<String> {
        Some(format!("inline-auth:{:p}", Arc::as_ptr(&self.0)))
    }

    fn replace_if_current(
        &self,
        _: &str,
        expected: &AuthData,
        updated: AuthData,
    ) -> Result<Option<AuthData>, ProviderError> {
        let mut current = self.0.blocking_lock();
        if &*current == expected {
            *current = updated;
        }
        Ok(Some(current.clone()))
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_auth_credential(
    auth: &Arc<Mutex<AuthData>>,
    provider_id: &str,
    selector: AuthSecretSelector,
    refresh: &AuthRefreshStrategy,
    store: Option<&Arc<dyn AuthStore>>,
    force_refresh: bool,
    rejected: Option<&CachedCredential>,
    cached: Option<&CachedCredential>,
) -> Result<CachedCredential, ProviderError> {
    let initial = auth.lock().await.clone();
    let current = if let Some(store) = store {
        let store = Arc::clone(store);
        let id = provider_id.to_owned();
        run_auth_store_operation(move || store.get(&id))
            .await?
            .ok_or_else(|| {
                ProviderError::Config(format!(
                    "managed credential is missing for provider {provider_id}"
                ))
            })?
    } else {
        initial.clone()
    };
    if matches!(current, AuthData::OAuth { .. }) {
        validate_oauth_refresh_target(provider_id, &current, refresh)?;
    }
    if store.is_some() {
        validate_loaded_auth(provider_id, &initial, &current)?;
        if current != initial {
            *auth.lock().await = current.clone();
        }
    }
    let mut selected = select_auth_secret(&current, selector, provider_id)?;
    selected.reuse_freshness(cached);
    let now = chrono::Utc::now().timestamp_millis();
    let rejected_current = force_refresh
        && rejected.map_or(current == initial, |entry| {
            selected.matches_rejection(entry)
        });
    if matches!(
        refresh,
        AuthRefreshStrategy::GitlabOAuth { .. } | AuthRefreshStrategy::OpenAiOAuth
    ) && matches!(&current, AuthData::OAuth { refresh, .. } if !refresh.trim().is_empty())
        && (rejected_current || (!force_refresh && !selected.is_fresh(now)))
    {
        let persistent = store.is_some();
        let store = store
            .cloned()
            .unwrap_or_else(|| Arc::new(InlineAuthStore(auth.clone())));
        let updated =
            refresh_oauth_credential(store, provider_id.to_owned(), current, refresh.clone())
                .await?;
        validate_loaded_auth(provider_id, &initial, &updated)?;
        if persistent {
            *auth.lock().await = updated.clone();
        }
        return select_auth_secret(&updated, selector, provider_id);
    }
    Ok(selected)
}

fn validate_loaded_auth(
    provider_id: &str,
    expected: &AuthData,
    current: &AuthData,
) -> Result<(), ProviderError> {
    let compatible = match (expected, current) {
        (AuthData::Api { .. }, AuthData::Api { .. })
        | (AuthData::WellKnown { .. }, AuthData::WellKnown { .. }) => true,
        (
            AuthData::OAuth {
                issuer: left,
                enterprise_url: initial,
                ..
            },
            AuthData::OAuth {
                issuer: right,
                enterprise_url: updated,
                ..
            },
        ) => {
            left == right
                && match (initial, updated) {
                    (None, _) => true,
                    (Some(left), Some(right)) if left == right => true,
                    (Some(left), Some(right)) => url::Url::parse(left)
                        .ok()
                        .zip(url::Url::parse(right).ok())
                        .is_some_and(|(left, right)| utils::same_provider_origin(&left, &right)),
                    _ => false,
                }
        }
        _ => false,
    };
    if !compatible {
        return Err(ProviderError::Config(format!(
            "managed credential type or issuer changed for provider {provider_id}"
        )));
    }
    Ok(())
}

fn select_auth_secret(
    auth: &AuthData,
    selector: AuthSecretSelector,
    provider_id: &str,
) -> Result<CachedCredential, ProviderError> {
    match auth {
        AuthData::Api { key } | AuthData::WellKnown { key, .. } => {
            Ok(CachedCredential::new(key.clone(), None))
        }
        AuthData::OAuth {
            refresh,
            access,
            expires_at_ms,
            ..
        } => {
            let mut credential = match selector {
                AuthSecretSelector::AccessOrApiKey => {
                    CachedCredential::new(access.clone(), normalize_expires_at_ms(*expires_at_ms))
                }
                AuthSecretSelector::RefreshOrAccess => {
                    if let Some(refresh) = normalize_optional_text(refresh.clone()) {
                        CachedCredential::new(refresh, None)
                    } else if let Some(access) = normalize_optional_text(access.clone()) {
                        CachedCredential::new(access, normalize_expires_at_ms(*expires_at_ms))
                    } else {
                        return Err(ProviderError::Config(format!(
                            "{provider_id} oauth credential does not contain a usable refresh/access token"
                        )));
                    }
                }
            };
            let mut hash = Sha256::new();
            hash.update(expires_at_ms.to_le_bytes());
            hash.update(refresh.len().to_le_bytes());
            hash.update(refresh.as_bytes());
            hash.update(access.as_bytes());
            credential.generation = Some(hash.finalize().into());
            Ok(credential)
        }
    }
}

async fn resolve_sap_ai_core_credential(
    client: &reqwest::Client,
    provider_id: &str,
    service_key: &SapAiCoreServiceKey,
) -> Result<CachedCredential, ProviderError> {
    let token_url = format!("{}/oauth/token", service_key.url.trim_end_matches('/'));
    let response = client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body({
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("grant_type", "client_credentials");
            serializer.append_pair("client_id", service_key.clientid.as_str());
            serializer.append_pair("client_secret", service_key.clientsecret.as_str());
            serializer.finish()
        })
        .send()
        .await
        .map_err(ProviderError::from)?;

    if !response.status().is_success() {
        return Err(utils::http_status_error_from_response_logged(
            provider_id,
            "sap_ai_core",
            "OAuth token exchange",
            response,
        )
        .await);
    }

    let body = utils::response_text_bounded(
        response,
        utils::MAX_PROVIDER_ERROR_RESPONSE_BYTES,
        "SAP AI Core token response",
    )
    .await?;
    let token = serde_json::from_str::<SapAiCoreTokenResponse>(&body).map_err(|_| {
        ProviderError::classified(
            provider_id,
            agena_provider::ProviderErrorKind::MalformedResponse,
            "invalid SAP AI Core token response",
            false,
        )
    })?;
    Ok(CachedCredential::new(
        token.access_token,
        token
            .expires_in
            .and_then(|seconds| i64::try_from(seconds).ok())
            .map(|seconds| {
                chrono::Utc::now()
                    .timestamp_millis()
                    .saturating_add(seconds.saturating_mul(1_000))
            }),
    ))
}

pub fn parse_sap_ai_core_service_key(raw: &str) -> Result<SapAiCoreServiceKey, serde_json::Error> {
    serde_json::from_str(raw)
}

pub fn should_retry_credential(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
}

fn normalize_optional_text(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn normalize_expires_at_ms(value: i64) -> Option<i64> {
    (value > 0).then_some(value)
}

#[cfg(test)]
mod gitlab_credential_tests {
    use super::*;
    use agena_provider::{CredentialIssuer, ProviderErrorKind};

    #[tokio::test]
    async fn gitlab_access_requires_a_verified_origin_on_each_store_read() {
        let auth = |enterprise_url: Option<&str>| AuthData::OAuth {
            issuer: Some(CredentialIssuer::Gitlab),
            access: "access-token".to_owned(),
            refresh: String::new(),
            expires_at_ms: 0,
            id_token: None,
            account_id: None,
            chatgpt_account_is_fedramp: false,
            enterprise_url: enterprise_url.map(str::to_owned),
            user: None,
        };
        let verified = auth(Some("https://gitlab.example.test:443/oauth/authorize"));
        let current = Arc::new(Mutex::new(verified.clone()));
        let managed = ManagedCredential::auth_data_shared_with_store(
            "GitLab access",
            "gitlab",
            Arc::new(Mutex::new(verified)),
            AuthSecretSelector::AccessOrApiKey,
            AuthRefreshStrategy::GitlabOAuth {
                instance_url: "https://gitlab.example.test".to_owned(),
            },
            InlineAuthStore(current.clone()),
        );
        assert_eq!(managed.resolve().await.unwrap(), "access-token");

        *current.lock().await = auth(None);
        let error = managed.resolve().await.unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(ProviderErrorKind::Authentication)
        );
        assert!(error.to_string().contains("Sign in again"));
        assert!(!error.retryable());
    }
}

#[cfg(test)]
mod google_adc_credential_tests {
    use super::*;
    use agena_provider::ProviderErrorKind;
    use agena_provider_google_auth::GoogleAdcError;

    #[test]
    fn adc_resolution_preserves_failure_kinds_and_retryability() {
        let error = |kind| {
            google_adc_error(
                "google",
                GoogleAdcResolvedError {
                    kind,
                    error: GoogleAdcError::Token("fixture diagnostic".to_owned()),
                },
            )
        };
        let config = error(GoogleAdcErrorKind::Configuration);
        assert!(matches!(config, ProviderError::Config(_)));
        assert!(config.to_string().contains("fixture diagnostic"));

        let auth = error(GoogleAdcErrorKind::Authentication);
        assert_eq!(
            auth.provider_error_kind(),
            Some(ProviderErrorKind::Authentication)
        );
        assert!(!auth.retryable());

        let transient = error(GoogleAdcErrorKind::Transient);
        assert_eq!(
            transient.provider_error_kind(),
            Some(ProviderErrorKind::Unavailable)
        );
        assert!(transient.retryable());
    }
}
