use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

use agena_provider::{AuthMethodId, CredentialId, CredentialLifecycleState, CredentialSummary};
use agena_secret_store::{FileSecretStore, SecretStore, SecretStoreError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::ProviderError;

/// Secret-store namespace used for v2 provider credentials.
pub const CREDENTIAL_VAULT_NAMESPACE: &str = "agena.credentials.v2";
/// Default time-to-live (24 hours, in milliseconds) for staged credentials.
pub const DEFAULT_STAGED_CREDENTIAL_TTL_MS: i64 = 24 * 60 * 60 * 1000;

static VAULT_IO: agena_async::BlockingPool = agena_async::BlockingPool::new(4);

/// Full credential record stored in `CredentialVault`, including its secret payload.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredential {
    /// Unique vault credential identifier.
    pub id: CredentialId,
    /// Authentication method that owns this credential.
    pub method_id: AuthMethodId,
    /// Owning plugin key, or `None` for core/built-in methods.
    pub owner_plugin: Option<String>,
    /// Monotonically increasing optimistic-concurrency version.
    pub version: u64,
    /// Lifecycle state (`Active` or `Staged` with expiration).
    pub state: CredentialLifecycleState,
    /// Non-secret human-readable credential summary.
    pub summary: CredentialSummary,
    /// Non-secret principal fingerprint for cache scoping.
    pub principal_fingerprint: String,
    /// Secret JSON credential payload (redacted in `Debug` output).
    pub payload: Value,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: i64,
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredential")
            .field("metadata", &self.metadata())
            .field("payload", &agena_provider::REDACTED_CONFIG_VALUE)
            .finish()
    }
}

impl StoredCredential {
    /// Projects this credential into non-secret `StoredCredentialMetadata`.
    pub fn metadata(&self) -> StoredCredentialMetadata {
        StoredCredentialMetadata {
            id: self.id.clone(),
            method_id: self.method_id.clone(),
            owner_plugin: self.owner_plugin.clone(),
            version: self.version,
            state: self.state,
            summary: self.summary.clone(),
            principal_fingerprint: self.principal_fingerprint.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }

    fn next_version(&mut self) -> Result<(), ProviderError> {
        self.version = self
            .version
            .checked_add(1)
            .ok_or_else(|| ProviderError::Database("credential version is exhausted".into()))?;
        self.updated_at_ms = self.updated_at_ms.max(now_ms());
        Ok(())
    }

    fn is_expired(&self, now_ms: i64) -> bool {
        matches!(self.state, CredentialLifecycleState::Staged { expires_at_ms } if expires_at_ms <= now_ms)
    }
}

/// Non-secret metadata view of a `StoredCredential`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentialMetadata {
    /// Unique vault credential identifier.
    pub id: CredentialId,
    /// Authentication method that owns this credential.
    pub method_id: AuthMethodId,
    /// Owning plugin key, or `None` for core/built-in methods.
    pub owner_plugin: Option<String>,
    /// Monotonically increasing optimistic-concurrency version.
    pub version: u64,
    /// Lifecycle state (`Active` or `Staged` with expiration).
    pub state: CredentialLifecycleState,
    /// Non-secret human-readable credential summary.
    pub summary: CredentialSummary,
    /// Non-secret principal fingerprint for cache scoping.
    pub principal_fingerprint: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// Host-owned credentials in one injected secret-store namespace.
#[derive(Clone)]
pub struct CredentialVault {
    inner: Arc<VaultInner>,
}

struct VaultInner {
    store: Arc<dyn SecretStore>,
    refresh_locks: Mutex<BTreeMap<CredentialId, Weak<AsyncMutex<()>>>>,
}

impl CredentialVault {
    /// Creates a `CredentialVault` backed by the provided `SecretStore`.
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self {
            inner: Arc::new(VaultInner {
                store,
                refresh_locks: Mutex::default(),
            }),
        }
    }

    /// Creates a `CredentialVault` backed by a `FileSecretStore` under `secrets_dir`.
    pub fn at_secrets_dir(secrets_dir: impl Into<PathBuf>) -> Self {
        Self::new(Arc::new(FileSecretStore::at(
            secrets_dir,
            CREDENTIAL_VAULT_NAMESPACE,
        )))
    }

