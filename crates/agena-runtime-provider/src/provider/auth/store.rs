use crate::ProviderError;
use std::sync::Mutex;

static AUTH_STORE_WRITES: Mutex<()> = Mutex::new(());

use agena_provider::AuthData;

static AUTH_STORE_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(8);

pub(crate) async fn run_auth_store_operation<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    AUTH_STORE_WORKERS.run(operation).await.map_err(|error| {
        ProviderError::Config(format!("credential store worker failed: {error}"))
    })?
}

/// Persistence for provider authentication data.
pub trait AuthStore: Send + Sync {
    fn get(&self, provider_id: &str) -> Result<Option<AuthData>, ProviderError>;
    fn set(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError>;
    fn remove(&self, provider_id: &str) -> Result<(), ProviderError>;

    /// Share a refresh lock across independently constructed handles to the
    /// same backing store. The default uses the manager's shared handle.
    fn refresh_scope(&self) -> Option<String> {
        None
    }

    fn commit_login(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError> {
        with_auth_store_write(|| self.set(provider_id, auth))
    }

    fn forget_login(&self, provider_id: &str) -> Result<(), ProviderError> {
        with_auth_store_write(|| self.remove(provider_id))
    }

    /// Returns the credential that is current after the transaction.
    fn replace_if_current(
        &self,
        provider_id: &str,
        expected: &AuthData,
        updated: AuthData,
    ) -> Result<Option<AuthData>, ProviderError> {
        with_auth_store_write(|| {
            let current = self.get(provider_id)?;
            if current.as_ref() != Some(expected) {
                return Ok(current);
            }
            self.set(provider_id, updated.clone())?;
            Ok(Some(updated))
        })
    }
}

/// Serialize updates and conditional refresh commits through the same
/// process-wide transaction lock, including manual logins and removals.
pub(crate) fn with_auth_store_write<T>(write: impl FnOnce() -> T) -> T {
    let _guard = AUTH_STORE_WRITES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    write()
}
