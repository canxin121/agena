//! # agena-domain
//!
//! Stable domain values shared across Agena layers.
//!
//! This crate intentionally contains no database, runtime, transport, UI, or
//! provider SDK dependency: it is the vocabulary every other layer speaks.
//!
//! ## What lives here
//!
//! - **Models & execution** — [`Model`], [`ModelRef`], [`ModelCapabilities`],
//!   execution status/lifecycle/selection, and finish reasons.
//! - **Permissions** — [`PermissionConfig`], [`PermissionRequest`],
//!   [`PermissionReplyKind`], path/network access rules, and resolution
//!   outcomes.
//! - **Sessions & messages** — session lifecycle, message activities and
//!   parts, and pending interactive requests.
//! - **Providers & catalog** — provider ids, model metadata, and catalog
//!   values.
//! - **Utilities** — [`ActivityId`], [`ToolInvocation`], [`get_json_path`] JSON
//!   path evaluation, and shared [`text`] budgets and [`completeness`] metadata.
//!
//! Domain values serialize with `serde`. The shared helpers operate on plain
//! data without I/O.

pub const AGENA_CLIENT_NAME: &str = "agena";
pub const AGENA_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AGENA_USER_AGENT: &str = concat!("agena/", env!("CARGO_PKG_VERSION"));

mod access;
mod access_control;
mod activity;
mod activity_kind;
pub mod agent_teams;
mod attachment;
mod auto_compaction;
mod background_activity;
mod command_events;
pub mod completeness;
mod config_setting_source;
mod content;
mod context_policy;
mod doom_loop;
mod execution;
mod execution_events;
mod execution_lifecycle;
mod execution_selection;
mod execution_status;
mod finish_reason;
mod ids;
mod inline_ui;
mod interaction_notification;
mod json_path;
mod memory;
mod message_activity;
mod message_activity_values;
mod message_source;
mod model;
mod model_capabilities;
mod model_catalog_values;
mod model_metadata;
mod model_request_override;
mod model_selection;
mod model_values;
mod network_decision;
mod network_permission;
mod network_target;
mod operation_error;
mod part_kind;
mod path_access;
mod path_permission;
mod pending_interactive_request;
mod permission;
mod permission_config;
mod permission_events;
mod permission_interaction;
mod permission_outcome;
mod permission_request;
mod permission_resolution;
mod plugin_invocation;
mod process_values;
mod prompt_compaction;
mod prompt_tokens;
mod provider_retry;
mod reasoning;
mod request_performance;
mod role;
pub mod session_checkpoints;
mod session_conversation;
mod session_cost;
mod session_state;
mod session_summary;
mod session_usage;
mod session_working_directories;
mod stream_error;
mod structured;
pub mod text;
mod thinking;
mod time_range;
mod tool_api;
mod tool_effects;
mod tool_invocation;
mod tool_output;
mod tool_permission;
mod tool_permission_config;
mod tool_result;
mod usage_period;
mod usage_query;
mod usage_stats;
mod user_input;
mod user_input_events;

