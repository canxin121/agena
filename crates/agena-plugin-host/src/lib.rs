//! # agena-plugin-host
//!
//! Host-side runtime for Agena plugins.
//!
//! Loads plugins from configuration, verifies and transports their artifacts
//! (in-process, cdylib, stdio, HTTP), dispatches hooks, multiplexes
//! plugin→host callbacks, enforces quotas, and records logs and status.
//!
//! ## Architecture and Module Boundaries
//!
//! - `host` — core runtime facade (`PluginHost`), build/hot-reload assembly
//!   (`PluginHostBuildConfig`, `StaticPluginRegistration`), bidirectional
//!   callback router (`HostHandle`, `PluginCallbackDispatcher`), and typed
//!   lifecycle hook dispatch pipelines.
//! - `config` & `profiles` — plugin configuration schema (`PluginsConfig`,
//!   `ConfiguredPlugin`, `PluginPackage`), profile overlay resolution, and
//!   secret-setting sentinel helpers (`secret_settings`).
//! - `activation` & `services` — dependency graph planning, reload reuse
//!   decisions (`plan_plugin_activation`, `plan_plugin_reload`), and
//!   inter-plugin service export/import binding (`resolve_plugin_services`).
//! - `effect_scope` & `event_pipeline` — generation-owned resource disposal
//!   (`PluginEffectScope`) and typed async hook pipelines (guard, observe,
//!   bail, transform, transform-bail, and around).
//! - `registry` & `scoped_registry` — canonical tool lookup
//!   (`PluginToolRegistry`) and layered scope-aware registrations
//!   (`ScopedRegistry`).
//! - `loader` & `transport` — artifact verification, manifest loading, and
//!   transport implementations (in-process, stdio, HTTP, cdylib, wasm).
//! - `dispatcher`, `quota`, `logs`, `status`, `schema`, & `web` — timeout-aware
//!   RPC dispatch, per-plugin rate/call quotas, ring-buffered logs, runtime
//!   health/status tracking, JSON Schema helpers, and plugin web asset serving.
//!
//! ## Key Entrypoints
//!
//! - [`PluginHost`] — main async facade for invoking tools, commands, services,
//!   and lifecycle hooks across all active plugins.
//! - [`HostError`] / [`TransportError`] — host and transport failures.
//! - [`PluginToolRegistry`] — registry of tools published by loaded plugins.
//! - [`sdk`] — re-export of the [`agena_plugin_sdk`] types used by the host.
//! - [`HostThemePalette`] — theme palette provided to plugins by the host.

pub mod activation;
pub mod config;
pub mod dispatcher;
pub mod effect_scope;
pub mod error;
pub mod event_pipeline;
pub mod host;
pub mod loader;
pub mod logs;
pub mod manifest_io;
pub mod profiles;
pub mod quota;
mod registration_owner;
pub mod registry;
pub mod schema;
pub mod scoped_registry;
pub mod secret_settings;
pub mod services;
pub mod status;
pub mod transport;
pub mod web;
pub use web::{PluginWebAsset, PluginWebError};

