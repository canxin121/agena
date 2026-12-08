//! Internal activity observations for notifications and runtime invalidation.

/// In-memory activity registry tracking live runtime, monitor, and background-task observations.
pub mod registry;
pub(crate) mod state;

pub(crate) use registry::ActivityRegistry;
pub(crate) use state::{
    ActivityRuntimeState, BackgroundCompletionBridge, MonitorActivityBridge,
    RuntimeTaskActivityBridge, upsert_agent_activity_from_meta,
};
