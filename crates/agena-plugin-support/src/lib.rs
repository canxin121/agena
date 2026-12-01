//! Shared foundation helpers, policies, icons, and documentation tables for
//! Agena's split bundled-plugin crates.

pub mod artifact_file;
pub mod env_secret;
pub mod icons;
pub mod network_policy;
pub mod permissions;
pub mod plugin_metadata;
pub mod plugin_settings_docs;
pub mod plugin_tool_docs;
pub mod provider_tool_docs;
pub mod sandbox_operations;
pub mod worker;

pub static BLOCKING_PLUGIN_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
