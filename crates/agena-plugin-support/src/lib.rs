//! Shared foundation helpers, policies, icons, and documentation tables for
//! Agena's split bundled-plugin crates.
//!
//! ## Architecture and Responsibilities
//!
//! This crate provides host-aligned utilities that bundled plugins share
//! without depending on `agena-bundled-plugins` or duplicating policy logic:
//!
//! - `permissions` — host-backed path permission checks and blocking-worker
//!   `PathFilter` adapters (`PluginPermissions`, `read_filter`, `require_path`).
//! - `network_policy` — outbound HTTP/browser target validation, synthetic
//!   Fake-IP range enforcement, and pinned route preparation (`WebNetworkConfig`,
//!   `prepare_pinned_http_route`).
//! - `sandbox_operations` — sandboxed file reads, media inspection, and HTTP
//!   route wrapping delegated through `HostClient::prepare_worker_sandbox`.
//! - `worker` — client and wire protocol for isolated native bundled-worker
//!   subprocesses (`execute_bundled_worker`, `prepare_bundled_worker`).
//! - `artifact_file` — bounded, atomic persistence for plugin-generated files.
//! - `env_secret` — environment-variable credential lookup helper.
//! - `icons` and `plugin_metadata` — embedded SVG assets and data-URI encoding.
//! - `plugin_tool_docs`, `plugin_settings_docs`, and `provider_tool_docs` —
//!   localized UI documentation overlays applied at static registration time.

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

/// Shared concurrency limiter for blocking filesystem and artifact tasks
/// spawned by bundled plugins (maximum 32 concurrent workers).
pub static BLOCKING_PLUGIN_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
