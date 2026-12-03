use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use agena_mcp_client::{HttpAuth, ServerSpec, protocol::ToolDescriptor};
use agena_plugin_host::sdk::CallerIdentity;
use tokio::{
    sync::{OnceCell, watch},
    time::Instant,
};

use super::*;

const CACHE_ENTRIES: usize = 128;
pub(super) const CATALOG_TTL: Duration = Duration::from_secs(15);
pub(super) const CACHEABLE_CATALOG_BYTES: usize = 512 * 1024;

type CacheSlot<V> = Arc<tokio::sync::Mutex<Option<V>>>;

pub(super) struct CatalogCache<K, V>(Mutex<VecDeque<(K, CacheSlot<V>)>>);

impl<K, V> Default for CatalogCache<K, V> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: PartialEq, V> CatalogCache<K, V> {
    pub fn slot(&self, key: K) -> CacheSlot<V> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = if let Some(index) = entries.iter().position(|(k, _)| k == &key) {
            entries.remove(index).expect("located cache entry")
        } else {
            if entries.len() == CACHE_ENTRIES {
                entries.pop_front();
            }
            (key, Arc::default())
        };
        let slot = Arc::clone(&entry.1);
        entries.push_back(entry);
        slot
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct DiscoveryScope {
    pub server: String,
    pub workspace: Option<String>,
    pub roots: Option<Vec<PathBuf>>,
    pub session: i64,
    pub caller: Option<CallerIdentity>,
    pub channel: Option<[u8; 32]>,
}

pub(super) struct DescriptorCatalog {
    pub tools: Arc<Vec<ToolDescriptor>>,
    pub instructions: Option<String>,
}

pub(super) struct DiscoverySnapshot {
    pub spec: ServerSpec,
    pub credential: CredentialRevision,
    pub grant: CatalogGrant,
    pub catalog: Arc<DescriptorCatalog>,
    pub changes: Option<(watch::Receiver<u64>, u64)>,
    pub expires_at: Instant,
}

impl DiscoverySnapshot {
    pub fn is_current(&self, spec: &ServerSpec, credential: Option<&CredentialRevision>) -> bool {
        self.expires_at > Instant::now()
            && &self.spec == spec
            && Some(&self.credential) == credential
            && self
                .changes
                .as_ref()
                .is_none_or(|(changes, generation)| *changes.borrow() == *generation)
    }
}

pub(super) struct AppCatalog {
    pub tools: Arc<Vec<ToolDescriptor>>,
    pub revision: OnceCell<String>,
    pub generation: Option<u64>,
    pub scope: Option<[u8; 32]>,
    pub credential: Option<CredentialRevision>,
    pub fetched_at: Instant,
}

impl AppCatalog {
    pub fn is_current(
        &self,
        tools: &Arc<Vec<ToolDescriptor>>,
        generation: Option<u64>,
        scope: Option<[u8; 32]>,
        credential: Option<&CredentialRevision>,
        ttl: Duration,
    ) -> bool {
        scope.is_some()
            && credential.is_some()
            && self.scope == scope
            && self.credential.as_ref() == credential
            && self.generation == generation
            && Arc::ptr_eq(&self.tools, tools)
            && self.fetched_at.elapsed() < ttl
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum CredentialRevision {
    Configured,
    Environment(Option<[u8; 32]>),
    Store {
        modified: SystemTime,
        #[cfg(unix)]
        identity: (u64, u64, i64, i64),
    },
}

pub(super) async fn credential_revision(spec: &ServerSpec) -> Option<CredentialRevision> {
    let ServerSpec::Http { auth, .. } = spec else {
        return Some(CredentialRevision::Configured);
    };
    match auth {
        Some(HttpAuth::BearerFromEnv(name)) => Some(CredentialRevision::Environment(
            std::env::var(name)
                .ok()
                .map(|token| Sha256::digest(token).into()),
        )),
        Some(HttpAuth::BearerFromStore | HttpAuth::OAuth { .. }) => {
            // Agena's file-backed credential stores atomically replace files
            // within this directory on every write. Observe the directory
            // revision without loading or retaining any credentials.
            let path = agena_storage_layout::StorageLayout::current().secrets_dir();
            let metadata = tokio::fs::metadata(path).await.ok()?;
            #[cfg(unix)]
            use std::os::unix::fs::MetadataExt;
            Some(CredentialRevision::Store {
                modified: metadata.modified().ok()?,
                #[cfg(unix)]
                identity: (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                ),
            })
        }
        _ => Some(CredentialRevision::Configured),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_catalog_requires_the_same_peer_policy_credentials_and_generation() {
        let tools = Arc::new(Vec::new());
        let mut snapshot = AppCatalog {
            tools: Arc::clone(&tools),
            revision: OnceCell::new(),
            generation: Some(1),
            scope: Some([1; 32]),
            credential: Some(CredentialRevision::Configured),
            fetched_at: Instant::now(),
        };
        let credential = snapshot.credential.as_ref();
        assert!(snapshot.is_current(&tools, Some(1), Some([1; 32]), credential, CATALOG_TTL));
        assert!(!snapshot.is_current(
            &Arc::default(),
            Some(1),
            Some([1; 32]),
            credential,
            CATALOG_TTL
        ));
        assert!(!snapshot.is_current(&tools, Some(1), Some([2; 32]), credential, CATALOG_TTL));
        assert!(!snapshot.is_current(&tools, Some(2), Some([1; 32]), credential, CATALOG_TTL));
        assert!(!snapshot.is_current(
            &tools,
            Some(1),
            Some([1; 32]),
            Some(&CredentialRevision::Environment(None)),
            CATALOG_TTL,
        ));
        snapshot.fetched_at -= CATALOG_TTL;
        assert!(!snapshot.is_current(
            &tools,
            Some(1),
            Some([1; 32]),
            snapshot.credential.as_ref(),
            CATALOG_TTL,
        ));
    }
}
