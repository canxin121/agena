//! Runtime-owned coordination state for snapshot replacement and workers.

use std::sync::Arc;

use crate::{ReloadGate, RuntimeBackgroundTaskRegistry, SnapshotStore, TaskControl};

/// Concrete-runtime-independent holder for snapshot and worker coordination.
pub struct RuntimeControlState<S, E> {
    snapshot_store: SnapshotStore<S>,
    reload_gate: ReloadGate,
    background_tasks: RuntimeBackgroundTaskRegistry<E>,
    task_control: Arc<TaskControl>,
    tracing_reload_handle: Option<crate::TracingFilterReloadHandle>,
}

impl<S, E> RuntimeControlState<S, E>
where
    E: Send + Sync + 'static,
{
    /// Creates a new runtime control state initialized with `initial_snapshot` and an optional tracing reload handle.
    pub fn new(
        initial_snapshot: Arc<S>,
        tracing_reload_handle: Option<crate::TracingFilterReloadHandle>,
    ) -> Self {
        Self {
            snapshot_store: SnapshotStore::new(initial_snapshot),
            reload_gate: ReloadGate::default(),
            background_tasks: RuntimeBackgroundTaskRegistry::default(),
            task_control: Arc::new(TaskControl::default()),
            tracing_reload_handle,
        }
    }

    /// Returns the currently active immutable runtime snapshot.
    pub fn current_snapshot(&self) -> Arc<S> {
        self.snapshot_store.current()
    }

    /// Atomically replaces the active runtime snapshot and returns the previous one.
    pub fn swap_snapshot(&self, next: Arc<S>) -> Arc<S> {
        self.snapshot_store.swap(next)
    }

    /// Returns the mutex gate that serializes runtime reload operations.
    pub fn reload_gate(&self) -> &ReloadGate {
        &self.reload_gate
    }

    /// Returns the registry tracking active and recent runtime background tasks.
    pub fn background_tasks(&self) -> &RuntimeBackgroundTaskRegistry<E> {
        &self.background_tasks
    }

    /// Returns a reference to the shared worker-lifecycle shutdown controller.
    pub fn task_control(&self) -> &TaskControl {
        &self.task_control
    }

    /// Returns a cloned `Arc` handle to the shared worker-lifecycle shutdown controller.
    pub fn task_control_handle(&self) -> Arc<TaskControl> {
        Arc::clone(&self.task_control)
    }

    /// Drain cancelled worker futures before closing their persistence.
    pub(crate) async fn shutdown_and_wait(&self) {
        self.shutdown();
        tokio::join!(
            self.background_tasks.shutdown_and_wait(),
            self.task_control.shutdown_and_wait(),
        );
    }

    /// Reload the active tracing filter when a reload handle was configured.
    /// Returns `false` when no handle exists or the subscriber rejected it.
    pub fn reload_tracing_filter(&self, filter: tracing_subscriber::EnvFilter) -> bool {
        self.tracing_reload_handle
            .as_ref()
            .is_some_and(|handle| handle.reload(filter).is_ok())
    }

    /// Cancel registered background operations and stop maintenance loops in
    /// lifecycle order. Only the first caller owns shutdown notifications.
    pub fn shutdown(&self) -> bool {
        self.background_tasks.shutdown();
        self.task_control.shutdown()
    }
}

impl<S, E> Drop for RuntimeControlState<S, E> {
    fn drop(&mut self) {
        self.background_tasks.shutdown();
        self.task_control.shutdown();
    }
}
