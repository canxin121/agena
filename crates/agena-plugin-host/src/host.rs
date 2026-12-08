//! `PluginHost` — the central handle agena holds. Owns:
//! - the loaded plugins,
//! - the plugin tool registry,
//! - the dedicated tokio runtime that drives plugin transports,
//! - the host-callback router used by stdio/http plugins.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::config::{ConfiguredPlugin, PluginPackage, PluginsConfig, TimeoutsConfig};
use crate::dispatcher::{self, call_with_timeout};
use crate::effect_scope::{PluginEffectScope, PluginEffectScopeInspect};
use crate::error::{HostError, TransportError};
use crate::loader::{
    PreparedPlugin, StaticRegistration, activate_entry, prepare_entry, shutdown_transport,
};
use crate::logs::{PluginLogRecord, PluginLogStore};
use crate::registry::{PluginToolRegistry, RegisteredTool};
use crate::scoped_registry::{PluginScopeKey, ScopedRegistry};
use crate::sdk::host_api::{
    self, AgentHandle, AgentMessageReceipt, AgentMessageRequest, AgentSpawnRequest,
    AgentTargetRequest, AgentWaitRequest, AgentWaitResponse, AskUserRequest, AskUserResponse,
    EventSubscription, HostCallbackContext, HostClient, HostCommandMutationResponse,
    HostCommandRegisterRequest, HostCommandRemoveRequest, HostCommandUpdateRequest,
    HostConfigReloadRequestResponse, HostConfigReloadStatusRequest, HostConfigReloadStatusResponse,
    HostContextStatusRequest, HostContextStatusResponse, HostDisplayContributeRequest,
    HostDisplayRemoveRequest, HostDisplayRemoveResponse, HostHookDescriptor, HostHookListResponse,
    HostHookRegistration, HostImageExecuteRequest, HostImageExecuteResponse,
    HostLspListServersResponse, HostPluginStatus, HostPluginStatusGetRequest,
    HostPluginStatusGetResponse, HostPluginStatusListResponse, HostRegisteredCommandListResponse,
    HostRegisteredToolDescriptor, HostRegisteredToolListResponse, HostSecretDeleteRequest,
    HostSecretGetRequest, HostSecretGetResponse, HostSecretListResponse, HostSecretSetRequest,
    HostSessionStreamRequest, HostStorageDeleteRequest, HostStorageGetRequest,
    HostStorageGetResponse, HostStorageListRequest, HostStorageListResponse, HostStorageSetRequest,
    HostThemeListResponse, HostThemePalette, HostThemeRegisterRequest, HostThemeRemoveRequest,
    HostThemeRemoveResponse, HostToolMutationResponse, HostToolRegisterRequest,
    HostToolRemoveRequest, HostToolUpdateRequest, HostWorkspaceQueryRequest, LogLevel,
    NoopHostClient, PluginNotifyRequest, ToolDescriptor, ToolRegistryChangeKind,
    ToolRegistryChangedEvent,
};
use crate::sdk::rpc::method;
use crate::sdk::{
    AgentCancelInput, AgentStopInput, AgentStopPatch, ChatHeadersInput, ChatHeadersPatch,
    ChatMessageInput, ChatMessagePatch, ChatMessagesTransformInput, ChatMessagesTransformPatch,
    ChatParamsInput, ChatParamsPatch, ChatSystemTransformInput, ChatSystemTransformPatch,
    CommandAfterInput, CommandAfterPatch, CommandBeforeInput, CommandBeforeOutcome,
    CommandBeforeResponse, CommandDefinition, CommandInvokeInput, CommandResult, ConfigInput,
    ConfigPatch, EventEnvelope, EventFilter, HookSubscription, NotificationInput, PluginError,
    PluginErrorKind, PluginKey, PluginManifest, PluginServiceExport, PluginServiceImport,
    PluginServiceInvokeInput, PluginServiceInvokeOutput, PostRunInput, PreRunInput,
    ProviderListInput, ProviderListPatch, SessionEndInput, SessionStartInput, SessionStartPatch,
    ShellEnvInput, ShellEnvPatch, ToolAfterInput, ToolAfterPatch, ToolBeforeInput, ToolBeforePatch,
    ToolDefinitionInput, ToolDefinitionPatch, ToolFailureInput, ToolInvokeInput, ToolInvokeOutput,
    ToolKey, ToolStreamChunk, ToolStreamEnd, UserPromptSubmitInput, UserPromptSubmitPatch,
};
use crate::services::{PluginServiceBinding, PluginServiceBindingKey};
use crate::transport::PluginTransport;
use crate::transport::inproc::InProcessTransport;

mod call_completion;
mod callback_rpc;
pub use call_completion::{PluginCallCompletion, current_plugin_call_completion};
mod contribution_registry;
pub use callback_rpc::{PluginCallbackDispatcher, PluginCallbackRpcError};
#[cfg(test)]
mod cancellation_tests;
#[cfg(test)]
mod contract_tests;
mod host_handle;
mod host_scoped_client;
mod lifecycle_dispatch;
mod lifecycle_hooks;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod permission_tests;
mod plugin_host_build;
mod plugin_host_core;
mod plugin_web;
#[cfg(test)]
mod plugin_web_tests;
mod process_scope;
mod provider_auth;
pub(crate) use provider_auth::current_provider_auth_origins;
#[cfg(test)]
mod rpc_route_tests;

/// One plugin's observed run of the `agent.stop` hook. Callers (for example
/// the session runtime) use these to surface hook execution as transcript
/// activity, so users can see whether a stop hook such as the workflow plan's
/// autorun continuation actually fired.
#[derive(Debug, Clone)]
pub struct AgentStopHookRun {
    pub plugin_id: String,
    /// The hook identifier that ran, for example `agent.stop`.
    pub hook: String,
    /// The injected continuation message when the plugin blocked stop.
    pub continue_with_message: Option<String>,
    /// Human-readable reason the plugin recorded when blocking stop.
    pub reason: Option<String>,
}