pub mod activity_view;
mod external_agent;
mod external_agent_details;
mod external_agent_lifecycle;
pub mod mcp_app_tools;
pub mod mcp_connections;
pub mod mcp_elicitation;
mod mcp_exposure;
pub mod mcp_sampling;
pub mod session_kernel;
pub use access::{AccessKind, AccessSelector, PathKind};
pub use access_control::{
    AccessControlConfig, DEFAULT_PERMISSION_PROFILE_ID, PermissionConversationBinding,
    PermissionProfile, PermissionUserBinding, ResolvedAccessControl,
};
pub use activity::{
    ActivityPayload, ActivityProvenance, ActivityState, CancellationOutcome, CancellationResult,
    ComposerActivity, ComposerDocument, ComposerNode, ErrorActivity, ExecutionTarget,
    InteractionActivity, NoticeActivity, OperationAuthorization, OperationPermission,
    ReasoningActivity, ResourceActivity, ResourceDelivery, ResourceKind, ResourceReference,
    SkillReferenceActivity, TextArtifactActivity, TextSegmentActivity,
};
pub use activity_kind::{
    ACTIVITY_KIND_ERROR, ACTIVITY_KIND_HOOK, ACTIVITY_KIND_INTERACTION, ACTIVITY_KIND_NOTICE,
    ACTIVITY_KIND_OPERATION, ACTIVITY_KIND_REASONING, ACTIVITY_KIND_RESOURCE,
    ACTIVITY_KIND_SKILL_REFERENCE, ACTIVITY_KIND_TEXT, ActivityKind, ActivityKindCategory,
    ActivityKindId, builtin_activity_kind_defaults, builtin_activity_kinds,
};
pub use activity_view::{ActivityView, DeltaMode, PartDocument, RawOutput, RenderDelta, ViewBlock};
pub use attachment::{
    AttachmentItem, AttachmentKind, AttachmentPart, AttachmentSource, safe_attachment_filename,
};
pub use auto_compaction::{
    ModelCompactionConfig, ResolvedAutoCompactionPolicy, SessionAutoCompactionConfig,
};
pub use background_activity::{
    BackgroundActivity, BackgroundActivityChangedEvent, BackgroundActivityEventReason,
    BackgroundActivityKind, BackgroundActivityStatus,
};
pub use command_events::CommandOutputStream;
pub use config_setting_source::{
    config_setting_has_override, config_setting_inheritance_override_path,
    config_setting_override_path, config_setting_requires_group_reset,
};
pub use content::{
    ContentChunk, ContentCursor, ContentDocument, ContentField, ContentFormat, ContentInput,
    ContentKind, ContentPage, ContentPayload, ContentRange, ContentRef, ContentResource,
    ContentState, ContentTextPage, ContentTextPosition, ContentTextSlice, DocumentMutation,
    MAX_DOCUMENT_BLOCKS, MAX_DOCUMENT_BYTES, MAX_TERMINAL_FRAME_BYTES, TerminalAttributes,
    TerminalCellRun, TerminalColor, TerminalSnapshot,
};
pub use context_policy::ContextPolicy;
pub use doom_loop::{DoomLoopHit, DoomLoopPolicy};
pub use execution::{ExecutionFailureKind, ExecutionOutcome, ExecutionPhase, ExecutionSource};
pub use execution_events::{ExecutionFinishedEvent, ExecutionStartedEvent};
pub use execution_lifecycle::{ExecutionLifecycle, ExecutionTransitionError};
pub use execution_selection::ExecutionSelection;
pub use execution_status::{ExecutionStatus, ExecutionStatusTransitionError};
pub use external_agent::{
    ACP_INLINE_ATTACHMENT_PREFIX, ACP_SESSION_ID_START, AcpConfig, EXTERNAL_AGENT_COMMAND_PREFIX,
    EXTERNAL_AGENT_URL_INPUT_KIND, EXTERNAL_AGENT_URL_OPEN_OPTION, ExternalAgent,
    ExternalAgentAuth, ExternalAgentAuthAccount, ExternalAgentAuthAction, ExternalAgentAuthFlow,
    ExternalAgentAuthMethod, ExternalAgentAuthStatus, ExternalAgentCatalogEntry,
    ExternalAgentCommand, ExternalAgentConfig, ExternalAgentOption, ExternalAgentOptionChange,
    ExternalAgentOptionKind, ExternalAgentOptionType, ExternalAgentOptionValue,
    ExternalAgentOptions, ExternalAgentProvider, ExternalAgentProviderTarget,
    ExternalAgentProviders, ExternalAgentSelection, ResolvedExternalAgent,
    external_agent_authorization_url, external_agent_command_input, is_acp_session_id,
    valid_external_agent_id, valid_terminal_environment_name,
    validate_external_agent_terminal_launch,
};
pub use external_agent_details::{
    ExternalAgentCompaction, ExternalAgentCost, ExternalAgentDetails, ExternalAgentMessage,
    ExternalAgentNotice, ExternalAgentSubagent, ExternalAgentSuggestion,
    ExternalAgentSuggestionBlock, ExternalAgentTerminal, ExternalAgentWorkItem,
    ExternalAgentWorkKind,
};
pub use external_agent_lifecycle::{
    ExternalAgentArchiveFilter, ExternalAgentForkPoint, ExternalAgentHistoryPreview,
    ExternalAgentHistoryPreviewTurn, ExternalAgentIndexCapabilities, ExternalAgentIndexedSession,
    ExternalAgentSessionAction, ExternalAgentSessionCapabilities, ExternalAgentSessionInfo,
    ExternalAgentSessionMetadata, ExternalAgentSessionResult, ExternalAgentWorkspaceAction,
    ExternalAgentWorkspaceResult,
};
pub use finish_reason::{FinishReason, RunAbortReason};
pub use ids::{
    ActivityId, AssistantReplyId, BlobId, CommandId, ContentEpoch, ContentId, ExecutionId,
    KernelEpoch, MessageId, PartId, RunId, TextSegmentId, ToolCallId, TurnId,
};
pub use interaction_notification::InteractionNotificationLevel;
pub use json_path::{JsonPathError, format_json_path, get_json_path, parse_json_path};
pub use mcp_exposure::McpExposure;
pub use memory::{
    MemoryKind, MemoryMetadata, MemoryOrigin, MemoryRevision, MemoryScope, MemorySource,
    MemoryStatus,
};
pub use message_activity::{
    ArtifactRef, FileChangeKind, OperationUserInput, OperationUserInputRecord, SearchResultItem,
    TableColumn, TodoItem, TodoPriority, TodoStatus, UserInputOption, UserInputQuestion,
    UserInputReply, UserInputRequest, user_input_answers_is_empty,
};
pub use message_activity_values::{
    ErrorPart, FileChangeRecord, ReasoningPart, TextPart, WebSearchResult,
};
pub use message_source::MessageSource;
pub use model::{AdapterId, IdentifierError, ModelId, ModelRef, ModelRefParseError, ProviderId};
pub use model_capabilities::ModelCapabilities;
pub use model_catalog_values::{
    Model, ModelSpeedMode, ModelThinkingMode, compare_thinking_mode_strength,
};
pub use model_metadata::{
    ModelMetadata, ModelPricing, ModelPricingTier, ModelTokenLimits, non_empty_model_pricing,
    normalize_model_assistant_reasoning_field, normalize_model_default_temperature,
    normalize_model_default_top_k, normalize_model_default_top_p,
    normalize_model_output_modalities,
};
pub use model_request_override::ModelSpeedModeRequestOverride;
pub use model_selection::{ApprovalModelSelection, ModelSelectionConfig};
pub use model_values::{CapabilitySupport, ModelInputModality, ModelLifecycle};
pub use network_decision::{
    validate_persisted_network_decision, validate_persisted_network_rule_key,
};
pub use network_permission::{
    NetworkAction, NetworkEgressConfig, NetworkIngressConfig, NetworkPeerConfig,
    NetworkPermissionConfig, NetworkPortConfig, NetworkProtocol, NetworkRuleConfig,
};
pub use network_target::{NetworkTarget, NetworkTargetParseError};
pub use operation_error::OperationError;
pub use part_kind::PartKind;
pub use path_access::{PathAccessModes, PathPermissionMode};
pub use path_permission::{PathPermissionConfig, canonical_permission_path};
pub use pending_interactive_request::{
    PendingInteractiveRequest, PendingInteractiveRequestContext,
};
pub use permission::{PermissionMode, PermissionReplyKind, PermissionScope};
pub use permission_config::{
    COMMAND_CLASS_DANGEROUS, COMMAND_CLASS_NO_OP, COMMAND_CLASS_ROUTINE, PathClassPromptFlags,
    PermissionConfig, RUNTIME_STATE_PATH, RUNTIME_STATE_PATH_GLOB, TOOL_CLASS_READ_ONLY,
};
pub use permission_events::{
    PermissionRepliedEvent, PermissionRequestedEvent, PermissionRuleEvent, ToolPolicyDeniedEvent,
    ToolUserDeclinedEvent,
};
pub use permission_interaction::{PendingPermission, PermissionReply, PermissionRequest};
pub use permission_outcome::{PermissionAuthorityKind, PolicyDeniedResult, UserDeclinedResult};
pub use permission_request::{
    ActionSpec, DecisionTrace, DecisionTraceStep, PermissionAction, PolicySourceKind,
};
pub use permission_resolution::{
    PermissionDecision, PermissionResolution, PermissionResolutionSource, decide_from_mode,
};
pub use plugin_invocation::PluginInvocation;
pub use process_values::{
    ProcessEvent, ProcessShell, ProcessStatus, ProcessStream, ProcessSummary, TerminalScreen,
};
pub use prompt_compaction::{
    PromptCompactionActivity, PromptCompactionCompletedEvent, PromptCompactionStrategy,
    PromptCompactionTrigger,
};
pub use prompt_tokens::PromptTokenUsageSnapshot;
pub use provider_retry::{ProviderRetryEvent, ProviderRetryResolvedEvent, ProviderRetryStatus};
pub use reasoning::AssistantReasoningField;
pub use request_performance::RequestPerformance;
pub use role::Role;
pub use session_checkpoints::{
    MAX_CHECKPOINT_DIFF_BYTES, MAX_SESSION_CHECKPOINTS, SessionCheckpointDiffResponse,
    SessionCheckpointListResponse, SessionCheckpointSummary,
};
pub use session_conversation::{ConversationMode, SessionConversation};
pub use session_cost::{ModelCostBreakdown, SessionCostSummary};
pub use session_state::{
    AgentAssignment, AgentIsolation, AgentStatus, AgentWorktree, RewindMode, SessionLifecycleState,
    SessionRelationKind, SessionStateKind, WorkflowState,
};
pub use session_summary::{SessionListRequest, SessionSummary};
pub use session_usage::{SessionUsage, SessionUsageLimitBasis};
pub use session_working_directories::{
    RegisterSessionWorkingDirectory, RemoveSessionWorkingDirectory, SessionWorkingDirectoriesView,
    SessionWorkingDirectory, SessionWorkingDirectoryAccess, SessionWorkingDirectoryRegistration,
    SessionWorkingDirectoryRemoval,
};
pub use stream_error::StreamErrorEvent;
pub use structured::{StructuredField, StructuredObject, StructuredValue};
pub use thinking::{
    ConfiguredModeDefault, ConfiguredThinkingStrategy, ReasoningEffort, ThinkingDisplay,
    ThinkingRequest,
};
pub use time_range::TimeRange;
pub use tool_api::{
    APPROVE_ACTION_FUNCTION, BLOCK_ACTION_FUNCTION, CONTROL_FUNCTION_NAMES, ToolApiCall,
    ToolApiFunction, is_control_function_name,
};
pub use tool_effects::{FilesystemAccess, FilesystemEffect, FilesystemEffects, NetworkEffect};
pub use tool_invocation::ToolInvocation;
pub use tool_output::{ToolManagedOutput, ToolOutput};
pub use tool_permission::ToolPermissionRules;
pub use tool_permission_config::{
    SHELL_COMMAND_RULE_GROUP, ToolPermissionConfig, command_class_keyword,
};
pub use tool_result::ToolResultState;
pub use usage_period::UsagePeriod;
pub use usage_query::{UsageStatsQuery, parse_usage_date_boundary};
pub use usage_stats::{
    ModelUsageBreakdown, ProviderUsageBreakdown, SessionUsageBreakdown, UsageBillableUnitTotal,
    UsageDailyBreakdown, UsagePerformanceTotals, UsageStats, UsageTotals, format_usage_count,
};
pub use user_input::{
    PendingInteractiveRequestKind, UserInputKind, UserInputReplyKind, UserInputSource,
};
pub use user_input_events::UserInputRequestedEvent;
mod availability_outcome;
pub use availability_outcome::{
    CapabilitySourceKind, CapabilityUnavailableResult, ToolUnavailableResult,
};

