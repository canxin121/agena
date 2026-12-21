use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use agena_domain::Model;
use agena_provider::{
    AuthDiscoverModelsRequest, AuthMethodDescriptor, AuthMethodId, AuthResolveReason,
    AuthResolveRequest, AuthSignRequest, AuthSignResponse, CredentialId, CredentialLifecycleState,
    CredentialSummary, ProviderErrorKind, REDACTED_CONFIG_VALUE, SapAiCoreServiceKey,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use super::auth::{
    CredentialVault, ProviderAuthMethod, StoredCredential, registry::unsupported,
    validate_endpoint_override, vault::now_ms,
};
use crate::ProviderError;

const REFRESH_WINDOW_MS: i64 = 60_000;
pub(crate) const MAX_CREDENTIAL_ATTEMPTS: usize = 3;
static AUTH_OPERATIONS: Semaphore = Semaphore::const_new(32);

/// Resolved request-time authentication material produced by a `ProviderAuthMethod`.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedAuthMaterial {
    /// HTTP headers to attach to outgoing provider requests.
    pub headers: BTreeMap<String, String>,
    /// Query parameters to append to outgoing provider requests.
    pub query_params: BTreeMap<String, String>,
    /// Validated endpoint base URL override returned by the auth method, if any.
    pub endpoint_override: Option<String>,
    /// Optional expiration timestamp in Unix milliseconds.
    pub expires_at_ms: Option<i64>,
    /// Stable non-secret fingerprint of the authenticated principal.
    pub principal_fingerprint: String,
    /// Vault credential version from which this material was resolved, if backed by a stored credential.
    pub credential_version: Option<u64>,
}

impl fmt::Debug for ResolvedAuthMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAuthMaterial")
            .field("headers", &REDACTED_CONFIG_VALUE)
            .field("query_params", &REDACTED_CONFIG_VALUE)
            .field(
                "endpoint_override",
                &self
                    .endpoint_override
                    .as_ref()
                    .map(|_| REDACTED_CONFIG_VALUE),
            )
            .field("expires_at_ms", &self.expires_at_ms)
            .field("principal_fingerprint", &REDACTED_CONFIG_VALUE)
            .field("credential_version", &self.credential_version)
            .finish()
    }
}

impl ResolvedAuthMaterial {
    pub(crate) fn differs_on_wire(&self, other: &Self) -> bool {
        self.query_params != other.query_params
            || self.endpoint_override != other.endpoint_override
            || self.headers.len() != other.headers.len()
            || self.headers.iter().any(|(name, value)| {
                !other.headers.iter().any(|(other_name, other_value)| {
                    name.eq_ignore_ascii_case(other_name) && value == other_value
                })
            })
    }
}

#[derive(Clone)]
struct CachedResolution {
    material: Arc<ResolvedAuthMaterial>,
    staged_expires_at_ms: Option<i64>,
}

impl CachedResolution {
    fn usable(&self, now: i64) -> bool {
        self.staged_expires_at_ms
            .is_none_or(|expires| expires > now)
            && self
                .material
                .expires_at_ms
                .is_none_or(|expires| expires > now)
    }

    fn near_expiry(&self, now: i64) -> bool {
        self.material
            .expires_at_ms
            .is_some_and(|expires| expires <= now.saturating_add(REFRESH_WINDOW_MS))
    }

    fn fresh(&self, now: i64) -> bool {
        self.usable(now) && !self.near_expiry(now)
    }
}

#[derive(Default)]
struct AuthCache {
    resolved: Option<CachedResolution>,
    principal: Option<(Option<u64>, String)>,
    epoch: u64,
    refresh_attempt: u64,
    refresh_failure: Option<RefreshFailure>,
    sign_refresh_generation: u64,
}

#[derive(Clone, Copy)]
struct RefreshFailure {
    kind: ProviderErrorKind,
    retryable: bool,
    retry_after: Option<Duration>,
    should_retry: Option<bool>,
}

