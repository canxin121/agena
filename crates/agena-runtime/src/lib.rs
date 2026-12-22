#![allow(unused_imports)]
// Apple ld cannot encode all compact-unwind offsets for this large test
// binary. This linker-only diagnostic does not indicate a Rust warning.

//! # agena-runtime
//!
//! Runtime primitives, concrete adapters, and application composition for
//! Agena — the shared engine behind the CLI, TUI, and API server.
//!
//! This crate is the top-level runtime assembly layer. It composes layered
//! configuration (`agena-runtime-config`), built-in tools
//! (`agena-runtime-tools`), session orchestration (`agena-runtime-session`),
//! provider adapters (`agena-runtime-provider`), bundled/external plugins,
//! MCP/LSP bridges, SQLite persistence, and the model catalog into one
//! reloadable application runtime.
//!
//! ## Runtime assembly & entry points
//!
//! - [`bootstrap_application_services`] — preflights and assembles the full
//!   runtime (database, snapshot store, plugin host, provider/model catalog,
//!   MCP/LSP managers, scheduler, and `SessionManager`) into
//!   [`RuntimeApplicationServices`].
//! - [`build_app_runtime`] — construct the full runtime (store, event bus,
//!   plugin host, provider catalog) and run an async application on it.
//! - [`ensure_default_thread_stack`] — configure the default thread stack
//!   size before launching the async runtime.
//! - **Lifecycle & control services** — [`RuntimeControlService`],
//!   [`RuntimeStatusService`], [`RuntimeProviderAuthService`],
//!   [`RuntimeToolExecutionService`], [`ModelCatalogRuntimeService`], and
//!   [`RuntimeLiveSignalService`] coordinate hot reload, background tasks,
//!   live invalidation signals, and graceful drain.
//!
//! ## Public surfaces re-exported here
//!
//! - [`session`] — session model, persistence, history, and execution.
//! - [`tool`] — tool contracts, shell execution, code search, and tool
//!   search.
//! - [`provider`] — provider-facing ports and wire types.
//! - [`plugins`] — bundled plugin composition and registration.
//! - `authorization`, `part`, `provider_state`, `permission`, `identity` — the shared
//!   contracts from [`agena_runtime_contracts`].
//!
//! Internal modules (composition, model catalog, background tasks, policy,
//! reload, refresh) are private; the crate exposes the composed behavior
//! through the application facade and the re-exported surfaces above.
//!
//! ## Architecture Position
//!
//! Top-level runtime assembly layer (see [agena_docs](../agena_docs/index.html)
//! for the full workspace map).
//!
//! - **Upstream (consumed by):** [agena_application](../agena_application/index.html),
//!   [agena_api_server](../agena_api_server/index.html),
//!   [agena_cli](../agena_cli/index.html), and the `agena` binary entrypoint.
//! - **Downstream (composes):** [agena_runtime_config](../agena_runtime_config/index.html),
//!   [agena_runtime_session](../agena_runtime_session/index.html),
//!   [agena_runtime_tools](../agena_runtime_tools/index.html),
//!   [agena_runtime_provider](../agena_runtime_provider/index.html),
//!   [agena_runtime_plugins](../agena_runtime_plugins/index.html),
//!   [agena_bundled_plugins](../agena_bundled_plugins/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html),
//!   [agena_storage](../agena_storage/index.html) /
//!   [agena_storage_sqlite](../agena_storage_sqlite/index.html),
//!   [agena_mcp_client](../agena_mcp_client/index.html),
//!   [agena_lsp](../agena_lsp/index.html), and
//!   [agena_scheduler](../agena_scheduler/index.html).
//! - **Boundary:** Owns process-wide runtime bootstrap, hot reload, model
//!   catalog composition, and lifecycle services; contains no HTTP/WS transport
//!   framing or CLI/TUI presentation.
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_runtime::{
//!     RuntimeBootstrapRequest, bootstrap_application_services, build_app_runtime,
//!     ensure_default_thread_stack,
//! };
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     ensure_default_thread_stack();
//!     let workspace_root = std::env::current_dir()?;
//!     let rt = build_app_runtime()?;
//!     rt.block_on(async move {
//!         let request = RuntimeBootstrapRequest {
//!             workspace_root: Some(workspace_root),
//!             ..RuntimeBootstrapRequest::default()
//!         };
//!         let _bootstrapped = bootstrap_application_services(request).await?;
//!         Ok::<(), Box<dyn std::error::Error>>(())
//!     })
//! }
//! ```

extern crate self as agena_runtime;

pub use agena_runtime_contracts::{authorization, identity};
mod config;
pub use agena_runtime_contracts::{part, provider_state};
pub use agena_runtime_session::AppError;
mod model_catalog;
pub use agena_runtime_contracts::permission;
/// Re-exported bundled and runtime plugin surfaces (provided tools, sources, inline UI, and storage).
pub mod plugins {
    pub use agena_bundled_plugins::plugins::{provided, sources};
    pub use agena_runtime_plugins::plugins::inline_ui;
    pub use agena_runtime_plugins::plugins::storage;
}
pub use agena_runtime_provider::provider;
mod runtime;
pub use agena_runtime_session as session;
/// Re-exported built-in tool contracts, executors, and registries from `agena-runtime-tools`.
pub mod tool {
    pub use agena_runtime_tools::tool::*;
}

mod activity;
mod application_services;
mod background_task;
mod background_task_completion;
mod background_task_registry;
mod background_task_spec;
mod background_task_state;
mod blocking;
mod bootstrap_error;
mod bootstrap_request;
mod bootstrap_result;
mod composition;
mod control_state;
mod invocation_guard;
mod live_signal;
mod lsp_config;
mod mcp_runtime;
pub use agena_runtime_config::{
    McpHttpAuthConfig, McpServerConfig, PromptLayersConfig, mcp_connections,
    resolve_mcp_instructions,
};
pub use mcp_runtime::mcp_server_spec;
mod model_catalog_cache;
mod model_catalog_composition;
mod model_catalog_curation;
mod model_catalog_http;
mod model_catalog_live;
mod model_catalog_runtime_service;
mod model_catalog_service;
mod model_catalog_source;
mod oauth_callback;
mod optional;
mod output_format;
mod ownership_audit;
mod periodic;
mod plugin_composition;
mod policy;
mod process_state;
mod provider_composition;
mod refresh;
mod refresh_policy;
mod reload;
mod reload_gate;
mod reload_watch;
mod runtime_authentication_service;
mod runtime_composition_config;
mod runtime_control_service;
mod runtime_status_service;
mod runtime_tool_execution_service;
mod scheduler_composition;
mod services;
mod snapshot;
mod snapshot_state;
mod staleness;
mod store;
mod task_state;
mod tracing_config;
mod watch;
mod watch_paths;

pub use runtime::bootstrap_application_services;

pub(crate) use agena_bundled_plugins::tool::{memory_plugin_id, new_memory_plugin};
pub use agena_runtime_config::default_config_path;
pub(crate) use agena_runtime_config::project_config_path;
pub use agena_runtime_config::runtime_config_settings_service::list_json_path;
pub use agena_runtime_config::{
    AmazonBedrockProviderOptions, AnthropicProviderOptions, AppliedLayer, ConfigResolution,
    ConfigResolutionMeta, ConfigSource, GeminiInteractionsProviderOptions, GeminiProviderOptions,
    GitlabProviderOptions, HttpProviderAdapterConfig, OllamaProviderOptions,
    OpenAiChatCompletionsProviderOptions, OpenAiResponsesProviderOptions,
    ProviderAdapterDefinition, ResolvedConfig, ResolvedProviderAdapterConfig,
    ResolvedProviderAuthConfig, ResolvedProviderConfig, RuntimeConfig, SessionCompactionConfig,
    SessionConfig, SimpleHttpProviderOptions, UiConfig, config_resolution_json_value,
    resolved_config_json_value,
};
pub use agena_runtime_config::{ConfigEnvironment, ProcessEnvironment};
pub(crate) use agena_runtime_config::{
    ConfigError, apply_config_env_number, config_error_to_settings_error, merge_optional_config,
    normalize_config_optional, parse_config_bool, parse_config_json, read_config_json,
    settings_error_to_config_error,
};
pub(crate) use agena_runtime_config::{
    ConfigOverride, LoadConfigRequest, RuntimeConfigOverrideError,
    parse_config_override_expressions,
};
pub use agena_runtime_config::{
    ConfigSettingsDeleteInput, ConfigSettingsEditOptions, ConfigSettingsEditResponse,
    ConfigSettingsGetInput, ConfigSettingsLayer, ConfigSettingsListInput, ConfigSettingsListItem,
    ConfigSettingsListResponse, ConfigSettingsPatchInput, ConfigSettingsPathInput,
    ConfigSettingsReadResponse, ConfigSettingsReloadResponse, ConfigSettingsSetInput,
    ConfigSettingsSource, ConfigSettingsValidateInput, ConfigSettingsValidateResponse,
    RuntimeConfigSettingsError, RuntimeConfigSettingsErrorKind, RuntimeConfigSettingsService,
    RuntimeSettingsDocumentValidator, config_settings_layer_path, delete_runtime_file_setting,
    list_runtime_file_settings, patch_runtime_file_settings, read_runtime_file_setting,
    set_runtime_file_setting, validate_runtime_file_settings,
};
pub(crate) use agena_runtime_config::{LSP_PLUGIN_ID, LspConfig};
pub use agena_runtime_config::{
    RuntimeConfigurationError, RuntimeConfigurationService, RuntimeConfigurationSnapshot,
};
pub(crate) use agena_runtime_plugins::CallbackOnDrop;
pub(crate) use agena_runtime_plugins::plugin_config::{
    dispatch_config_if_nonempty, merge_bundled_plugin_config,
};
pub(crate) use agena_runtime_plugins::plugin_runtime_service::dispatch_plugin_rpc;
pub use agena_runtime_plugins::plugin_runtime_service::{
    PluginRuntimeRpcError, PluginRuntimeService, PluginToolDescriptor, RuntimePluginToolCatalogItem,
};
pub(crate) use agena_runtime_plugins::plugin_shutdown::PluginShutdownCoordinator;
pub(crate) use agena_runtime_plugins::plugin_slot::{
    current_plugin_host, install_global_plugin_host, install_plugin_host,
};
pub(crate) use agena_runtime_provider::provider_model_catalog_priorities;
pub(crate) use agena_runtime_provider::{
    JsonEventPayload, ProviderJsonStreamError, json_events, json_events_with_done, json_lines,
};
pub(crate) use agena_runtime_provider::{configured_enabled_adapter_ids, configured_local_models};
pub(crate) use agena_runtime_session::ContextGovernor;
pub use agena_runtime_session::RuntimeMetricsSnapshot;
pub use agena_runtime_session::RuntimeSessionManagerConfig;
pub(crate) use agena_runtime_session::SessionScopeReconfiguration;
pub(crate) use agena_runtime_session::merge_system_prompts;
pub(crate) use agena_runtime_session::resolve_installation_id;
pub(crate) use agena_runtime_session::run_session_maintenance;
pub(crate) use agena_runtime_session::runtime_metrics_snapshot;
pub(crate) use agena_runtime_session::{
    APPROX_CHARS_PER_TOKEN, MIN_PROMPT_BUDGET_TOKENS, estimate_prompt_tokens_from_chars,
    prompt_token_budget, session_output_token_budget,
};
pub(crate) use agena_runtime_session::{AbortOnDrop, spawn_abortable, spawn_detached};
pub use agena_runtime_session::{
    McpAppServerTask, McpAppServerTaskProtocol, McpAppViewError, McpAppViews,
    OperatorToolExecutionOutcome, SessionToolExecutionError, SessionToolExecutionOutcome,
    SessionToolExecutionService,
};
pub use agena_runtime_session::{
    RewindMode, SessionCreateRequest, SessionExecutionReplyRequest, SessionExecutionRequest,
    SessionForkRequest, SessionPermissionReplyRequest, SessionRewindRequest, SessionRunOptions,
    SessionUserRunRequest,
};
pub use agena_runtime_session::{
    SessionExecutionAttempt, SessionExecutionControl, SessionExecutionControlError,
};
pub use agena_runtime_session::{
    SessionExecutionCommandError, SessionExecutionCommandOutcome, SessionExecutionCommandService,
};
pub use agena_runtime_session::{
    SessionExecutionContext, SessionPresentation, SessionQueryError, SessionQueryService,
};
pub use agena_runtime_session::{
    SessionPluginCommandError, SessionPluginCommandRequest, SessionPluginCommandService,
};
pub(crate) use agena_runtime_session::{
    estimate_auto_compaction_limit_tokens, estimate_auto_compaction_reserve_tokens,
    estimate_prompt_budget_threshold_tokens, estimate_session_context_usable_tokens,
};
pub(crate) use agena_runtime_session::{
    record_provider_call, record_provider_stream, record_tool_execution, session_finished,
    session_started,
};
pub(crate) use agena_runtime_tools::{
    MonitorError, MonitorListener, MonitorRead, MonitorReadParams, MonitorRegistry, MonitorService,
    MonitorStart, MonitorStartParams, MonitorStopOutcome, default_monitor_registry,
};
pub(crate) use agena_runtime_tools::{
    agena_home_dir, generated_image_artifact_path, project_state_dir,
};
pub use application_services::{
    RuntimeAcpSessionServices, RuntimeApplicationRepositories, RuntimeApplicationServices,
};
pub(crate) use application_services::{
    RuntimeApplicationServiceCompositionInputs, compose_runtime_application_services,
};
pub use background_task::{
    RuntimeBackgroundTask, RuntimeBackgroundTaskControlError, RuntimeBackgroundTaskKind,
    RuntimeBackgroundTaskOrigin, RuntimeBackgroundTaskOutcome, RuntimeBackgroundTaskStart,
    RuntimeBackgroundTaskStatus,
};
pub(crate) use background_task_completion::RuntimeBackgroundTaskCompletion;
pub(crate) use background_task_registry::{
    RuntimeBackgroundTaskListener, RuntimeBackgroundTaskRegistry,
};
pub(crate) use background_task_spec::RuntimeBackgroundTaskSpec;
pub(crate) use background_task_state::RuntimeBackgroundTaskState;
pub use bootstrap_error::{RuntimeBootstrapError, RuntimeBootstrapErrorKind};
pub use bootstrap_request::{
    RuntimeBootstrapPreflight, RuntimeBootstrapRequest, resolve_runtime_bootstrap_preflight,
};
pub use bootstrap_result::RuntimeBootstrapResult;
pub(crate) use bootstrap_result::{
    RuntimeBootstrapComposition, RuntimeBootstrapLifecycle, compose_runtime_bootstrap,
};
pub(crate) use composition::{
    DatabaseCompositionInputs, ModelCatalogRuntimeConfig, PluginCompositionInputs,
    RuntimeSessionBuildConfig, RuntimeSnapshotCompositionInputs, SessionCompositionInputs,
    ToolCompositionInputs, compose_runtime_snapshot_state, session_build_config_from_resolved,
    spawn_runtime_maintenance_loops,
};
pub(crate) use control_state::RuntimeControlState;
pub(crate) use invocation_guard::{try_enter_delegation, try_enter_invocation};
pub(crate) use live_signal::LiveSignalHub;
pub use live_signal::{
    RuntimeLiveSignal, RuntimeLiveSignalItem, RuntimeLiveSignalObservation,
    RuntimeLiveSignalObserver, RuntimeLiveSignalService, RuntimeLiveSignalSubscription,
};
pub(crate) use lsp_config::compose_lsp_services;
pub(crate) use mcp_runtime::{
    MCP_PLUGIN_ID, McpConfig, McpRuntimeConfig, build_configured_mcp_manager_with_state,
    mcp_config_from_plugins,
};
pub(crate) use model_catalog_cache::{
    ModelCatalogCacheCodecError, model_catalog_cache_record_from_document,
    model_catalog_snapshot_from_cache_record,
};
pub(crate) use model_catalog_composition::{
    ModelCatalogCompositionError, ModelCatalogPublicSourceResult, compose_model_catalog_document,
};
pub(crate) use model_catalog_curation::{
    ModelCatalogCurationError, curate_catalog_document, curate_live_catalog_document,
};
pub(crate) use model_catalog_http::build_default_public_model_catalog_source;
pub(crate) use model_catalog_live::{
    LiveProviderCatalogBuildError, build_live_provider_catalog_document,
};
pub use model_catalog_runtime_service::ModelCatalogRuntimeService;
pub(crate) use model_catalog_service::{ModelCatalogPublicSource, ModelCatalogService};
pub(crate) use model_catalog_source::{
    ModelCatalogConfiguredPublicSource, ModelCatalogRemoteDocumentFetcher,
    ModelCatalogRemoteSource, ModelCatalogRemoteSourceKind, default_public_model_catalog_sources,
    public_model_catalog_sources_enabled,
};
pub use oauth_callback::{
    RuntimeOAuthCallbackError, parse_oauth_callback_url, wait_for_oauth_callback,
    wait_for_oauth_callback_async,
};
pub use output_format::{OutputFormat, OutputFormatParseError};
pub(crate) use periodic::{run_periodic, wait_for_tick_or_shutdown};
pub(crate) use plugin_composition::compose_plugin_host;
pub(crate) use policy::RuntimeSchedulingPolicy;
pub(crate) use process_state::RuntimeProcessState;
pub(crate) use refresh::run_cancellable_refresh;
pub(crate) use refresh_policy::should_refresh;
pub use reload::{RuntimeReloadCause, RuntimeReloadReport, capture_deferred_reloads};
pub(crate) use reload_gate::ReloadGate;
pub(crate) use reload_watch::run_reload_watch_loop;
pub use runtime_authentication_service::{
    ProviderAvailabilityStatus, RuntimeAuthFlowContinue, RuntimeAuthFlowResult,
    RuntimeAuthFlowStart, RuntimeCredentialRecord, RuntimeProviderAuthError,
    RuntimeProviderAuthService,
};
pub(crate) use runtime_composition_config::RuntimeCompositionConfig;
pub use runtime_control_service::{
    RuntimeBackgroundTaskWork, RuntimeControlService, RuntimeControlServiceError,
};
pub use runtime_status_service::{
    RuntimeCommandStatus, RuntimeCommandsStatus, RuntimeLspServerStatus, RuntimeLspStatus,
    RuntimeMcpCredentialConflict, RuntimeMcpOAuthHealth, RuntimeMcpServerStatus, RuntimeMcpStatus,
    RuntimeStatusService, RuntimeStatusSnapshot,
};
pub use runtime_tool_execution_service::{
    RuntimeToolDescriptor, RuntimeToolExecutionError, RuntimeToolExecutionErrorKind,
    RuntimeToolExecutionService, RuntimeToolHumanPresentation, RuntimeToolResultProjection,
};
pub(crate) use scheduler_composition::compose_scheduler;
pub(crate) use services::RuntimeServiceBundle;
pub(crate) use snapshot::SnapshotMetadata;
pub(crate) use snapshot_state::RuntimeSnapshotState;
pub(crate) use staleness::is_stale;
pub(crate) use store::{SnapshotStore, TaskControl};
pub(crate) use task_state::RuntimeTaskState;

impl agena_runtime_session::PeriodicControl for store::TaskControl {
    fn is_shutdown(&self) -> bool {
        self.is_shutdown()
    }

    fn notify(&self) -> &tokio::sync::Notify {
        self.notify()
    }
}
pub(crate) use agena_bundled_plugins::tool::{new_web_plugin, web_plugin_id};
pub(crate) use agena_runtime_session::{UsageStatRecord, summarize_usage_records};
pub(crate) use tracing_config::{
    RuntimeDatabaseCompositionError, apply_runtime_tracing_filter, connect_runtime_database,
};
pub use tracing_config::{RuntimeTracingConfiguration, runtime_env_filter};
pub(crate) use watch::{capture_watch_path_stamps, diff_watch_path_stamps};
pub(crate) use watch_paths::{WatchPathSet, runtime_watch_paths};

/// Handle used by runtime composition to reload the active tracing filter.
pub type TracingFilterReloadHandle =
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>;

/// Production worker-thread stack size used by deep tool and session flows.
///
/// Release builds keep the standard 2 MiB async worker stack: optimized
/// frames are small enough that the deepest reply/continuation chain stays
/// well under it. Debug builds get 8 MiB because unoptimized state-machine
/// frames are tens of KiB each: the tool-success path
/// (`resolve_pending_tool` -> `apply_tool_success` -> `persist` ->
/// `run_transaction_effects`) measures well over 2 MiB of stack in a debug
/// binary and previously crashed with `has overflowed its stack` on the
/// tokio worker.
#[cfg(debug_assertions)]
pub const APP_RUNTIME_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;
/// Production worker-thread stack size (2 MiB) used in release builds.
#[cfg(not(debug_assertions))]
pub const APP_RUNTIME_THREAD_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Raise the default stack for `std::thread` spawns (tokio's blocking pool
/// and the plugin-host helper threads) to match the async worker stack.
/// macOS gives freshly spawned threads a 512 KiB default stack, which the
/// deep plugin/tool dispatch chains exceed in debug builds. No-op in release
/// builds, which run fine on the platform default.
///
/// Must be called from `main` before any runtime thread is spawned.
pub fn ensure_default_thread_stack() {
    #[cfg(debug_assertions)]
    {
        const WANTED: usize = 8 * 1024 * 1024;
        let current = std::env::var("RUST_MIN_STACK")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        if current < WANTED {
            // SAFETY: called once from `main` before any thread is spawned,
            // so no other thread can concurrently read the environment while
            // it is mutated.
            unsafe {
                std::env::set_var("RUST_MIN_STACK", WANTED.to_string());
            }
        }
    }
}

/// Build the multi-thread Tokio runtime used by Agena binaries.
pub fn build_app_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(APP_RUNTIME_THREAD_STACK_SIZE)
        .build()
}

/// Runtime-owned model protocol, separate from the plugin execution service.
pub use agena_tool_api as tool_api;