impl AgentStopHookRun {
    /// A run that completed without blocking stop.
    pub fn ran(plugin_id: String, hook: &str) -> Self {
        Self {
            plugin_id,
            hook: hook.to_string(),
            continue_with_message: None,
            reason: None,
        }
    }
}

/// Result of dispatching `agent.stop` across plugins: the aggregate patch plus
/// per-plugin observations so callers can record hook activity.
#[derive(Debug, Clone)]
pub struct AgentStopDispatch {
    pub patch: AgentStopPatch,
    pub runs: Vec<AgentStopHookRun>,
}

/// Outcome of one plugin hook invocation, collected by `PluginHost` and
/// drained by the session runtime to surface hook execution as transcript
/// activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRunStatus {
    /// Hook ran and its patch was applied (or it otherwise had an effect).
    Applied,
    /// Hook ran and returned nothing (no patch / null). No-op runs are not
    /// recorded as transcript activity — only effective runs and failures
    /// are queued, so this status is rarely seen in practice.
    Skipped,
    /// Hook transport call failed.
    Failed,
    /// Hook transport call timed out.
    TimedOut,
}

/// One observed plugin hook run. Pushed at dispatch time with the session
/// the hook ran for (when the hook input carried one); drained by the
/// session runtime and recorded as `HookPart` activity in the transcript.
#[derive(Debug, Clone)]
pub struct HookRunRecord {
    /// The hook identifier that ran, for example `chat.params`.
    pub hook: String,
    /// The plugin that ran the hook.
    pub plugin_id: String,
    /// Session the hook ran for, when the hook input carried one.
    pub session_id: Option<i64>,
    pub status: HookRunStatus,
    /// Human-readable summary of the run.
    pub summary: String,
    /// Optional extra detail (reason, error, injected continuation).
    pub detail: Option<String>,
    /// Optional message the hook sent to keep the run going (for example the
    /// workflow plan autorun's `agent.stop` continuation). Recorded onto the
    /// `hook` part's `message` field so the activity carries it, instead of
    /// injecting it as a separate assistant message.
    pub message: Option<String>,
    /// Wall-clock timestamp (ms since the Unix epoch) captured when the hook
    /// actually ran, not when the record was drained. The session runtime
    /// uses this to place the activity on the transcript timeline at the real
    /// hook call position.
    pub occurred_at_ms: i64,
}

impl HookRunRecord {
    /// Constructs a new `HookRunRecord` stamped with the current UTC time in
    /// milliseconds and no continuation message.
    pub fn new(
        hook: impl Into<String>,
        plugin_id: impl Into<String>,
        session_id: Option<i64>,
        status: HookRunStatus,
        summary: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            hook: hook.into(),
            plugin_id: plugin_id.into(),
            session_id,
            status,
            summary: summary.into(),
            detail,
            message: None,
            occurred_at_ms: unix_timestamp_ms(),
        }
    }

    /// Attach the message the hook sent to keep the run going.
    pub fn with_message(mut self, message: Option<String>) -> Self {
        self.message = message;
        self
    }

    /// Override the recorded hook-call time (used by tests to simulate
    /// deterministic timeline positions).
    pub fn with_occurred_at(mut self, occurred_at_ms: i64) -> Self {
        self.occurred_at_ms = occurred_at_ms;
        self
    }

    /// Routine successful hook dispatches (prompt/parameter transforms,
    /// lifecycle notifications, etc.) are not useful transcript activity.
    /// Keep failures and explicit decisions or continuations that users can
    /// act on; hook execution itself is still performed normally.
    fn is_transcript_activity(&self) -> bool {
        match self.status {
            HookRunStatus::Failed | HookRunStatus::TimedOut => true,
            HookRunStatus::Skipped => false,
            HookRunStatus::Applied => {
                self.detail
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                    || self
                        .message
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
            }
        }
    }
}

/// Upper bound on the pending hook-run queue. Every dispatch pushes one
/// record per plugin invocation; a host that never opens a session would
/// otherwise grow the queue without bound. Oldest records are dropped once
/// the bound is exceeded.
const MAX_PENDING_HOOK_RUNS: usize = 4096;

/// Push hook runs into the shared queue, dropping the oldest records once
/// the bounded queue overflows. `pub(crate)` so fire-and-forget broadcast
/// tasks can enqueue without holding `&PluginHost`.
pub(crate) fn push_hook_runs_into(
    queue: &Arc<Mutex<Vec<HookRunRecord>>>,
    runs: Vec<HookRunRecord>,
) {
    let visible = runs
        .into_iter()
        .filter(HookRunRecord::is_transcript_activity)
        .collect::<Vec<_>>();
    if visible.is_empty() {
        return;
    }
    let mut pending = queue.lock().expect("hook run queue mutex poisoned");
    pending.extend(visible);
    if pending.len() > MAX_PENDING_HOOK_RUNS {
        let excess = pending.len() - MAX_PENDING_HOOK_RUNS;
        pending.drain(..excess);
    }
}

/// A loaded plugin with its manifest and transport.
pub struct LoadedPlugin {
    pub kind: &'static str,
    pub configured_plugin: crate::config::ConfiguredPlugin,
    pub manifest: PluginManifest,
    pub transport: Arc<dyn PluginTransport>,
    pub effect_scope: Arc<PluginEffectScope>,
    pub trust_level: String,
    pub provenance: Vec<String>,
    pub(crate) web_bundle: std::sync::OnceLock<Arc<crate::web::PluginWebBundle>>,
    pub(crate) web_generation: String,
}

impl LoadedPlugin {
    /// Returns the plugin's canonical `PluginKey`.
    pub fn key(&self) -> PluginKey {
        PluginKey::new(self.manifest.namespace.clone(), self.manifest.name.clone())
            .expect("loaded plugin manifest key should be valid")
    }

    /// Returns a shared handle to the plugin's active `PluginTransport`.
    pub fn transport(&self) -> Arc<dyn PluginTransport> {
        Arc::clone(&self.transport)
    }

