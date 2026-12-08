//! # agena-plugin-sdk
//!
//! Agena Plugin SDK — write a plugin once, ship it as in-process / cdylib /
//! stdio / HTTP.
//!
//! Implement [`Plugin`] for your type, fill in the hooks you care about
//! (every method has a default no-op), and pick a transport with one of the
//! `export_*!` macros.
//!
//! ## Architecture & module map
//!
//! - [`plugin`] — core [`Plugin`] trait, [`PluginSettings`], [`InitContext`],
//!   [`InitOutcome`], and [`ToolStreamSink`].
//! - [`manifest`] — immutable [`PluginManifest`] declarations for tools,
//!   commands, hooks, services, skills, settings schemas, and UI surfaces.
//! - [`hooks`] — typed input/patch payloads for every agent, chat, tool,
//!   command, session, provider, shell, config, and notification hook.
//! - [`host_api`] — [`HostClient`] and [`HostClientExt`] callbacks into the
//!   host (sessions, workspace queries, permissions, storage, secrets, agents,
//!   Agent Teams, dynamic tool/command registries, and UI contributions).
//! - [`identity`] — validated canonical [`PluginKey`] (`namespace.name`) and
//!   [`ToolKey`] identifiers.
//! - [`error`] & [`cancellation`] — structured [`PluginError`] /
//!   [`PluginErrorKind`] failures and task-local [`CancellationToken`] support.
//! - [`rpc`] & `drivers` — JSON-RPC wire types and transport drivers
//!   (`cdylib`, `stdio`, `http`, plus the shared `PluginDispatcher`).
//! - [`service_client`] & [`provider_auth`] — typed plugin-to-plugin service
//!   invocation helpers and provider authentication contracts.
//! - [`browser`], [`web`], [`attachment`], [`configuration`], [`inspection`] —
//!   optional surface and utility contracts.
//! - [`prelude`] — common imports for plugin authors.
//!
//! ## Plugin lifecycle
//!
//! 1. **Manifest** — `Plugin::manifest` returns an immutable [`PluginManifest`]
//!    describing the plugin's identity, tools, commands, hooks, services, and
//!    settings contract.
//! 2. **Initialization (`meta/init`)** — `Plugin::init` receives an
//!    [`InitContext`] and an `Arc<dyn HostClient>`. Use it to decode settings,
//!    prepare local state, and register tools or commands.
//! 3. **Application ready (`meta/ready`)** — `Plugin::application_ready` runs
//!    once the host's shared application API is attached, and again after each
//!    published runtime generation (subscribe to `application.ready` in the
//!    manifest). Background loops started here should be idempotent.
//! 4. **Shutdown (`meta/shutdown`)** — `Plugin::shutdown` releases background
//!    tasks and resources before the plugin is unloaded or replaced.
//!
//! ## Hooks & ACP session behavior
//!
//! Hooks declared in [`PluginManifest`] run across native sessions and, where
//! supported, external Agent Client Protocol (ACP) sessions with explicit
//! boundaries:
//!
//! - `chat.system` (`Plugin::chat_system_transform`) — transforms appended
//!   system instructions for native sessions and external ACP agents that
//!   advertise system-prompt support (such as Antigravity and ACP v2 agents).
//! - `agent.stop` (`Plugin::agent_stop`) — runs in both native and ACP
//!   sessions; returning `continue_with_message` triggers a follow-up prompt on
//!   the same active ACP session.
//! - `tool.before` / `tool.after` / `tool.failure` — Agena MCP tools and
//!   `client_tools` run the full lifecycle; external agent native tools emit
//!   read-only `tool.after` / `tool.failure` observations tagged with
//!   `external_agent` and `external_native_tool` metadata.
//! - `compaction.before` / `compaction.after` — in ACP sessions,
//!   `compaction.before` guards manual `/agent:compact` turns, and
//!   `compaction.after` broadcasts when native compaction or silent `/compact`
//!   settles.
//! - `subagent.stop` — broadcasts for external ACP subagents as well
//!   (`child_session_id` is `0`).
//! - `permission.request` & `notification` — `permission.request` guards ACP
//!   `session/request_permission` prompts (may veto via `deny_reason`, never
//!   auto-grant); `notification` broadcasts `external_agent_permission` before
//!   blocking on an interactive external agent permission prompt.
//!
//! ## Key constraints
//!
//! - **Permission enforcement**: Plugins that perform their own filesystem or
//!   network I/O must call `HostClient::require_path_permission` or
//!   `HostClient::require_network_permission` before touching user paths or
//!   network targets.
//! - **Callback authority**: Host callbacks inherit a task-local
//!   `HostCallbackContext` bound to the active host-to-plugin call; never forge
//!   or replay `authority_token` values across calls.
//! - **Manifest immutability**: Remote drivers (especially HTTP) reject
//!   plugins whose `manifest()` changes across instances or during `init`.
//!
//! ## Quick start
//!
//! ```ignore
//! use agena_plugin_sdk::prelude::*;
//!
//! #[agena_plugin(namespace = "demo", name = "hello", version = "0.1.0", export = cdylib)]
//! impl MyPlugin {
//!     #[tool(name = "hello", summary = "Say hello", tags(read_only))]
//!     async fn hello(&self) -> Result<String> {
//!         Ok("hello".into())
//!     }
//! }
//! ```
//!
//! ## Tool input and output contracts
//!
//! Describe the operation with `summary` and use `help` for examples and
//! usage details. Derive [`ToolInput`] and [`JsonSchema`] on a named input
//! type. Rust field doc comments become parameter descriptions in its schema.
//!
//! A tool that returns a typed value publishes its output schema from
//! [`JsonSchema`]. For a handler returning [`ToolInvokeOutput`], add
//! `#[tool(output(PayloadType), …)]` to publish the schema of its `payload`.
//! The handler controls the result text, metadata, and attachments.
//!
//! ## Key items
//!
//! - [`Plugin`], [`PluginSettings`], [`InitContext`], [`InitOutcome`] — plugin
//!   contract and lifecycle.
//! - [`ToolStreamSink`] — streaming output sink for tools.
//! - [`PluginError`] — typed plugin errors.
//! - [`PluginKey`] / [`ToolKey`] — stable identifiers.
//! - [`AttachmentKind`] — attachment classification.
//! - [`prelude`] — everything a plugin author needs in one import.
//! - `agena_macros` re-exports: [`agena_plugin`], [`ToolInput`].

