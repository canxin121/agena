//! Bundled Agena plugin implementations and their registration factories.
//!
//! Browse [`tools_docs`] for the bundled plugin and tool reference. The index
//! links to the settings, commands, service declarations, and tool pages.
//! Search Rustdoc by a complete tool ID such as `agena.shell.exec`.
//!
//! ## Architecture and Responsibilities
//!
//! This crate serves as the composition root that gathers Agena's split
//! built-in plugin crates (`agena-plugin-core`, `agena-plugin-workspace`,
//! `agena-plugin-providers`, `agena-plugin-channels`, `agena-plugin-mcp`,
//! `agena-plugin-web`, and `agena-plugin-browser`) and exposes uniform
//! registration, capability-inventory, documentation, and worker entrypoints:
//!
//! - `plugins::sources` — builds default `ConfiguredPlugin` entries
//!   (`bundled_plugin_entries`) and localized `StaticPluginRegistration` lists
//!   (`static_plugin_registrations`) for the plugin host.
//! - `tool` — factory functions and canonical plugin IDs for each built-in plugin.
//! - `capability_manifest` — deterministic machine-readable inventory and CI
//!   identity snapshot of all compiled bundled plugins, tools, and commands.
//! - `docs_reference` — generates the Markdown reference for bundled tools.
//! - `worker` — native subprocess worker entrypoint (`try_run_worker`) for
//!   isolated bundled operations.

pub mod capability_manifest;
pub mod docs_reference;
#[cfg(test)]
mod plugin_metadata;
pub mod plugins;
pub mod tool;
pub mod worker;

pub use agena_plugin_browser as browser;
pub use agena_plugin_web as web;
pub use agena_plugin_workspace::execute_sandbox_tool;
pub use agena_plugin_workspace::memory;

#[cfg(doc)]
include!(concat!(env!("OUT_DIR"), "/tools_docs.rs"));

#[cfg(not(doc))]
/// Bundled plugin and tool reference rendered by Rustdoc.
pub mod tools_docs {}

pub use capability_manifest::{
    BundledCapabilityManifest, bundled_capability_identity_snapshot_json,
    bundled_capability_manifest,
};
pub use docs_reference::bundled_tools_markdown_reference;

pub use agena_runtime_config as config;
pub use agena_runtime_config::{LSP_PLUGIN_ID, LspConfig, MCP_PLUGIN_ID};
pub use agena_runtime_contracts::{authorization, part, permission, provider_state};