    /// Returns the `PluginEffectScope` owning this plugin instance's resources.
    pub fn effect_scope(&self) -> Arc<PluginEffectScope> {
        Arc::clone(&self.effect_scope)
    }

    /// Returns the resolved `ConfiguredPlugin` entry used to load this instance.
    pub fn configured_plugin(&self) -> &crate::config::ConfiguredPlugin {
        &self.configured_plugin
    }

    /// Computes a summary of the manifest and configured authority granted to
    /// this plugin instance.
    pub fn authority_summary(&self) -> PluginAuthoritySummary {
        PluginAuthoritySummary {
            trust_level: self.trust_level.clone(),
            provenance: self.provenance.clone(),
            plugin_capabilities: Vec::new(),
            tool_capabilities: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for LoadedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPlugin")
            .field("key", &self.key())
            .field("kind", &self.kind)
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

impl LoadedPlugin {
    /// Constructs a `LoadedPlugin` backed by a fresh `PluginEffectScope`.
    pub fn new(
        kind: &'static str,
        configured_plugin: crate::config::ConfiguredPlugin,
        transport: Arc<dyn PluginTransport>,
        manifest: PluginManifest,
        trust_level: String,
        provenance: Vec<String>,
    ) -> Self {
        let key = PluginKey::new(manifest.namespace.clone(), manifest.name.clone())
            .expect("loaded plugin manifest key should be valid");
        Self::new_with_scope(
            kind,
            configured_plugin,
            transport,
            PluginEffectScope::new(key),
            manifest,
            trust_level,
            provenance,
        )
    }

    /// Constructs a `LoadedPlugin` bound to an existing `effect_scope`.
    pub fn new_with_scope(
        kind: &'static str,
        configured_plugin: crate::config::ConfiguredPlugin,
        transport: Arc<dyn PluginTransport>,
        effect_scope: Arc<PluginEffectScope>,
        manifest: PluginManifest,
        trust_level: String,
        provenance: Vec<String>,
    ) -> Self {
        debug_assert_eq!(
            effect_scope.plugin_id(),
            &PluginKey::new(manifest.namespace.clone(), manifest.name.clone())
                .expect("loaded plugin manifest key should be valid")
        );
        Self {
            kind,
            configured_plugin,
            manifest,
            transport,
            effect_scope,
            trust_level,
            provenance,
            web_bundle: std::sync::OnceLock::new(),
            web_generation: uuid::Uuid::new_v4().to_string(),
        }
    }

    /// Returns a shallow clone of this plugin entry bound to a successor
    /// `effect_scope` while retaining the existing transport.
    pub fn rebind_effect_scope(&self, effect_scope: Arc<PluginEffectScope>) -> Self {
        self.rebind_transport(effect_scope, Arc::clone(&self.transport))
    }

    /// Returns a shallow clone of this plugin entry bound to a new
    /// `effect_scope` and `transport` (used for snapshot-preserving reloads).
    pub fn rebind_transport(
        &self,
        effect_scope: Arc<PluginEffectScope>,
        transport: Arc<dyn PluginTransport>,
    ) -> Self {
        Self::new_with_scope(
            self.kind,
            self.configured_plugin.clone(),
            transport,
            effect_scope,
            self.manifest.clone(),
            self.trust_level.clone(),
            self.provenance.clone(),
        )
    }

    /// Returns `true` if this plugin's manifest subscribes to `sub`.
    pub fn subscribes(&self, sub: HookSubscription) -> bool {
        self.manifest.hooks.contains(sub)
    }

    /// Looks up `tool_name` in this plugin's manifest and returns the matching
    /// local tool name if present.
    pub fn manifest_tool_name(&self, tool_name: &str) -> Option<String> {
        self.manifest
            .tools
            .iter()
            .find_map(|tool| (tool.name == tool_name).then(|| tool.name.clone()))
    }
}

pub use agena_plugin_sdk::inspection::{
    PluginActivationDiagnostic, PluginActivationInspect, PluginAuthoritySummary, PluginInspect,
    PluginServiceImportInspect, PluginServiceInspect,
};

/// Relationship classification for an edge in `PluginArchitectureCatalog`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginDependencyKind {
    /// Explicit `activation.requires` or `activation.after` dependency.
    Explicit,
    /// Mandatory service import bound to the provider plugin.
    RequiredService,
    /// Optional service import bound to the provider plugin.
    OptionalService,
}

/// Directed dependency edge between a consumer plugin and a provider plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginDependencyEdge {
    /// Plugin declaring the dependency or service import.
    pub consumer_id: PluginKey,
    /// Target plugin supplying the dependency or exported service.
    pub provider_id: PluginKey,
    /// Classification of the dependency relationship.
    pub kind: PluginDependencyKind,
    /// Bound service identifier when `kind` is a service dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_id: Option<String>,
    /// Bound service API version when `kind` is a service dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<u32>,
}

/// Per-plugin summary node included in `PluginArchitectureCatalog`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginArchitectureNode {
    /// Canonical plugin identifier.
    pub plugin_id: PluginKey,
    /// Whether the plugin is enabled in configuration.
    pub enabled: bool,
    /// Current runtime status of the plugin.
    pub status: crate::status::PluginStatus,
    /// Computed activation epoch fingerprint when the plugin is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_epoch: Option<String>,
    /// Activation diagnostic explaining why the plugin was blocked, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<PluginActivationDiagnostic>,
    /// Services exported by this plugin's manifest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_exports: Vec<PluginServiceExport>,
    /// Services imported by this plugin's manifest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_imports: Vec<PluginServiceImport>,
}

/// Effect-scope entry attributed to a plugin in `PluginArchitectureCatalog`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginArchitectureEffect {
    /// Owning plugin identifier.
    pub plugin_id: PluginKey,
    /// Descriptor of the registered effect.
    #[serde(flatten)]
    pub effect: crate::effect_scope::PluginEffectDescriptor,
}

