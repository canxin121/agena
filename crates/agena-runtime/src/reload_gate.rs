use tokio::sync::{Mutex, MutexGuard};

/// Serializes runtime snapshot reload operations.
#[derive(Default)]
pub struct ReloadGate {
    lock: Mutex<()>,
}

impl ReloadGate {
    /// Acquires exclusive access to perform a runtime reload.
    pub async fn acquire(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().await
    }
}
