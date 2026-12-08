use crate::{RuntimeSchedulingPolicy, WatchPathSet};

/// Immutable inputs consumed by runtime background loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeTaskState {
    watch_paths: WatchPathSet,
    scheduling: RuntimeSchedulingPolicy,
}

impl RuntimeTaskState {
    /// Creates a runtime task state with the given watched paths and default scheduling policy.
    pub fn new(watch_paths: WatchPathSet) -> Self {
        Self {
            watch_paths,
            scheduling: RuntimeSchedulingPolicy::default(),
        }
    }

    /// Returns the set of configuration and workspace paths watched for automatic reload.
    pub fn watch_paths(&self) -> &WatchPathSet {
        &self.watch_paths
    }

    /// Returns the active scheduling policy governing periodic refresh and watch intervals.
    pub fn scheduling(&self) -> RuntimeSchedulingPolicy {
        self.scheduling
    }
}