/// Snapshot of one event/hook pipeline and its ordered handlers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginArchitecturePipeline {
    /// Event name and dispatch mode definition for the pipeline.
    pub definition: crate::event_pipeline::PluginEventDefinition,
    /// Failure policy governing handler errors, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<crate::event_pipeline::PluginPipelineFailurePolicy>,
    /// Ordered descriptors of handlers currently registered in the pipeline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handlers: Vec<crate::event_pipeline::PluginPipelineHandlerDescriptor>,
}

/// Complete architectural snapshot of the active `PluginHost`: profiles,
/// reload decisions, plugin nodes, dependency edges, effects, pipelines, and
/// scoped tool/command registrations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginArchitectureCatalog {
    #[serde(default)]
    pub profiles: crate::profiles::PluginProfileResolutionMeta,
    #[serde(default)]
    pub reload: crate::activation::PluginReloadPlan,
    #[serde(default)]
    pub plugins: Vec<PluginArchitectureNode>,
    #[serde(default)]
    pub dependencies: Vec<PluginDependencyEdge>,
    #[serde(default)]
    pub effects: Vec<PluginArchitectureEffect>,
    #[serde(default)]
    pub pipelines: Vec<PluginArchitecturePipeline>,
    #[serde(default)]
    pub tool_registrations: Vec<crate::scoped_registry::ScopedRegistryEntryDescriptor<ToolKey>>,
    #[serde(default)]
    pub command_registrations: Vec<crate::scoped_registry::ScopedRegistryEntryDescriptor<String>>,
}

pub use agena_plugin_sdk::inspection::{
    CommandCatalogItem, PluginSurfaceCatalog, PluginTerminalSurfaceCatalog,
};

fn command_registry_name(plugin_id: &PluginKey, command_id: &str) -> String {
    format!("{plugin_id}/{command_id}")
}

/// The sort key is the order every client renders. `slash` sits above `id` so
/// commands registered at runtime (bridged package commands) interleave with declared
/// commands by the name a user actually types.
fn sort_command_catalog(commands: &mut [CommandCatalogItem]) {
    commands.sort_by(|a, b| {
        a.command
            .group
            .cmp(&b.command.group)
            .then_with(|| a.command.category.cmp(&b.command.category))
            .then_with(|| a.command.slash.cmp(&b.command.slash))
            .then_with(|| a.command.id.cmp(&b.command.id))
            .then_with(|| a.command.title.cmp(&b.command.title))
            .then_with(|| a.plugin_id.cmp(&b.plugin_id))
    });
}

pub use agena_plugin_sdk::inspection::PluginToolInvokeStatus;

#[derive(Clone)]
struct ToolBeforeDispatch {
    input: ToolBeforeInput,
    cancellation: Option<tokio_util::sync::CancellationToken>,
}

enum ToolBeforeBail {
    Abort(String),
    Error(PluginError),
}

#[derive(Clone)]
struct ToolAfterDispatch {
    input: ToolAfterInput,
    cancellation: Option<tokio_util::sync::CancellationToken>,
}

#[derive(Debug, Clone)]
/// Immutable command identity plus middleware-visible input/context.
/// Middleware may transform only the JSON input; plugin and command routing
/// stay host-owned and cannot be redirected by an extension.
pub struct CommandDispatch {
    plugin_id: PluginKey,
    command_id: String,
    input: CommandInvokeInput,
}

impl CommandDispatch {
    fn new(plugin_id: PluginKey, input: CommandInvokeInput) -> Self {
        Self {
            command_id: input.command_id.clone(),
            plugin_id,
            input,
        }
    }

    /// Return the canonical [`PluginKey`] of the plugin handling this command.
    pub fn plugin_id(&self) -> &PluginKey {
        &self.plugin_id
    }

    /// Return the command identifier being dispatched.
    pub fn command_id(&self) -> &str {
        self.command_id.as_str()
    }

    /// Return the current JSON input payload for the command.
    pub fn input(&self) -> &serde_json::Value {
        &self.input.input
    }

    /// Replace the JSON input payload for downstream middleware and the command handler.
    pub fn set_input(&mut self, value: serde_json::Value) {
        self.input.input = value;
    }

    /// Return the originating session id, if the command was invoked in a session context.
    pub fn session_id(&self) -> Option<i64> {
        self.input.session_id
    }

    /// Return the workspace root path associated with this invocation, if present.
    pub fn workspace_root(&self) -> Option<&str> {
        self.input.workspace_root.as_deref()
    }

    fn into_input(self) -> CommandInvokeInput {
        self.input
    }
}

pub use agena_plugin_sdk::inspection::{HostDisplayContribution, PluginToolInvokeResponse};

/// Live handle to an in-flight tool stream. Consume `chunks` for incremental
/// output; once the stream closes (sender dropped), inspect `end` for the
/// final aggregated result.
pub struct ToolInvokeStream {
    /// Unique identifier correlating stream chunks and terminal events.
    pub stream_id: String,
    /// Receiver yielding incremental tool output chunks.
    pub chunks: tokio::sync::mpsc::Receiver<ToolStreamChunk>,
    /// Oneshot receiver delivering the terminal stream summary or error.
    pub end: tokio::sync::oneshot::Receiver<Result<ToolStreamEnd, PluginError>>,
}

/// One transport or effect-disposal failure observed during shutdown.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginShutdownFailure {
    /// Canonical id of the plugin that experienced a shutdown failure.
    pub plugin_id: String,
    /// Shutdown stage where the failure occurred (e.g. `"transport"`, `"effects"`).
    pub stage: String,
    /// Diagnostic error message describing the failure.
    pub message: String,
}

/// Cached outcome of closing every transport and generation-owned effect.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginShutdownReport {
    pub failures: Vec<PluginShutdownFailure>,
}

impl PluginShutdownReport {
    /// Returns `true` when every transport and generation-owned effect closed
    /// without error.
    pub fn is_success(&self) -> bool {
        self.failures.is_empty()
    }

    /// Converts the report into `Ok(())` when `is_success()` is `true`, or
    /// `Err(self)` carrying all recorded shutdown failures.
    pub fn into_result(self) -> Result<(), Self> {
        if self.is_success() { Ok(()) } else { Err(self) }
    }
}