// Semantic, immutable rich passages embedded in assistant replies.
pub use inline_ui::{
    INLINE_UI_MAX_BLOCKS, INLINE_UI_MAX_BYTES, INLINE_UI_TOOL, INLINE_UI_VERSION, InlineBlock,
    InlineChartType, InlineComparisonRow, InlineDocument, InlineIcon, InlineMetric, InlineSeries,
    InlineStep, InlineTone,
};

pub use inline_ui::{
    INLINE_UI_MAX_REFERENCES, INLINE_UI_REFERENCE_PREFIX, InlineReferenceSpan, InlineUiReferences,
    PreparedInlineUi, expand_inline_references, inline_reference_candidates,
    inline_reference_spans, inline_reference_tool_id, is_inline_ui_prepare_tool,
};

pub use inline_ui::{
    UI_MAX_EVALUATION_STEPS, UI_MAX_NODES, UiAction, UiActionResult, UiKind, UiNode, UiOption,
    UiProgram, UiResolvedNode, UiState, UiStateField, UiStateKind, UiView, ui_identifier,
    ui_supported_operators,
};

pub use inline_ui::{InlinePanelPatch, InlinePhase, InlineSnapshot, InlineUpdate};

pub use inline_ui::expand_inline_references_with;

mod channel_access;
pub use channel_access::*;

mod message_identity;
pub use message_identity::*;

mod session_kind;
pub use session_kind::*;

mod session_owner;
pub use session_owner::*;