impl RefreshFailure {
    fn from_error(error: &ProviderError) -> Self {
        let fallback = if matches!(error, ProviderError::Config(_)) {
            ProviderErrorKind::Misconfiguration
        } else {
            ProviderErrorKind::Internal
        };
        Self {
            kind: error.provider_error_kind().unwrap_or(fallback),
            retryable: error.retryable(),
            retry_after: error.retry_after(),
            should_retry: error.should_retry(),
        }
    }

    fn into_error(self, method: &AuthMethodId) -> ProviderError {
        ProviderError::ProviderClassified {
            provider: method.to_string(),
            message: "concurrent provider auth refresh failed".into(),
            kind: self.kind,
            retryable: self.retryable,
            retry_after: self.retry_after,
            should_retry: self.should_retry,
        }
    }
}

pub(crate) struct SignatureObservation {
    pub(crate) credential_version: Option<u64>,
    pub(crate) principal_fingerprint: String,
    refresh_generation: u64,
}

enum CredentialCommit {
    Current(Option<u64>),
    Conflict,
}

struct ManagedCredentialInner {
    method: Arc<dyn ProviderAuthMethod>,
    vault: Arc<CredentialVault>,
    credential_id: Option<CredentialId>,
    config: BTreeMap<String, Value>,
    explicit_base_url: Option<String>,
    allow_staged: bool,
    cache: Mutex<AuthCache>,
    refresh: Arc<AsyncMutex<()>>,
}

/// Shared request-time authentication for one configured provider.
#[derive(Clone)]
pub struct ManagedCredential {
    inner: Arc<ManagedCredentialInner>,
}

impl fmt::Debug for ManagedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedCredential")
            .field("method_id", self.method_id())
            .field("credential_id", &self.credential_id())
            .finish_non_exhaustive()
    }
}

impl ManagedCredential {
    /// Creates a `ManagedCredential` bound to active credentials in `vault`.
    pub fn new(
        method: Arc<dyn ProviderAuthMethod>,
        vault: Arc<CredentialVault>,
        credential_id: Option<CredentialId>,
        config: BTreeMap<String, Value>,
        explicit_base_url: Option<String>,
    ) -> Self {
        Self::with_lifecycle(
            method,
            vault,
            credential_id,
            config,
            explicit_base_url,
            false,
        )
    }

    /// Permit staged credentials during an editor preview. Their vault expiry
    /// also bounds the lifetime of any cached authentication.
    pub(crate) fn with_lifecycle(
        method: Arc<dyn ProviderAuthMethod>,
        vault: Arc<CredentialVault>,
        credential_id: Option<CredentialId>,
        config: BTreeMap<String, Value>,
        explicit_base_url: Option<String>,
        allow_staged: bool,
    ) -> Self {
        let refresh = credential_id
            .as_ref()
            .map_or_else(Arc::default, |id| vault.refresh_lock(id));
        Self {
            inner: Arc::new(ManagedCredentialInner {
                method,
                vault,
                credential_id,
                config,
                explicit_base_url,
                allow_staged,
                cache: Mutex::default(),
                refresh,
            }),
        }
    }

    /// Returns the authentication method identifier.
    pub fn method_id(&self) -> &AuthMethodId {
        &self.descriptor().id
    }

    /// Returns the authentication method descriptor.
    pub fn descriptor(&self) -> &AuthMethodDescriptor {
        self.inner.method.descriptor()
    }

    /// Returns the vault credential identifier, if this method uses a stored credential.
    pub fn credential_id(&self) -> Option<&CredentialId> {
        self.inner.credential_id.as_ref()
    }

    /// Returns `true` if the authentication method supports per-request signing.
    pub fn supports_request_signing(&self) -> bool {
        self.descriptor().supports_request_signing
    }

    /// Resolves authentication material, using the in-memory cache unless `force_refresh` or near expiry.
    pub async fn resolve_auth(
        &self,
        force_refresh: bool,
        reason: AuthResolveReason,
    ) -> Result<ResolvedAuthMaterial, ProviderError> {
        Ok(self
            .resolve_cached(force_refresh, reason, None)
            .await?
            .as_ref()
            .clone())
    }