impl std::fmt::Display for PluginShutdownReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, failure) in self.failures.iter().enumerate() {
            if index != 0 {
                f.write_str("; ")?;
            }
            write!(
                f,
                "{} [{}]: {}",
                failure.plugin_id, failure.stage, failure.message
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for PluginShutdownReport {}

/// Result-bearing asynchronous facade for plugin hooks and tool calls.
pub struct PluginHost {
    /// Captured host isolation mode; transport reuse cannot cross this boundary.
    sandbox_enabled: bool,
    plugins: Vec<Arc<LoadedPlugin>>,
    plugins_by_id: HashMap<PluginKey, Arc<LoadedPlugin>>,
    tool_registry: Arc<RwLock<PluginToolRegistry>>,
    command_registry: Arc<ScopedRegistry<String, CommandCatalogItem>>,
    command_pipeline: Arc<
        crate::event_pipeline::PluginAroundPipeline<CommandDispatch, CommandResult, PluginError>,
    >,
    tool_before_pipeline:
        Arc<crate::event_pipeline::PluginTransformBailPipeline<ToolBeforeDispatch, ToolBeforeBail>>,
    tool_after_pipeline: Arc<crate::event_pipeline::PluginTransformPipeline<ToolAfterDispatch>>,
    lifecycle: lifecycle_hooks::LifecycleHooks,
    statuses: Arc<crate::status::StatusRegistry>,
    logs: Arc<PluginLogStore>,
    configured_plugins: BTreeMap<String, ConfiguredPlugin>,
    activation_blocks: BTreeMap<String, crate::activation::PluginActivationBlock>,
    activation_epochs: BTreeMap<String, u64>,
    reload_plan: crate::activation::PluginReloadPlan,
    profile_resolution: crate::profiles::PluginProfileResolutionMeta,
    prefetched_manifests: BTreeMap<String, PluginManifest>,
    service_bindings: BTreeMap<PluginServiceBindingKey, PluginServiceBinding>,
    timeouts: TimeoutsConfig,
    /// Underlying host handle; kept alive for callbacks.
    _host_handle: Arc<HostHandle>,
    /// Plugin ids whose transports we transferred to a successor host;
    /// `shutdown()` skips those so we don't kill what the new host is using.
    transferred_to_successor: Arc<tokio::sync::Mutex<std::collections::HashSet<PluginKey>>>,
    /// One owned shutdown operation; cancelling a waiter never cancels cleanup.
    shutdown_result:
        std::sync::Mutex<Option<tokio::sync::watch::Receiver<Option<PluginShutdownReport>>>>,
    /// Observed hook runs awaiting recording by the session runtime. Every
    /// dispatch pushes one record per plugin invocation; session operations
    /// drain the queue and attribute runs by `session_id`.
    hook_runs: Arc<Mutex<Vec<HookRunRecord>>>,
}

// Exhaustive compile-time proof that every field of `PluginHost` is `Send + Sync`.
// Adding any field without checking it here fails to compile.
const _: fn(&PluginHost) = |host| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    let PluginHost {
        sandbox_enabled,
        plugins,
        plugins_by_id,
        tool_registry,
        command_registry,
        command_pipeline,
        tool_before_pipeline,
        tool_after_pipeline,
        lifecycle,
        statuses,
        logs,
        configured_plugins,
        activation_blocks,
        activation_epochs,
        reload_plan,
        profile_resolution,
        prefetched_manifests,
        service_bindings,
        timeouts,
        _host_handle,
        transferred_to_successor,
        shutdown_result,
        hook_runs,
    } = host;
    assert_send_sync(sandbox_enabled);
    assert_send_sync(plugins);
    assert_send_sync(plugins_by_id);
    assert_send_sync(tool_registry);
    assert_send_sync(command_registry);
    assert_send_sync(command_pipeline);
    assert_send_sync(tool_before_pipeline);
    assert_send_sync(tool_after_pipeline);
    assert_send_sync(lifecycle);
    assert_send_sync(statuses);
    assert_send_sync(logs);
    assert_send_sync(configured_plugins);
    assert_send_sync(activation_blocks);
    assert_send_sync(activation_epochs);
    assert_send_sync(reload_plan);
    assert_send_sync(profile_resolution);
    assert_send_sync(prefetched_manifests);
    assert_send_sync(service_bindings);
    assert_send_sync(timeouts);
    assert_send_sync(_host_handle);
    assert_send_sync(transferred_to_successor);
    assert_send_sync(shutdown_result);
    assert_send_sync(hook_runs);
};

// SAFETY: Every field is exhaustively proven `Send + Sync` above. Explicit impls
// short-circuit rustc's recursive auto-trait solver in downstream async crates.
unsafe impl Send for PluginHost {}
unsafe impl Sync for PluginHost {}

fn tool_hook_context(
    plugin: &LoadedPlugin,
    tool_name: &str,
    session_id: Option<i64>,
    call_id: Option<i64>,
    workspace_root: Option<String>,
) -> HostCallbackContext {
    HostCallbackContext {
        mcp_app: None,
        caller: None,
        plugin_id: Some(plugin.key().to_string()),
        session_id,
        call_id,
        workspace_root,
        tool_name: Some(
            plugin
                .manifest_tool_name(tool_name)
                .unwrap_or_else(|| tool_name.to_string()),
        ),
        authority_token: None,
        http_binding_id: None,
        sandbox_enabled: None,
    }
}

fn validate_hook_handler_catalog(manifest: &PluginManifest) -> Result<(), PluginError> {
    let mut seen = std::collections::HashSet::new();
    for handler in &manifest.hook_handlers {
        let subscription = crate::sdk::HookSubscription::for_name(&handler.event);
        if handler.id.trim().is_empty()
            || handler.summary.trim().is_empty()
            || handler.help.trim().is_empty()
            || !subscription.is_some_and(|subscription| manifest.hooks.contains(subscription))
            || !seen.insert((&handler.event, &handler.id))
            || handler.translations.iter().any(|(locale, translated)| {
                locale.trim().is_empty()
                    || translated.summary.trim().is_empty()
                    || translated.help.trim().is_empty()
            })
        {
            return Err(PluginError::from_kind(
                PluginErrorKind::InvalidParams,
                format!(
                    "invalid or duplicate documentation for hook {}:{}",
                    handler.event, handler.id
                ),
            ));
        }
    }
    Ok(())
}

fn hook_registration_for_plugin(
    plugin: &LoadedPlugin,
) -> Result<HostHookRegistration, PluginError> {
    validate_hook_handler_catalog(&plugin.manifest)?;
    let (source, source_path) = plugin_source_summary(&plugin.configured_plugin);
    let trust_status = trust_status_for_level(plugin.trust_level.as_str()).to_string();
    let manifest_hash = manifest_hash(&plugin.manifest);
    let hooks = plugin
        .manifest
        .hook_handlers
        .iter()
        .filter(|handler| {
            crate::sdk::HookSubscription::for_name(&handler.event)
                .is_some_and(|subscription| plugin.manifest.hooks.contains(subscription))
        })
        .map(|handler| HostHookDescriptor {
            name: handler.event.clone(),
            handler_id: handler.id.clone(),
            summary: handler.summary.clone(),
            help: handler.help.clone(),
            translations: handler.translations.clone(),
            priority: handler.priority,
            filters: handler.filters.clone(),
            is_async: handler.is_async,
            enabled: true,
            trust_level: plugin.trust_level.clone(),
            trust_status: trust_status.clone(),
            source: source.clone(),
            source_path: source_path.clone(),
            current_hash: manifest_hash.clone(),
        })
        .collect::<Vec<_>>();

    Ok(HostHookRegistration {
        plugin_id: plugin.key(),
        trust_level: plugin.trust_level.clone(),
        trust_status,
        provenance: plugin.provenance.clone(),
        source,
        source_path,
        manifest_hash,
        hooks,
    })
}

fn plugin_source_summary(configured_plugin: &ConfiguredPlugin) -> (String, Option<String>) {
    match &configured_plugin.package {
        PluginPackage::Static {} => ("static".to_string(), None),
        PluginPackage::Cdylib { path, .. } => {
            ("cdylib".to_string(), Some(path.display().to_string()))
        }
        PluginPackage::Stdio { command, .. } => ("stdio".to_string(), Some(command.clone())),
        PluginPackage::Http { url, .. } => ("http".to_string(), Some(url.to_string())),
        PluginPackage::Wasm { path, .. } => ("wasm".to_string(), Some(path.display().to_string())),
    }
}

fn trust_status_for_level(level: &str) -> &'static str {
    match level {
        "static" | "verified" => "trusted",
        "checksummed" => "verified",
        "remote" => "remote",
        _ => "untrusted",
    }
}