pub use activation::{
    PluginActivationBlock, PluginActivationPlan, PluginReloadAction, PluginReloadDecision,
    PluginReloadPlan, PluginReloadReason, plan_plugin_activation, plan_plugin_reload,
    plugin_activation_epochs,
};
pub use agena_plugin_sdk as sdk;
pub use config::{
    ConfiguredPlugin, HttpAuth, PluginActivationConfig, PluginHostConfig, PluginPackage,
    PluginPolicyConfig, PluginSignature, PluginsConfig, RestartPolicy, TimeoutsConfig,
};
pub use effect_scope::{
    PluginEffectDescriptor, PluginEffectDisposeReport, PluginEffectHandle, PluginEffectScope,
    PluginEffectScopeInspect, PluginEffectScopeState, PluginEffectState,
};
pub use error::{HostError, TransportError};
pub use event_pipeline::{
    PluginAroundNext, PluginAroundPipeline, PluginBailPipeline, PluginBailReport,
    PluginEventDefinition, PluginEventMode, PluginGuardDecision, PluginGuardErrorPolicy,
    PluginGuardPipeline, PluginGuardReport, PluginObservePipeline, PluginObserveReport,
    PluginPipelineError, PluginPipelineFailure, PluginPipelineFailurePolicy,
    PluginPipelineHandlerDescriptor, PluginPipelineRegistration, PluginTransformBailControl,
    PluginTransformBailOutcome, PluginTransformBailPipeline, PluginTransformBailReport,
    PluginTransformPipeline, PluginTransformReport,
};
pub use host::{
    AgentStopDispatch, AgentStopHookRun, CommandCatalogItem, HookRunRecord, HookRunStatus,
    HostDisplayContribution, HostNotification, LoadedPlugin, PluginActivationDiagnostic,
    PluginActivationInspect, PluginArchitectureCatalog, PluginArchitectureEffect,
    PluginArchitectureNode, PluginArchitecturePipeline, PluginDependencyEdge, PluginDependencyKind,
    PluginHost, PluginHostBuildConfig, PluginInspect, PluginServiceImportInspect,
    PluginServiceInspect, PluginShutdownFailure, PluginShutdownReport, PluginSurfaceCatalog,
    PluginTerminalSurfaceCatalog, PluginToolInvokeResponse, PluginToolInvokeStatus,
    StaticPluginRegistration, ToolInvokeStream,
};
pub use host::{
    PluginCallCompletion, PluginCallbackDispatcher, PluginCallbackRpcError,
    current_plugin_call_completion,
};
#[cfg(feature = "signing")]
pub use loader::{verify_sha256, verify_signature, verify_signature_bytes};
pub use logs::{PluginLogRecord, PluginLogStore};
pub use secret_settings::{
    PLUGIN_SECRETS_NAMESPACE, STORED_SENSITIVE_SENTINEL, is_sentinel_value, plugin_secret_full_key,
    plugin_settings_secret_name,
};

pub use profiles::{
    PluginProfile, PluginProfileAction, PluginProfileChange, PluginProfileEntry,
    PluginProfileResolution, PluginProfileResolutionMeta, apply_json_merge_patch,
    resolve_plugin_profiles, validate_profiles,
};
pub use registry::PluginToolRegistry;
pub use scoped_registry::{
    PluginScopeKey, ScopedRegistry, ScopedRegistryEntryDescriptor, ScopedRegistryError,
    ScopedRegistryLayer, ScopedRegistryRegistration, ScopedRegistryValue,
};
pub use sdk::host_api::HostThemePalette;
pub use sdk::{
    AgentCancelInput, AgentStopInput, AgentStopPatch, ChatDirection, ChatHeadersInput,
    ChatHeadersPatch, ChatMessage, ChatMessageInput, ChatMessagePatch, ChatMessagesTransformInput,
    ChatMessagesTransformPatch, ChatParamsInput, ChatParamsPatch, ChatSystemTransformInput,
    ChatSystemTransformPatch, CommandAfterInput, CommandAfterPatch, CommandBeforeInput,
    CommandBeforeOutcome, CommandBeforePatch, CommandBeforeResponse, CommandDefinition,
    CommandInvokeInput, CommandResult, CompactionAfterInput, CompactionBeforeInput,
    CompactionBeforePatch, ConfigInput, ConfigPatch, ContributionKind, EventEnvelope, EventFilter,
    HookSubscription, ModelRequestAfterInput, ModelRequestBeforeInput, ModelRequestBeforePatch,
    ModelRequestErrorInput, ModelRequestErrorPatch, NotificationInput, PermissionRequestInput,
    PermissionRequestPatch, PluginDisplayContent, PluginDisplayContribution, PluginError,
    PluginKey, PluginKeyParseError, PluginManifest, PluginNotifyAction, PluginNotifyActionTarget,
    PluginNotifyRequest, PluginServiceDeclarations, PluginServiceExport, PluginServiceImport,
    PluginServiceInvokeInput, PluginServiceInvokeOutput, PluginServiceMethod, PostRunInput,
    PreRunInput, ProviderDescriptor, ProviderKind, ProviderListInput, ProviderListPatch, RunKind,
    RunStatus, SessionEndInput, SessionEndReason, SessionStartInput, SessionStartPatch,
    SessionStartSource, ShellEnvInput, ShellEnvPatch, SubagentStartInput, SubagentStartPatch,
    SubagentStopInput, ToolAfterInput, ToolAfterPatch, ToolBeforeInput, ToolBeforePatch,
    ToolDefinition, ToolDefinitionInput, ToolDefinitionPatch, ToolFailureInput, ToolInvokeInput,
    ToolInvokeOutput, ToolKey, ToolKeyParseError, UserPromptSubmitInput, UserPromptSubmitPatch,
};
pub use services::{
    PluginServiceBinding, PluginServiceBindingKey, PluginServiceResolutionBlock,
    PluginServiceResolutionPlan, resolve_plugin_services,
};