    pub(crate) async fn resolve_for_request(
        &self,
    ) -> Result<Arc<ResolvedAuthMaterial>, ProviderError> {
        self.resolve_cached(false, AuthResolveReason::Initial, None)
            .await
    }

    pub(crate) async fn refresh_rejected_auth(
        &self,
        rejected: &Arc<ResolvedAuthMaterial>,
    ) -> Result<Arc<ResolvedAuthMaterial>, ProviderError> {
        self.resolve_cached(true, AuthResolveReason::Unauthorized401, Some(rejected))
            .await
    }

    async fn resolve_cached(
        &self,
        force_refresh: bool,
        reason: AuthResolveReason,
        rejected: Option<&Arc<ResolvedAuthMaterial>>,
    ) -> Result<Arc<ResolvedAuthMaterial>, ProviderError> {
        let (observed, observed_attempt) = {
            let cache = self.cache();
            (cache.resolved.clone(), cache.refresh_attempt)
        };
        if !force_refresh
            && let Some(cached) = &observed
            && cached.fresh(now_ms())
        {
            return Ok(cached.material.clone());
        }

        let refresh = self.inner.refresh.clone().lock_owned().await;
        let (current, epoch, concurrent_failure) = {
            let cache = self.cache();
            let concurrent_failure = cache
                .refresh_failure
                .filter(|_| cache.refresh_attempt != observed_attempt);
            (cache.resolved.clone(), cache.epoch, concurrent_failure)
        };
        let baseline = rejected.or(observed.as_ref().map(|cached| &cached.material));
        let now = now_ms();
        if let Some(cached) = &current {
            let newer = baseline.is_none_or(|baseline| !Arc::ptr_eq(baseline, &cached.material));
            if (!force_refresh && cached.fresh(now)) || (newer && cached.usable(now)) {
                return Ok(cached.material.clone());
            }
        }
        if let Some(failure) = concurrent_failure {
            return Err(failure.into_error(self.method_id()));
        }
        let near_expiry = !force_refresh
            && current
                .as_ref()
                .is_some_and(|cached| cached.near_expiry(now));
        let prior_version = rejected
            .and_then(|material| material.credential_version)
            .or_else(|| {
                current
                    .as_ref()
                    .and_then(|cached| cached.material.credential_version)
            });
        let reason = if near_expiry {
            AuthResolveReason::ExpiringSoon
        } else {
            reason
        };
        let force_refresh = force_refresh || near_expiry;

        let permit = AUTH_OPERATIONS
            .acquire()
            .await
            .expect("auth operation semaphore remains open");
        let credential = self.clone();
        // A provider may rotate its token before returning. Keep the flight and
        // its conditional commit alive if the originating request is cancelled.
        tokio::spawn(async move {
            let (_refresh, _permit) = (refresh, permit);
            let result = credential
                .resolve_and_commit(force_refresh, reason, prior_version, epoch)
                .await;
            if force_refresh {
                let mut cache = credential.cache();
                if cache.epoch == epoch {
                    cache.refresh_attempt = cache.refresh_attempt.wrapping_add(1);
                    cache.refresh_failure = result.as_ref().err().map(RefreshFailure::from_error);
                }
            }
            result
        })
        .await
        .map_err(auth_task_error)?
    }