fn manifest_hash(manifest: &PluginManifest) -> Option<String> {
    match serde_json::to_vec(manifest) {
        Ok(bytes) => Some(blake3::hash(&bytes).to_hex().to_string()),
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize plugin manifest for trust hash",
                    &error,
                ),
                "plugin manifest trust hash could not be computed"
            );
            None
        }
    }
}

fn unix_timestamp_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

fn transport_to_plugin_error(e: TransportError) -> PluginError {
    match e {
        TransportError::Cancelled => PluginError::from_kind(
            crate::sdk::PluginErrorKind::Cancelled,
            "plugin request was cancelled",
        ),
        TransportError::Plugin(pe) => pe,
        other => PluginError::internal(other.to_string()),
    }
}

fn merge_json(into: &mut serde_json::Value, from: serde_json::Value) {
    match (into, from) {
        (serde_json::Value::Object(map_into), serde_json::Value::Object(map_from)) => {
            for (k, v) in map_from {
                merge_json(map_into.entry(k).or_insert(serde_json::Value::Null), v);
            }
        }
        (slot, value) => {
            *slot = value;
        }
    }
}

// ---------- host construction ----------

/// Static registration of a bundled plugin.
pub struct StaticPluginRegistration {
    pub key: PluginKey,
    registration: StaticRegistration,
}

impl StaticPluginRegistration {
    /// Creates a static registration for an in-process `Plugin` implementation
    /// without a manifest transform.
    pub fn new<P: crate::sdk::Plugin>(key: PluginKey, plugin: P) -> Self {
        let inproc = InProcessTransport::new(plugin);
        Self {
            key,
            registration: StaticRegistration {
                builder: Box::new(move || Arc::new(inproc) as Arc<dyn PluginTransport>),
            },
        }
    }

    /// Register an in-process plugin with a host-side metadata transform.
    /// Both `meta/manifest` and `meta/init` pass through the same transform so
    /// the plugin contract remains immutable across initialization.
    pub fn new_with_manifest_transform<P, F>(key: PluginKey, plugin: P, transform: F) -> Self
    where
        P: crate::sdk::Plugin,
        F: Fn(&mut crate::sdk::PluginManifest) + Send + Sync + 'static,
    {
        let inproc = InProcessTransport::new_with_manifest_transform(plugin, transform);
        Self {
            key,
            registration: StaticRegistration {
                builder: Box::new(move || Arc::new(inproc) as Arc<dyn PluginTransport>),
            },
        }
    }
}

pub use agena_plugin_sdk::inspection::HostNotification;

/// Configuration for building a plugin host.
pub struct PluginHostBuildConfig {
    /// Built-in or statically linked plugins available for `PluginPackage::Static` entries.
    pub static_plugins: Vec<StaticPluginRegistration>,
    /// Effective `PluginsConfig` (including host settings and `plugins.list`).
    pub config: PluginsConfig,
    /// Active workspace root passed to plugin initialization and relative package resolution.
    pub workspace_root: PathBuf,
    /// Host Agena version string exposed in `InitContext`.
    pub agena_version: String,
    /// Optional HTTP callback base URL advertised to out-of-process HTTP plugins.
    pub callback_base_url: Option<String>,
    /// Optional `HostClient` implementation backing plugin→host callbacks (defaults to `NoopHostClient`).
    pub host_client: Option<Arc<dyn HostClient>>,
    /// Optional previous host: for any configured plugin whose config is byte-identical
    /// to the previous run, the old transport is reused (hot-reload).
    pub previous: Option<Arc<PluginHost>>,
    /// Snapshot of previously configured plugins keyed by canonical plugin ID for reload diffing.
    pub previous_plugins: HashMap<String, ConfiguredPlugin>,
}

