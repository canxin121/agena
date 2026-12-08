//! Session orchestration and bounded kernel projections.
/// Transactional session kernel bridge, bounded input projection, and replay helpers.
pub mod kernel;
mod manager;
pub use agena_runtime_session_core::model;
pub(crate) mod cost;
mod processor;
pub(crate) mod usage;
pub use agena_runtime_session_core::model::Session;
pub use manager::{SessionManager, SessionScopeReconfiguration};
pub use processor::SessionProcessor;