    async fn resolve_and_commit(
        &self,
        force_refresh: bool,
        reason: AuthResolveReason,
        prior_version: Option<u64>,
        mut epoch: u64,
    ) -> Result<Arc<ResolvedAuthMaterial>, ProviderError> {
        for attempt in 0..MAX_CREDENTIAL_ATTEMPTS {
            let stored = self.load_credential().await?;
            let stored_version = stored.as_ref().map(|credential| credential.version);
            // A different handle may already have rotated the rejected payload.
            let force = attempt == 0
                && force_refresh
                && prior_version.is_none_or(|version| Some(version) == stored_version);
            let reason = if force || attempt == 0 && !force_refresh {
                reason
            } else {
                AuthResolveReason::Initial
            };
            let response = self
                .inner
                .method
                .resolve_for_provider(
                    AuthResolveRequest {
                        method_id: self.method_id().clone(),
                        config: self.inner.config.clone(),
                        credential_payload: stored
                            .as_ref()
                            .map(|credential| credential.payload.clone()),
                        force_refresh: force,
                        reason,
                    },
                    self.inner.explicit_base_url.as_deref(),
                )
                .await?;

            let endpoint_override = response
                .endpoint_override
                .as_deref()
                .map(|endpoint| {
                    validate_endpoint_override(
                        endpoint,
                        &self.descriptor().allowed_endpoint_hosts,
                        self.inner.explicit_base_url.as_deref(),
                    )
                })
                .transpose()?;
            let CredentialCommit::Current(credential_version) = self
                .commit_update(
                    stored.as_ref(),
                    response.updated_credential_payload,
                    response.updated_summary,
                    &response.principal_fingerprint,
                )
                .await?
            else {
                continue;
            };
            let material = Arc::new(ResolvedAuthMaterial {
                headers: response.headers,
                query_params: response.query_params,
                endpoint_override,
                expires_at_ms: response.expires_at_ms,
                principal_fingerprint: response.principal_fingerprint,
                credential_version,
            });
            let staged_expires_at_ms = stored.and_then(|credential| match credential.state {
                CredentialLifecycleState::Staged { expires_at_ms } => Some(expires_at_ms),
                CredentialLifecycleState::Active => None,
            });
            let resolved = CachedResolution {
                material: material.clone(),
                staged_expires_at_ms,
            };
            if !resolved.usable(now_ms()) {
                return Err(ProviderError::Config(format!(
                    "auth method {} returned expired credentials",
                    self.method_id()
                )));
            }

            let mut cache = self.cache();
            if cache.epoch == epoch {
                cache.principal =
                    Some((credential_version, material.principal_fingerprint.clone()));
                cache.resolved = Some(resolved);
                return Ok(material);
            }
            epoch = cache.epoch;
        }

        Err(credential_contention())
    }

    /// Signs an outgoing HTTP request using the authentication method's request-signing capability.
    pub async fn sign_request(
        &self,
        method: &str,
        url: &str,
        headers: BTreeMap<String, String>,
        body_sha256: &str,
        force_refresh: bool,
    ) -> Result<AuthSignResponse, ProviderError> {
        let (response, _) = self
            .sign_for_request(method, url, headers, body_sha256, force_refresh, None)
            .await?;
        Ok(response)
    }