impl PluginHostBuildConfig {
    /// Extracts the `previous_plugins` map from an earlier `PluginsConfig`.
    pub fn previous_plugins(previous_config: &PluginsConfig) -> HashMap<String, ConfiguredPlugin> {
        previous_config
            .list
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

// ---------- HostHandle: routes plugin -> host requests ----------

/// `HostHandle` is the shared object that knows how to answer plugin
/// callbacks. Stdio plugins receive a closure that calls into it; HTTP
/// plugins receive a callback URL + bearer token; cdylib plugins currently
/// don't get callbacks (would require shared FFI surface).
pub struct HostHandle {
    inner: tokio::sync::RwLock<Arc<dyn HostClient>>,
    /// Per-plugin bearer tokens for HTTP callbacks.
    tokens: tokio::sync::Mutex<HashMap<PluginKey, String>>,
    callback_routes: Arc<callback_rpc::CallbackRoutes>,
    callback_base_url: Option<String>,
    tool_registry: Arc<RwLock<PluginToolRegistry>>,
    scoped_tools: Arc<ScopedRegistry<ToolKey, RegisteredTool>>,
    command_registry: Arc<ScopedRegistry<String, CommandCatalogItem>>,
    /// Monotonic version of the command catalog. The command registry has no
    /// generation of its own, so mutations bump this counter and every catalog
    /// or registry response reports it; clients use it to detect a change.
    command_generation: Arc<AtomicU64>,
    plugin_indices: Arc<RwLock<HashMap<PluginKey, usize>>>,
    plugin_names: Arc<RwLock<HashMap<PluginKey, String>>>,
    hook_catalog: contribution_registry::ContributionRegistry<HostHookRegistration>,
    tool_registry_events: Arc<RwLock<VecDeque<ToolRegistryChangedEvent>>>,
    tool_registry_event_listener: Arc<RwLock<Option<ToolRegistryEventListener>>>,
    statuses: Arc<crate::status::StatusRegistry>,
    logs: Arc<PluginLogStore>,
    display: contribution_registry::ContributionRegistry<HostDisplayContribution>,
    host_notifications: Arc<RwLock<std::collections::VecDeque<HostNotification>>>,
    themes: contribution_registry::ContributionRegistry<HostThemePalette>,
    quotas: Arc<crate::quota::QuotaRegistry>,
    /// Plugin transport registry shared by the parent [`PluginHost`]. Lets
    /// the handle dispatch host->plugin calls (e.g. permission handler
    /// rendering) without holding a reference to PluginHost itself.
    plugin_transports: contribution_registry::ContributionRegistry<Arc<dyn PluginTransport>>,
    service_bindings: tokio::sync::RwLock<BTreeMap<PluginServiceBindingKey, PluginServiceBinding>>,
    effect_scopes: RwLock<HashMap<PluginKey, Arc<PluginEffectScope>>>,
    /// Short-lived callback authorities minted only while Host→Plugin work is
    /// in flight. They prevent stdio/http plugins from forging another
    /// session, call, workspace, or tool capability in plugin→host callbacks.
    callback_authorities: Arc<Mutex<HashMap<String, CallbackAuthorityRecord>>>,
}

const _: fn(&HostHandle) = |handle| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    let HostHandle {
        inner,
        tokens,
        callback_routes,
        callback_base_url,
        tool_registry,
        scoped_tools,
        command_registry,
        command_generation,
        plugin_indices,
        plugin_names,
        hook_catalog,
        tool_registry_events,
        tool_registry_event_listener,
        statuses,
        logs,
        display,
        host_notifications,
        themes,
        quotas,
        plugin_transports,
        service_bindings,
        effect_scopes,
        callback_authorities,
    } = handle;
    assert_send_sync(inner);
    assert_send_sync(tokens);
    assert_send_sync(callback_routes);
    assert_send_sync(callback_base_url);
    assert_send_sync(tool_registry);
    assert_send_sync(scoped_tools);
    assert_send_sync(command_registry);
    assert_send_sync(command_generation);
    assert_send_sync(plugin_indices);
    assert_send_sync(plugin_names);
    assert_send_sync(hook_catalog);
    assert_send_sync(tool_registry_events);
    assert_send_sync(tool_registry_event_listener);
    assert_send_sync(statuses);
    assert_send_sync(logs);
    assert_send_sync(display);
    assert_send_sync(host_notifications);
    assert_send_sync(themes);
    assert_send_sync(quotas);
    assert_send_sync(plugin_transports);
    assert_send_sync(service_bindings);
    assert_send_sync(effect_scopes);
    assert_send_sync(callback_authorities);
};

// SAFETY: Every field is exhaustively proven `Send + Sync` above.
unsafe impl Send for HostHandle {}
unsafe impl Sync for HostHandle {}

#[derive(Debug, Clone)]
struct CallbackAuthorityRecord {
    plugin_id: PluginKey,
    generation: u64,
    context: HostCallbackContext,
    completion: PluginCallCompletion,
    cancellation: tokio_util::sync::CancellationToken,
}

type ToolRegistryEventListener = Arc<dyn Fn(ToolRegistryChangedEvent) + Send + Sync>;

fn host_status_from(status: crate::status::PluginStatus) -> HostPluginStatus {
    HostPluginStatus {
        plugin_id: status.plugin_id,
        kind: status.kind.to_string(),
        state: status.state.to_string(),
        pid: status.pid,
        restart_count: status.restart_count,
        last_exit_code: status.last_exit_code,
        last_restart_at_ms: status.last_restart_at_ms,
        last_failure: status.last_failure,
    }
}

/// Required request envelopes share one wire shape. Callback authority is
/// validated before dispatch; deserializing this context does not authorize it.
/// Defaulted requests and strict envelopes keep their dedicated contracts.
#[derive(serde::Deserialize)]
struct HostRequestParams<T> {
    request: T,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
struct HostLogParams {
    level: LogLevel,
    message: String,
    #[serde(default)]
    fields: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct HostSubscribeParams {
    filter: EventFilter,
}

#[derive(serde::Deserialize)]
struct HostUnsubscribeParams {
    subscription_id: String,
}

#[derive(serde::Deserialize)]
struct HostConfigReadParams {
    #[serde(default)]
    path: Option<String>,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
struct HostPermissionCheckNetworkParams {
    target: String,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HostConfigReloadParams {
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HostConfigReloadStatusParams {
    request: HostConfigReloadStatusRequest,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
struct HostInvokeToolParams {
    tool: String,
    #[serde(default)]
    input: serde_json::Value,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
struct HostListToolsParams {
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize)]
struct HostStorageListParams {
    #[serde(default)]
    request: HostStorageListRequest,
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize, Default)]
struct HostSecretListParams {
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

#[derive(serde::Deserialize, Default)]
struct HostLspListServersParams {
    #[serde(rename = "context", default)]
    _context: Option<HostCallbackContext>,
}

fn host_unavailable(message: impl Into<String>) -> PluginError {
    PluginError::from_kind(PluginErrorKind::HostUnavailable, message.into())
}

fn scoped_context(
    plugin_id: Option<String>,
    context: Option<HostCallbackContext>,
) -> HostCallbackContext {
    let mut context = context.unwrap_or_default();
    if let Some(plugin_id) = plugin_id {
        context.plugin_id = Some(plugin_id);
    }
    context
}

fn current_tool_scope() -> Option<PluginScopeKey> {
    host_api::current_host_callback_context()
        .and_then(|context| context.session_id)
        .map(PluginScopeKey::session)
}

fn tool_registry_event_visible_in_scope(
    event: &ToolRegistryChangedEvent,
    scope: Option<&PluginScopeKey>,
) -> bool {
    match event.scope.as_deref() {
        None => true,
        Some(event_scope) => scope.is_some_and(|scope| scope.as_str() == event_scope),
    }
}

fn callback_context_from_params(
    params: &serde_json::Value,
) -> Result<Option<HostCallbackContext>, PluginError> {
    params
        .as_object()
        .and_then(|object| object.get("context"))
        .filter(|value| !value.is_null())
        .map(|value| {
            if !value.is_object() {
                return Err(PluginError::invalid_params(
                    "plugin callback context must be a JSON object",
                ));
            }
            serde_json::from_value(value.clone())
                .map_err(|error| PluginError::invalid_params_error(&error))
        })
        .transpose()
}

fn parse<T: DeserializeOwned>(v: serde_json::Value) -> Result<T, PluginError> {
    serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))
}

struct ScopedHostClient {
    handle: Arc<HostHandle>,
    plugin_id: String,
    plugin_key: PluginKey,
    effect_scope: Arc<PluginEffectScope>,
}

#[cfg(test)]
mod hook_run_visibility_tests {
    use super::*;