pub extern crate schemars;
extern crate self as agena_plugin_sdk;
pub extern crate serde;
pub extern crate serde_json;

pub mod attachment;
pub mod browser;
pub mod cancellation;
pub mod configuration;
pub mod error;
pub mod hooks;
pub mod host_api;
pub use agena_session_api as operations;
pub mod identity;
pub mod inspection;
#[doc(hidden)]
pub mod macro_support;
pub mod manifest;
mod manifest_support;
pub mod permission_wait;
pub mod plugin;
pub mod plugin_icon;
pub mod prelude;
pub mod provider_auth;
pub mod rpc;
#[cfg(feature = "schema-validation")]
pub mod schema_validation;
pub mod service_client;
pub mod web;
pub use web::{
    PluginWebAssets, PluginWebContributions, PluginWebPage, PluginWebPlacement, PluginWebScope,
};
mod settings_contract;

#[cfg(feature = "cdylib")]
pub mod cdylib_abi;

#[cfg(any(feature = "cdylib", feature = "stdio", feature = "http"))]
pub mod drivers;

pub use agena_macros::{ToolInput, agena_plugin};
pub use async_trait::async_trait;
pub use attachment::{AttachmentItem, AttachmentKind, AttachmentPart, AttachmentSource};
pub use cancellation::{CancellationToken, current_cancellation_token};
pub use error::Result as PluginResult;
pub use error::{CONFIGURATION_REQUIRED_MARKER, PluginError, PluginErrorKind, Result};
pub use hooks::*;
pub use host_api::{
    HostClient, HostClientExt, HostImageExecuteRequest, HostImageExecuteResponse, HostImageInput,
    HostImageOperation, HostPluginDescriptor, HostPluginListResponse, NoopHostClient,
    PluginNotifyAction, PluginNotifyActionTarget, PluginNotifyRequest,
};
pub use identity::{PluginKey, PluginKeyParseError, ToolKey, ToolKeyParseError};
pub use macro_support::{schema_example_texts, schema_usage_text, service_method_for};
pub use manifest::{
    CommandDefinition, CommandDiagnostic, CommandDocs, CommandHostEffect, CommandInvokeInput,
    CommandResult, CommandStatus, CommandTarget, ContributionKind, EmptyPluginSettings,
    HookHandlerDefinition, HookHandlerFilters, HookHandlerTranslation, HookSubscription,
    MAX_JSON_ESCAPE_BYTES, MAX_JSON_ESCAPE_DEPTH, PathKind, PluginDisplayContent,
    PluginDisplayContribution, PluginManifest, PluginManifestTranslation,
    PluginServiceDeclarations, PluginServiceExport, PluginServiceImport, PluginServiceInvokeInput,
    PluginServiceInvokeOutput, PluginServiceMethod, PluginSkillDefinition,
    PluginSurfaceContributions, PluginTerminalColor, PluginTerminalContributions,
    PluginTerminalThemeColors, PluginTerminalThemePalette, SettingsConstraints, SettingsContract,
    SettingsNode, SettingsNodeKind, SettingsOption, SettingsVariant, ToolContract, ToolDefinition,
    ToolDocs, ToolDocsTranslation, ToolInput, ToolRuntimePolicy, ToolStreamingMode, ToolTag,
    TransportKind, normalize_tool_tag_name,
};
pub use plugin::{InitContext, InitOutcome, Plugin, PluginSettings, ToolStreamSink};
pub use plugin_icon::{MAX_PLUGIN_ICON_SOURCE_BYTES, normalize_plugin_icon};
pub use provider_auth::{
    ProviderAuthPluginHandler, dispatch_provider_auth_service, provider_auth_export,
};
pub use schemars::JsonSchema;
// Session-kind applicability is part of the manifest vocabulary, so a plugin
// author names it here like every other declaration type.
pub use agena_domain::{ApplicableSessions, McpExposure, SessionKind};
pub use service_client::{
    PluginServiceClient, PluginServiceEndpoint, PluginServiceEndpointClient,
    PluginServiceInvokeExt, PluginServiceResponse, encode_service_output,
};
pub use settings_contract::{
    bounded_json_schema, decorate_settings_contract, settings_contract_for,
    settings_contract_for_default,
};

// Re-exports used by macros so plugin authors don't have to add deps directly.
#[doc(hidden)]
#[cfg(feature = "cdylib")]
pub use abi_stable as abi_stable_reexport;

pub mod integration;
