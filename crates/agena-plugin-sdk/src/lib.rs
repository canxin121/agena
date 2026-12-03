//! # agena-plugin-sdk
//!
//! Agena Plugin SDK — write a plugin once, ship it as in-process / cdylib /
//! stdio / HTTP.
//!
//! Implement [`Plugin`] for your type, fill in the hooks you care about
//! (every method has a default no-op), and pick a transport with one of the
//! `export_*!` macros.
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