    #[test]
    fn successful_internal_hooks_do_not_create_transcript_activity() {
        let queue = Arc::new(Mutex::new(Vec::new()));
        push_hook_runs_into(
            &queue,
            vec![
                HookRunRecord::new(
                    "chat.system",
                    "agena.companion",
                    Some(7),
                    HookRunStatus::Applied,
                    "chat.system hook ran",
                    None,
                ),
                HookRunRecord::new(
                    "prompt.submit",
                    "test.prompt",
                    Some(7),
                    HookRunStatus::Applied,
                    "prompt.submit hook ran",
                    Some("   ".into()),
                ),
                HookRunRecord::new(
                    "session.end",
                    "test.observer",
                    Some(7),
                    HookRunStatus::Applied,
                    "session.end hook notified",
                    None,
                ),
                HookRunRecord::new(
                    "chat.params",
                    "test.noop",
                    Some(7),
                    HookRunStatus::Skipped,
                    "chat.params hook skipped",
                    Some("no changes".into()),
                ),
            ],
        );
        assert!(queue.lock().unwrap().is_empty());
    }

    #[test]
    fn actionable_hook_outcomes_and_failures_remain_visible() {
        let queue = Arc::new(Mutex::new(Vec::new()));
        push_hook_runs_into(
            &queue,
            vec![
                HookRunRecord::new(
                    "chat.system",
                    "agena.companion",
                    Some(7),
                    HookRunStatus::Applied,
                    "chat.system hook ran",
                    None,
                ),
                HookRunRecord::new(
                    "command.before",
                    "test.guard",
                    Some(7),
                    HookRunStatus::Applied,
                    "command.before hook aborted command",
                    Some("blocked by policy".into()),
                ),
                HookRunRecord::new(
                    "agent.stop",
                    "test.plan",
                    Some(7),
                    HookRunStatus::Applied,
                    "agent.stop hook blocked stop",
                    None,
                )
                .with_message(Some("Continue the approved plan".into())),
                HookRunRecord::new(
                    "chat.system",
                    "test.bad-plugin",
                    Some(7),
                    HookRunStatus::Failed,
                    "chat.system hook failed",
                    None,
                ),
                HookRunRecord::new(
                    "session.end",
                    "test.slow-plugin",
                    Some(7),
                    HookRunStatus::TimedOut,
                    "session.end hook timed out",
                    None,
                ),
            ],
        );
        let kept = queue.lock().unwrap();
        assert_eq!(kept.len(), 4);
        assert_eq!(
            kept.iter().map(|run| run.hook.as_str()).collect::<Vec<_>>(),
            ["command.before", "agent.stop", "chat.system", "session.end"]
        );
        assert_eq!(
            kept[1].message.as_deref(),
            Some("Continue the approved plan")
        );
    }
}