    /// Persists a new `Active` credential and returns the stored record.
    pub fn create_active(
        &self,
        method_id: AuthMethodId,
        owner_plugin: Option<String>,
        summary: CredentialSummary,
        principal_fingerprint: String,
        payload: Value,
    ) -> Result<StoredCredential, ProviderError> {
        self.create(
            method_id,
            owner_plugin,
            summary,
            principal_fingerprint,
            payload,
            CredentialLifecycleState::Active,
        )
    }

    /// Sweeps expired staged entries and persists a new `Staged` credential expiring after `ttl_ms`.
    pub fn create_staged(
        &self,
        method_id: AuthMethodId,
        owner_plugin: Option<String>,
        summary: CredentialSummary,
        principal_fingerprint: String,
        payload: Value,
        ttl_ms: i64,
    ) -> Result<StoredCredential, ProviderError> {
        self.sweep_expired_staged()?;
        self.create(
            method_id,
            owner_plugin,
            summary,
            principal_fingerprint,
            payload,
            CredentialLifecycleState::Staged {
                expires_at_ms: now_ms().saturating_add(ttl_ms),
            },
        )
    }

    fn create(
        &self,
        method_id: AuthMethodId,
        owner_plugin: Option<String>,
        summary: CredentialSummary,
        principal_fingerprint: String,
        payload: Value,
        state: CredentialLifecycleState,
    ) -> Result<StoredCredential, ProviderError> {
        let now = now_ms();
        let mut credential = StoredCredential {
            id: CredentialId::generate(),
            method_id,
            owner_plugin,
            version: 1,
            state,
            summary,
            principal_fingerprint,
            payload,
            created_at_ms: now,
            updated_at_ms: now,
        };
        loop {
            if self.swap(None, &credential)? {
                return Ok(credential);
            }
            credential.id = CredentialId::generate();
        }
    }

    /// Promotes a non-expired `Staged` credential to `Active` using compare-and-swap.
    pub fn promote_staged(&self, id: &CredentialId) -> Result<StoredCredential, ProviderError> {
        loop {
            let Some((raw, mut credential)) = self.get_entry(id)? else {
                return Err(ProviderError::Config(format!(
                    "credential {id} is missing or expired"
                )));
            };
            if credential.state == CredentialLifecycleState::Active {
                return Ok(credential);
            }
            credential.next_version()?;
            if credential.is_expired(credential.updated_at_ms) {
                self.delete_matching(id.as_ref(), &raw)?;
                continue;
            }
            credential.state = CredentialLifecycleState::Active;
            if self.swap(Some(&raw), &credential)? {
                return Ok(credential);
            }
        }
    }

    /// Retrieves a non-expired credential by `id`, deleting it if staged and expired.
    pub fn get(&self, id: &CredentialId) -> Result<Option<StoredCredential>, ProviderError> {
        Ok(self.get_entry(id)?.map(|(_, credential)| credential))
    }

    /// Retrieves a credential by `id` and verifies it belongs to `expected_method` and `expected_owner`.
    pub fn get_for_owner(
        &self,
        id: &CredentialId,
        expected_method: &AuthMethodId,
        expected_owner: Option<&str>,
    ) -> Result<Option<StoredCredential>, ProviderError> {
        let credential = self.get(id)?;
        if credential.as_ref().is_some_and(|credential| {
            &credential.method_id != expected_method
                || credential.owner_plugin.as_deref() != expected_owner
        }) {
            return Err(ProviderError::Config(format!(
                "credential {id} is not owned by the selected auth method {expected_method}"
            )));
        }
        Ok(credential)
    }

    /// Lists non-secret metadata for all non-expired credentials in the vault.
    pub fn list_metadata(&self) -> Result<Vec<StoredCredentialMetadata>, ProviderError> {
        let mut metadata = Vec::new();
        self.visit_current(|credential| metadata.push(credential.metadata()))?;
        Ok(metadata)
    }