    pub(crate) async fn sign_for_request(
        &self,
        method: &str,
        url: &str,
        headers: BTreeMap<String, String>,
        body_sha256: &str,
        force_refresh: bool,
        rejected: Option<&SignatureObservation>,
    ) -> Result<(AuthSignResponse, SignatureObservation), ProviderError> {
        if !self.supports_request_signing() {
            return Err(unsupported(self.descriptor(), "request signing"));
        }
        if body_sha256.len() != 64 || !body_sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ProviderError::Config(
                "request signing requires a hex SHA-256 body digest".into(),
            ));
        }

        let observed = rejected.map_or_else(
            || self.cache().sign_refresh_generation,
            |signed| signed.refresh_generation,
        );
        let refresh = if force_refresh {
            Some(self.inner.refresh.clone().lock_owned().await)
        } else {
            None
        };
        let generation = self.cache().sign_refresh_generation;
        let rejected_version = rejected.and_then(|signed| signed.credential_version);
        let request = AuthSignRequest {
            method_id: self.method_id().clone(),
            config: self.inner.config.clone(),
            credential_payload: None,
            method: method.to_owned(),
            url: url.to_owned(),
            headers,
            body_sha256: body_sha256.to_owned(),
            force_refresh: false,
        };
        let permit = AUTH_OPERATIONS
            .acquire()
            .await
            .expect("auth operation semaphore remains open");
        let credential = self.clone();
        tokio::spawn(async move {
            let (_refresh, _permit) = (refresh, permit);
            credential
                .sign_and_commit(
                    request,
                    force_refresh && observed == generation,
                    generation,
                    rejected_version,
                )
                .await
        })
        .await
        .map_err(auth_task_error)?
    }

    async fn sign_and_commit(
        &self,
        mut request: AuthSignRequest,
        force_refresh: bool,
        generation: u64,
        rejected_version: Option<u64>,
    ) -> Result<(AuthSignResponse, SignatureObservation), ProviderError> {
        for attempt in 0..MAX_CREDENTIAL_ATTEMPTS {
            let stored = self.load_credential().await?;
            let stored_version = stored.as_ref().map(|credential| credential.version);
            let force = force_refresh
                && attempt == 0
                && rejected_version.is_none_or(|version| Some(version) == stored_version);

            request.force_refresh = force;
            request.credential_payload =
                stored.as_ref().map(|credential| credential.payload.clone());
            let mut response = self.inner.method.sign_request(request.clone()).await?;
            let CredentialCommit::Current(credential_version) = self
                .commit_update(
                    stored.as_ref(),
                    response.updated_credential_payload.take(),
                    response.updated_summary.clone(),
                    &response.principal_fingerprint,
                )
                .await?
            else {
                continue;
            };
            if stored.as_ref().is_some_and(|credential| {
                matches!(
                    credential.state,
                    CredentialLifecycleState::Staged { expires_at_ms } if expires_at_ms <= now_ms()
                )
            }) {
                return Err(ProviderError::Config(
                    "staged credential expired during request signing".into(),
                ));
            }

            let mut cache = self.cache();
            if force {
                cache.sign_refresh_generation = cache.sign_refresh_generation.wrapping_add(1);
            }
            if cache
                .principal
                .as_ref()
                .is_none_or(|(version, _)| *version <= credential_version)
            {
                cache.principal =
                    Some((credential_version, response.principal_fingerprint.clone()));
            }
            if cache
                .resolved
                .as_ref()
                .map_or(credential_version != stored_version, |cached| {
                    cached.material.credential_version < credential_version
                })
            {
                cache.resolved = None;
                cache.epoch = cache.epoch.wrapping_add(1);
            }
            let observation = SignatureObservation {
                credential_version,
                principal_fingerprint: response.principal_fingerprint.clone(),
                refresh_generation: generation.wrapping_add(u64::from(force)),
            };
            return Ok((response, observation));
        }
        Err(credential_contention())
    }

    /// Discovers models through the authentication method's model-discovery RPC.
    pub async fn discover_models(
        &self,
        protocol: &str,
        base_url: Option<&str>,
    ) -> Result<Vec<Model>, ProviderError> {
        if !self.descriptor().supports_model_discovery {
            return Err(unsupported(self.descriptor(), "model discovery"));
        }
        if !self.descriptor().supports_protocol(protocol) {
            return Err(ProviderError::Config(format!(
                "auth method {} does not support adapter {protocol}",
                self.method_id()
            )));
        }
        let stored = self.load_credential().await?;
        let response = self
            .inner
            .method
            .discover_models(AuthDiscoverModelsRequest {
                method_id: self.method_id().clone(),
                config: self.inner.config.clone(),
                credential_payload: stored.map(|credential| credential.payload),
                protocol: protocol.to_owned(),
                base_url: base_url
                    .or(self.inner.explicit_base_url.as_deref())
                    .map(str::to_owned),
            })
            .await?;
        Ok(response.models)
    }

    /// Returns a non-secret prompt-cache scope derived from the method ID and principal fingerprint.
    pub fn prompt_cache_scope(&self) -> String {
        let cached = self
            .cache()
            .principal
            .as_ref()
            .map(|(_, fingerprint)| fingerprint.clone());
        let fingerprint = cached
            .or_else(|| {
                self.read_credential(&self.inner.vault)
                    .ok()
                    .flatten()
                    .map(|credential| credential.principal_fingerprint)
            })
            .or_else(|| {
                self.inner
                    .method
                    .static_principal_fingerprint(&self.inner.config)
            })
            .unwrap_or_default();
        format!(
            "{}:{}",
            self.method_id(),
            hex::encode(Sha256::digest(fingerprint.as_bytes()))
        )
    }

    /// Clears cached resolved auth material and principal metadata, forcing the next request to re-resolve.
    pub fn invalidate_cache(&self) {
        let mut cache = self.cache();
        cache.resolved = None;
        cache.principal = None;
        cache.refresh_failure = None;
        cache.epoch = cache.epoch.wrapping_add(1);
    }

    pub(crate) fn validate_binding(&self) -> Result<(), ProviderError> {
        self.read_credential(&self.inner.vault).map(|_| ())
    }

    fn read_credential(
        &self,
        vault: &CredentialVault,
    ) -> Result<Option<StoredCredential>, ProviderError> {
        let Some(id) = self.credential_id() else {
            return if self.descriptor().requires_credential {
                Err(ProviderError::Config(format!(
                    "auth method {} requires a stored credential",
                    self.method_id()
                )))
            } else {
                Ok(None)
            };
        };
        let record = vault
            .get_for_owner(
                id,
                self.method_id(),
                self.descriptor().owner_plugin.as_deref(),
            )?
            .ok_or_else(|| {
                ProviderError::Config(format!("credential {id} is missing or expired"))
            })?;
        if !self.inner.allow_staged && record.state != CredentialLifecycleState::Active {
            return Err(ProviderError::Config(format!(
                "credential {id} is staged and must be promoted"
            )));
        }
        Ok(Some(record))
    }

    async fn load_credential(&self) -> Result<Option<StoredCredential>, ProviderError> {
        let credential = self.clone();
        if self.credential_id().is_none() {
            return self.read_credential(&self.inner.vault);
        }
        self.inner
            .vault
            .run(move |vault| credential.read_credential(&vault))
            .await
    }

    async fn commit_update(
        &self,
        stored: Option<&StoredCredential>,
        payload: Option<Value>,
        summary: Option<CredentialSummary>,
        fingerprint: &str,
    ) -> Result<CredentialCommit, ProviderError> {
        let Some(stored) = stored else {
            if payload.is_some() {
                return Err(ProviderError::Config(format!(
                    "auth method {} returned a credential update without a vault reference",
                    self.method_id()
                )));
            }
            return Ok(CredentialCommit::Current(None));
        };
        let payload = payload.filter(|value| *value != stored.payload);
        let summary = summary.filter(|value| *value != stored.summary);
        let fingerprint =
            (fingerprint != stored.principal_fingerprint).then(|| fingerprint.to_owned());
        let version = stored.version;
        if payload.is_none() && summary.is_none() && fingerprint.is_none() {
            return Ok(CredentialCommit::Current(Some(version)));
        }

        let id = stored.id.clone();
        let payload = payload.unwrap_or_else(|| stored.payload.clone());
        self.inner
            .vault
            .run(move |vault| {
                Ok(
                    match vault.cas_update_payload(&id, version, payload, summary, fingerprint)? {
                        Some(credential) => CredentialCommit::Current(Some(credential.version)),
                        None => CredentialCommit::Conflict,
                    },
                )
            })
            .await
    }

    fn cache(&self) -> MutexGuard<'_, AuthCache> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

fn credential_contention() -> ProviderError {
    ProviderError::Provider("credential changed repeatedly during authentication".into())
}

fn auth_task_error(error: tokio::task::JoinError) -> ProviderError {
    let reason = if error.is_cancelled() {
        "cancelled"
    } else {
        "panicked"
    };
    ProviderError::Internal(format!("provider auth task {reason}"))
}

/// Parses a raw JSON SAP AI Core service key document.
pub fn parse_sap_ai_core_service_key(raw: &str) -> Result<SapAiCoreServiceKey, serde_json::Error> {
    serde_json::from_str(raw)
}

/// Returns `true` if an HTTP status code (`401 Unauthorized`) should trigger a credential refresh retry.
pub fn should_retry_credential(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
}