    /// Deletes the credential with `id`, returning `true` if a record was removed.
    pub fn delete(&self, id: &CredentialId) -> Result<bool, ProviderError> {
        while let Some(raw) = self
            .inner
            .store
            .get_secret(id.as_ref())
            .map_err(store_error)?
        {
            if self.delete_matching(id.as_ref(), &raw)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Atomically updates a credential's payload, summary, and fingerprint if its version matches `expected_version`.
    pub fn cas_update_payload(
        &self,
        id: &CredentialId,
        expected_version: u64,
        new_payload: Value,
        new_summary: Option<CredentialSummary>,
        new_fingerprint: Option<String>,
    ) -> Result<Option<StoredCredential>, ProviderError> {
        let Some((raw, mut credential)) = self.get_entry(id)? else {
            return Ok(None);
        };
        if credential.version != expected_version {
            return Ok(None);
        }
        credential.payload = new_payload;
        if let Some(summary) = new_summary {
            credential.summary = summary;
        }
        if let Some(fingerprint) = new_fingerprint {
            credential.principal_fingerprint = fingerprint;
        }
        credential.next_version()?;
        if credential.is_expired(credential.updated_at_ms) {
            self.delete_matching(id.as_ref(), &raw)?;
            return Ok(None);
        }
        Ok(self.swap(Some(&raw), &credential)?.then_some(credential))
    }

    /// Deletes all expired `Staged` credentials and returns the number removed.
    pub fn sweep_expired_staged(&self) -> Result<usize, ProviderError> {
        self.visit_current(|_| ())
    }

    fn get_entry(
        &self,
        id: &CredentialId,
    ) -> Result<Option<(String, StoredCredential)>, ProviderError> {
        while let Some(raw) = self
            .inner
            .store
            .get_secret(id.as_ref())
            .map_err(store_error)?
        {
            let credential = decode(id.as_ref(), &raw)?;
            if !credential.is_expired(now_ms()) {
                return Ok(Some((raw, credential)));
            }
            if self.delete_matching(id.as_ref(), &raw)? {
                break;
            }
        }
        Ok(None)
    }

    fn visit_current(
        &self,
        mut visit: impl FnMut(StoredCredential),
    ) -> Result<usize, ProviderError> {
        let now = now_ms();
        let mut swept = 0;
        for (key, raw) in self.inner.store.list_secrets().map_err(store_error)? {
            let credential = decode(&key, &raw)?;
            if credential.is_expired(now) {
                swept += usize::from(self.delete_matching(&key, &raw)?);
            } else {
                visit(credential);
            }
        }
        Ok(swept)
    }

    fn swap(
        &self,
        expected: Option<&str>,
        credential: &StoredCredential,
    ) -> Result<bool, ProviderError> {
        let raw = serde_json::to_string(credential)
            .map_err(|_| ProviderError::Database("could not encode stored credential".into()))?;
        self.inner
            .store
            .compare_and_swap_secret(credential.id.as_ref(), expected, &raw)
            .map_err(store_error)
    }

    fn delete_matching(&self, key: &str, expected: &str) -> Result<bool, ProviderError> {
        self.inner
            .store
            .delete_secret_if_matches(key, expected)
            .map_err(store_error)
    }

    pub(crate) async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(Self) -> Result<T, ProviderError> + Send + 'static,
    ) -> Result<T, ProviderError> {
        let vault = self.clone();
        VAULT_IO
            .run(move || operation(vault))
            .await
            .map_err(|error| {
                ProviderError::Internal(format!("credential vault worker failed: {error}"))
            })?
    }

    pub(crate) fn refresh_lock(&self, id: &CredentialId) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .inner
            .refresh_locks
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        locks.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(AsyncMutex::default());
        locks.insert(id.clone(), Arc::downgrade(&lock));
        lock
    }
}

fn decode(key: &str, raw: &str) -> Result<StoredCredential, ProviderError> {
    let credential: StoredCredential = serde_json::from_str(raw)
        .map_err(|_| ProviderError::Database("invalid stored credential".into()))?;
    if credential.id.as_ref() != key {
        return Err(ProviderError::Database(
            "stored credential ID does not match its key".into(),
        ));
    }
    Ok(credential)
}

fn store_error(error: SecretStoreError) -> ProviderError {
    ProviderError::Database(error.to_string())
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
