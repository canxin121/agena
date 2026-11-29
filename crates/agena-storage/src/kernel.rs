//! Intent-based session capabilities. Business callers receive only the ports
//! they need; backend composition lives in `crate::backend::kernel`.
//!
//! Owned read values have no generic save/JSON-patch path. Executor handles
//! bind session, execution, generation and service epoch, and cannot be built
//! or deserialized by a producer.

use std::sync::Arc;

pub use agena_domain::session_kernel::*;
use agena_domain::{
    ComposerDocument, ContentId, ExecutionId, ExecutionSelection, KernelEpoch, PermissionMode,
};
use serde::{Deserialize, Serialize};

use crate::backend::kernel::{Command, KernelBackend, Mutation, Scope};

pub use crate::backend::kernel::KernelPorts as SessionKernel;

mod import;
pub use import::SessionImportValidator;
mod lifecycle;
pub use lifecycle::*;
mod session_storage;
pub use session_storage::*;

mod blob;
mod history_views;
mod prompt;
mod read;
pub use history_views::{
    MessageHistoryPage, MessageHistorySummary, OwnedToolCursor, OwnedToolPage, TranscriptPage,
    TranscriptPosition,
};
mod snapshot;
pub use prompt::{PromptEntry, PromptReplay, PromptTool, PromptView};
pub use read::{
    ReadBudget, ReadBudgetSnapshot, ReadLease, ReadOwner, ReadSource, ReadView, modeled_read_bytes,
};
pub use snapshot::{
    ExportReport, HistorySnapshot, HistorySnapshotInfo, SnapshotCursor, SnapshotEntry, SnapshotPage,
};
mod activity;
mod activity_output;
mod loss;
pub use loss::{CaptureLoss, CaptureLossCounters, CaptureLossCursor, CaptureLossPage};
mod events;
pub use activity::{
    ActiveActivityCursor, ActiveActivityPage, ActivityHandle, ActivityOutputPosition,
    ActivityOutputRead, BackgroundActivityKind, BackgroundActivityNotice, BackgroundActivityOutcome,
    BackgroundActivityStart, BackgroundActivityView, BackgroundActivityWakeBudget,
    PluginCommandActivityOrigin,
};
pub use activity_output::{
    ActivityOutputHead, ActivityOutputPage, ActivityOutputRetention, ActivityOutputTerminal,
    MAX_ACTIVITY_OUTPUT_BYTES, MAX_ACTIVITY_OUTPUT_CHUNKS,
};
pub use blob::{BlobDescriptor, BlobRange, BlobReader, PreparedBlob};
mod output;
pub use events::{
    AssistantDocumentKey, AssistantDocumentUpdate, DocumentOutput, EventCursor, EventKind,
    EventPage, EventPayload, EventProjection, EventRecord, EventSnapshot, LogOutput, MixedOutput,
    TerminalOutput,
};
pub(crate) mod watch;
pub use output::{
    CaptureEnd, ContentDescriptor, ContentRetention, ContentStreamView, ContentWatch, TextCursor,
    TextOutput, TextRange,
};
pub use watch::{
    ChangeKind, KernelChange, KernelWatch, SessionListChange, SessionListState, WatchError,
};

/// Origin-owned usage projected from a provider round or a completed tool.
/// The payload excludes replay, tool output and other session content.
#[derive(Clone, Copy)]
pub enum UsageScope<'a> {
    Instance(&'a agena_domain::UsageStatsQuery),
    Session(SessionId),
}

#[derive(Debug)]
pub struct StoredUsageObservation {
    pub session_id: SessionId,
    pub session_title: String,
    pub is_subagent: bool,
    pub created_at_ms: i64,
    pub source: StoredUsageSource,
}

#[derive(Debug)]
pub enum StoredUsageSource {
    /// Provider-state version, model reference and normalized usage as JSON.
    Round(String),
    /// Attributed usage stored under the provider-tool result metadata key.
    Tool(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KernelError {
    #[error("invalid command: {0}")]
    Invalid(String),
    #[error("{0} does not exist in this scope")]
    NotFound(String),
    #[error("the operation belongs to a different session or attempt")]
    Ownership,
    #[error("attempt generation has been superseded")]
    StaleAttempt,
    #[error("conflicting state or command identity: {0}")]
    Conflict(String),
    #[error("execution {0} has pending guidance to consume before successful completion")]
    PendingDelivery(ExecutionId),
    #[error("the message queue is paused")]
    QueuePaused,
    #[error("an earlier input or a running execution still owns the queue")]
    QueueOutOfOrder,
    #[error("kernel capacity exhausted; operation was not admitted")]
    Busy,
    #[error("command was not committed: {0}")]
    Storage(String),
    #[error("commit outcome is unknown; retry request {request_id}: {diagnostic}")]
    CommitUnknown {
        request_id: RequestId,
        diagnostic: String,
    },
    #[error("kernel has shut down")]
    Closed,
    #[error("content cursor is no longer valid; read a new content snapshot")]
    ContentReset,
    #[error("content {content} retains positions from {retained_start}; requested {requested}")]
    ContentGap {
        content: ContentId,
        requested: u64,
        retained_start: u64,
    },
}

impl From<TransitionError> for KernelError {
    fn from(error: TransitionError) -> Self {
        match error {
            TransitionError::StaleAttempt => Self::StaleAttempt,
            other => Self::Conflict(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, KernelError>;

/// How much of a conversation a `Clear` command hides.
///
/// Both modes keep every stored fact: entries, content and segments remain in
/// the database. They differ only in what the transcript and the model see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearMode {
    /// Start over completely: the transcript and the model both see nothing
    /// from before the clear. The retired segments stay stored.
    History,
    /// Start the model over while keeping the transcript readable, so the old
    /// turns remain browsable but stop being part of the next prompt.
    Context,
}

/// A client-generated durable idempotency identity. Retrying a different
/// payload with the same identity conflicts, rather than replaying by accident.
pub type RequestId = agena_domain::CommandId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: SessionId,
    pub workspace_id: Option<i64>,
    pub title: String,
    pub favorite: bool,
    pub pinned: bool,
    pub selection: Option<ExecutionSelection>,
    pub metadata_version: MetadataVersion,
    pub membership_generation: MembershipGeneration,
}

/// Compact facts for a session listing. Counts are maintained with the
/// underlying commands; reading a summary never aggregates the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummaryView {
    pub state: agena_domain::SessionStateKind,
    pub parent_session_id: Option<SessionId>,
    pub root_session_id: SessionId,
    pub depth: u32,
    pub relation_kind: agena_domain::SessionRelationKind,
    pub agent_name: Option<String>,
    pub agent_status: Option<agena_domain::AgentStatus>,
    pub child_session_count: u64,
    pub id: SessionId,
    pub workspace_id: Option<i64>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agent: Option<agena_domain::ExternalAgent>,
    /// Bot this conversation belongs to, when any.
    pub owner_bot_id: Option<String>,
    /// Entrance shape of a Bot conversation: `local`, `direct`, `group`, `broadcast`.
    pub owner_surface: Option<String>,
    pub favorite: bool,
    pub pinned: bool,
    pub metadata_version: MetadataVersion,
    pub membership_generation: MembershipGeneration,
    pub entry_count: u64,
    pub user_message_count: u64,
    pub queued_executions: u64,
    pub running_executions: u64,
    pub last_message_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Keyset position in one workspace, ordered by (updated_at_ms, id) descending.
/// A listing is live: changes between pages can move a session to an earlier page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionSummaryCursor {
    pub workspace_id: Option<i64>,
    pub updated_at_ms: i64,
    pub id: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummaryPage {
    pub total: Option<u64>,
    pub workspace_id: Option<i64>,
    pub sessions: Vec<SessionSummaryView>,
    pub next: Option<SessionSummaryCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MetadataChange {
    /// Optional compare-and-set, enforced in the metadata transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<i64>,
    pub title: Option<String>,
    pub favorite: Option<bool>,
    pub pinned: Option<bool>,
    /// A protocol acknowledgement also updates the observed Agent title.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_external_agent_title: bool,
    /// Absent leaves the session layer unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<agena_prompt_layers::PromptLayer>,
    /// Empty string clears the named agent profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Explicitly resume or lock automatic naming. Enabling resets its schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_title: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic_title: Option<AutomaticTitleUpdate>,
}

/// Field-level selection changes are merged against the current value inside
/// the command transaction; detached selections cannot replace newer fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelectionChange {
    Model(Option<agena_domain::ModelRef>),
    ThinkingMode(Option<String>),
    SpeedMode(Option<String>),
    Verbosity(Option<String>),
    ParallelToolCalls(Option<bool>),
}

/// Exact-target queue controls, checked with the queue version in the writer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueChange {
    Pause(bool),
    EditText {
        execution: ExecutionId,
        generation: AttemptGeneration,
        text: String,
    },
    Remove {
        execution: ExecutionId,
        generation: AttemptGeneration,
    },
}

/// Durable intent survives queue suspension and service recovery. Control
/// executions have their own local notice anchor, never a fabricated user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPurpose {
    #[default]
    Message,
    Continuation,
    Compaction,
    PluginCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlExecutionPurpose {
    Continuation,
    Compaction,
}

impl From<ControlExecutionPurpose> for ExecutionPurpose {
    fn from(value: ControlExecutionPurpose) -> Self {
        match value {
            ControlExecutionPurpose::Continuation => Self::Continuation,
            ControlExecutionPurpose::Compaction => Self::Compaction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionView {
    pub id: ExecutionId,
    pub session_id: SessionId,
    pub message_id: EntryId,
    pub generation: AttemptGeneration,
    pub phase: ExecutionPhase,
    #[serde(default)]
    pub purpose: ExecutionPurpose,
}

/// Durable facts of one exact attempt, including an older retry generation.
/// Unlike a user entry projection, generation never follows the execution's
/// current generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionAttemptView {
    pub session_id: SessionId,
    pub execution_id: ExecutionId,
    pub message_id: EntryId,
    pub generation: AttemptGeneration,
    pub current_generation: AttemptGeneration,
    pub phase: ExecutionPhase,
    pub owner_epoch: Option<KernelEpoch>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryPayload {
    User {
        document: ComposerDocument,
        /// Verified sender. Absent only on entries written before identity was
        /// recorded; such entries are never treated as instance-operator input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<agena_domain::MessageAuthor>,
        /// Platform and exact external conversation the message arrived from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<agena_domain::MessageOrigin>,
        /// Context attached by trusted submission hooks, consumed during model
        /// input assembly. Transcript surfaces render only the document.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        model_context: Vec<String>,
    },
    /// A plugin's user input added at the next boundary of an existing turn.
    PluginPrompt(PluginPrompt),
    Text {
        content_id: ContentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<ContentId>,
    },
    Reasoning {
        content_id: ContentId,
    },
    Tool {
        tool_id: ToolId,
    },
    Interaction {
        interaction_id: InteractionId,
    },
    Notice {
        text: String,
    },
    /// A user-invoked plugin command that launched persistent work.
    PluginCommand {
        plugin_id: String,
        command_id: String,
        operation: ToolId,
    },
    Compaction {
        summary: ContentId,
        through: EntryId,
    },
    /// A conversation was told to start its model context over.
    ///
    /// This is the prompt-window boundary a `clear` with `context_only`
    /// installs. It carries no summary and is never a compaction: the old turns
    /// remain in the transcript and nothing was summarized, so presenting it as
    /// one would claim output the user never got.
    ContextCleared {
        through: EntryId,
    },
}

pub const MAX_USER_CONTEXT_BYTES: usize = 200_000;
pub const MAX_USER_CONTEXT_BLOCK_BYTES: usize = 100_000;
pub const MAX_USER_CONTEXT_BLOCKS: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginPrompt {
    pub text: String,
    pub author: agena_domain::MessageAuthor,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_context: Vec<String>,
}

impl PluginPrompt {
    pub fn document(&self) -> ComposerDocument {
        ComposerDocument(vec![agena_domain::ComposerNode::Text {
            text: self.text.clone(),
        }])
    }
}

/// Prepared contents of one user message, including host-verified metadata.
#[derive(Clone)]
pub struct UserMessageInput {
    pub document: ComposerDocument,
    pub author: Option<agena_domain::MessageAuthor>,
    pub origin: Option<agena_domain::MessageOrigin>,
    pub model_context: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryView {
    pub id: EntryId,
    pub origin_session_id: SessionId,
    pub message_id: EntryId,
    pub execution_id: ExecutionId,
    pub generation: AttemptGeneration,
    pub revision: EntryRevision,
    pub created_at_ms: i64,
    pub response_entry_id: Option<EntryId>,
    pub execution_phase: ExecutionPhase,
    /// Whether any attempt of this input has been claimed. A queued retry
    /// must not turn an already submitted user message back into pending input.
    #[serde(default)]
    pub execution_started: bool,
    /// Current attempt for user input; owning attempt for response content.
    pub execution_generation: AttemptGeneration,
    /// Capture state of the entry's own content stream. `Open` is the only
    /// state that proves the model is still writing this text/reasoning part;
    /// a running attempt alone does not.
    #[serde(default)]
    pub content_state: Option<CaptureState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_kind: Option<agena_domain::ContentKind>,
    /// The summary stream and checkpoint of a maintenance compaction round
    /// must not be presented as ordinary assistant answers.
    #[serde(default)]
    pub compaction_phase: Option<ProviderRoundPhase>,
    #[serde(default)]
    pub compaction_committed: bool,
    pub payload: EntryPayload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub session: SessionId,
    pub membership: MembershipGeneration,
    pub segment_sequence: i64,
    pub ordinal: u32,
    /// The durable entry at this position. A later generation is compatible
    /// when an append copied the same `(sequence, ordinal)` mapping forward.
    #[serde(default)]
    pub anchor: Option<EntryId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub metadata: SessionMetadata,
    pub entries: Vec<EntryView>,
    pub next: Option<HistoryCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveExecutionCursor {
    pub session: SessionId,
    pub after: ExecutionId,
}

/// A bounded page of work owned by this session. Inherited history never
/// makes another session's execution claimable or active here.
#[derive(Debug, Clone, Serialize)]
pub struct ActiveExecutionPage {
    pub executions: Vec<ExecutionView>,
    pub next: Option<ActiveExecutionCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PendingInteractionCursor {
    pub session: SessionId,
    pub after: InteractionId,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingInteractionPage {
    pub interactions: Vec<InteractionView>,
    pub next: Option<PendingInteractionCursor>,
    pub has_more: bool,
}

/// Bounded control facts from one committed read snapshot. Transcript/content
/// pages are independent reads and never delay a command's control projection.
#[derive(Debug, Clone, Serialize)]
pub struct SessionControlSnapshot {
    pub control_version: i64,
    pub metadata: SessionMetadata,
    pub summary: SessionSummaryView,
    pub configuration: SessionConfiguration,
    pub pending_interactions: PendingInteractionPage,
    pub active_executions: ActiveExecutionPage,
    #[serde(serialize_with = "serialize_control_execution")]
    pub active_execution: Option<agena_domain::ExecutionLifecycle>,
}

fn serialize_control_execution<S: serde::Serializer>(
    value: &Option<agena_domain::ExecutionLifecycle>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    enum Borrowed<'a> {
        Active {
            execution_id: &'a ExecutionId,
            phase: &'a agena_domain::ExecutionPhase,
        },
        Terminal {
            execution_id: &'a ExecutionId,
            outcome: &'a agena_domain::ExecutionOutcome,
        },
    }
    value
        .as_ref()
        .map(|execution| match execution {
            agena_domain::ExecutionLifecycle::Active {
                execution_id,
                phase,
            } => Borrowed::Active {
                execution_id,
                phase,
            },
            agena_domain::ExecutionLifecycle::Terminal {
                execution_id,
                outcome,
            } => Borrowed::Terminal {
                execution_id,
                outcome,
            },
        })
        .serialize(serializer)
}

/// Exact outcome of this command, captured in its transaction. The position
/// is not obtained by re-reading metadata after another writer has run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitReceipt<T> {
    pub position: CommitPosition,
    pub value: T,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchCursor {
    pub session: SessionId,
    pub epoch: KernelEpoch,
    pub position: CommitPosition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InteractionRequest {
    Permission {
        action_key: String,
        description: String,
    },
    Input {
        request: agena_domain::UserInputRequest,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberPermission {
    pub mode: PermissionMode,
    pub scope: agena_domain::PermissionScope,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolStart {
    pub call_id: String,
    pub name: String,
    pub input: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub phase: ToolPhase,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolView {
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub entry_id: EntryId,
    pub id: ToolId,
    pub execution_kind: ToolExecutionKind,
    pub round_id: RoundId,
    pub phase: ToolPhase,
    pub call: ToolStart,
    pub result: Option<serde_json::Value>,
    pub revision: EntryRevision,
    pub outputs: Vec<ContentDescriptor>,
    pub activities: Vec<agena_domain::ActivityId>,
    pub interactions: Vec<InteractionId>,
    pub blobs: Vec<BlobDescriptor>,
}

/// Canonical result metadata for a terminal tool originally executed by this
/// session. Unlike transcript projections, these records remain readable after
/// membership changes and never include a fork's inherited tool references.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InteractionView {
    pub created_at_ms: i64,
    pub decided_at_ms: Option<i64>,
    pub id: InteractionId,
    pub tool_id: ToolId,
    pub request: InteractionRequest,
    pub decision: Option<InteractionDecision>,
    pub remembered: Option<RememberPermission>,
    pub revision: EntryRevision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRoundView {
    pub execution_id: ExecutionId,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub id: RoundId,
    pub phase: ProviderRoundPhase,
    pub inputs: Vec<EntryId>,
    pub provider_state: Option<serde_json::Value>,
}

pub(crate) struct KernelInner {
    pub backend: Arc<dyn KernelBackend>,
    pub epoch: KernelEpoch,
}

/// User-facing mutations. This capability cannot claim work, mint an output
/// writer, finish a tool, or access content maintenance.
#[derive(Clone)]
pub struct SessionCommands(pub(crate) Arc<KernelInner>);

/// Scheduler/executor-only entry point. Issued separately during composition.
#[derive(Clone)]
pub struct ExecutorCommands(pub(crate) Arc<KernelInner>);

#[derive(Clone)]
pub struct KernelReader(pub(crate) Arc<KernelInner>);

#[derive(Clone)]
pub struct AttemptHandle {
    pub(crate) inner: Arc<KernelInner>,
    pub(crate) scope: Scope,
}

#[derive(Clone)]
pub struct RoundHandle {
    pub(crate) attempt: AttemptHandle,
    pub(crate) id: RoundId,
}

pub struct ExternalAgentRoundStart {
    pub round: RoundHandle,
    pub previous: Option<ExternalAgentResume>,
    pub link: Option<ExternalAgentLink>,
    pub pending: Option<ExternalAgentPendingTurn>,
    pub selection: agena_domain::ExternalAgentSelection,
    pub state: ExternalAgentState,
    pub continuity: Option<ExternalAgentRoundContinuity>,
}

#[derive(Clone)]
pub struct ToolHandle {
    pub(crate) round: RoundHandle,
    pub(crate) id: ToolId,
}

/// A stable transcript identity while the provider assembles arguments. It
/// cannot execute, request permission or publish a result before finalization.
#[derive(Clone)]
pub struct ToolDraftHandle(ToolHandle);

impl ToolDraftHandle {
    pub fn id(&self) -> ToolId {
        self.0.id
    }
    pub async fn finalize(
        &self,
        request: RequestId,
        input: serde_json::Value,
    ) -> Result<CommitReceipt<ToolHandle>> {
        let result = self
            .0
            .round
            .attempt
            .inner
            .command(
                request,
                Command::FinalizeTool {
                    scope: self.0.round.attempt.scope,
                    tool: self.0.id,
                    input,
                },
            )
            .await?;
        match result.value {
            Mutation::Tool(id) if id == self.0.id => Ok(CommitReceipt {
                position: result.position,
                value: self.0.clone(),
            }),
            _ => Err(unexpected()),
        }
    }
}

impl KernelInner {
    async fn command(
        &self,
        request_id: RequestId,
        command: Command,
    ) -> Result<CommitReceipt<Mutation>> {
        self.backend.commit(request_id, command).await
    }
}

fn unexpected() -> KernelError {
    KernelError::Storage("backend returned an incompatible command result".into())
}

impl SessionCommands {
    pub async fn create(
        &self,
        request: RequestId,
        workspace_id: i64,
        title: String,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        let result = self
            .0
            .command(
                request,
                Command::CreateSession {
                    workspace_id,
                    title,
                },
            )
            .await?;
        match result.value {
            Mutation::Session(value) => Ok(CommitReceipt {
                position: result.position,
                value: *value,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn update_metadata(
        &self,
        request: RequestId,
        session: SessionId,
        change: MetadataChange,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        let result = self
            .0
            .command(request, Command::Metadata { session, change })
            .await?;
        match result.value {
            Mutation::Session(value) => Ok(CommitReceipt {
                position: result.position,
                value: *value,
            }),
            _ => Err(unexpected()),
        }
    }
    /// Apply all requested fields together, preserving every unmentioned field.
    pub async fn patch_selection(
        &self,
        request: RequestId,
        session: SessionId,
        expected_version: i64,
        changes: Vec<SelectionChange>,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        control_metadata_receipt(
            self.0
                .command(
                    request,
                    Command::SelectionPatch {
                        session,
                        expected_version,
                        changes,
                    },
                )
                .await?,
        )
    }

    /// Version and attempt identity are checked in the same transaction as the effect.
    pub async fn control_queue(
        &self,
        request: RequestId,
        session: SessionId,
        expected_control_version: i64,
        change: QueueChange,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        control_metadata_receipt(
            self.0
                .command(
                    request,
                    Command::QueueControl {
                        session,
                        expected_control_version,
                        change,
                    },
                )
                .await?,
        )
    }

    pub async fn update_selection(
        &self,
        request: RequestId,
        session: SessionId,
        change: SelectionChange,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        let result = self
            .0
            .command(request, Command::Selection { session, change })
            .await?;
        match result.value {
            Mutation::Session(value) => Ok(CommitReceipt {
                position: result.position,
                value: *value,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn send(
        &self,
        request: RequestId,
        session: SessionId,
        document: ComposerDocument,
    ) -> Result<CommitReceipt<ExecutionView>> {
        self.send_as(request, session, document, None, None).await
    }

    /// Submit user input together with its verified sender and arrival origin.
    pub async fn send_as(
        &self,
        request: RequestId,
        session: SessionId,
        document: ComposerDocument,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> Result<CommitReceipt<ExecutionView>> {
        self.send_with_blobs_as(request, session, document, &[], author, origin)
            .await
    }
    pub async fn cancel(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(
                    request,
                    Command::Cancel {
                        session,
                        execution,
                        expected_generation: None,
                        epoch: None,
                    },
                )
                .await?,
        )
    }
    /// Cancel the current generation on behalf of runtime-owned callbacks.
    /// Raw cancellation retains its original command identity; this operation
    /// additionally records ownership when cancelling never-claimed input.
    pub async fn cancel_owned(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(
                    request,
                    Command::Cancel {
                        session,
                        execution,
                        expected_generation: None,
                        epoch: Some(self.0.epoch),
                    },
                )
                .await?,
        )
    }

    /// Fence only this generation. The writer validates the expected
    /// generation in the same transaction as cancellation; a stale client
    /// cannot stop a replacement attempt or close its content streams.
    pub async fn cancel_attempt(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(
                    request,
                    Command::Cancel {
                        session,
                        execution,
                        expected_generation: Some(generation),
                        epoch: Some(self.0.epoch),
                    },
                )
                .await?,
        )
    }

    /// Cancel only while input is still queued. The writer serializes this
    /// decision against claim, so editing a queued message cannot stop a run.
    pub async fn cancel_queued(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(request, Command::CancelQueued { session, execution })
                .await?,
        )
    }
    /// Atomically removes all inputs that have not started. A concurrent claim
    /// either wins first and is preserved, or observes the cancelled attempt.
    pub async fn clear_queued(
        &self,
        request: RequestId,
        session: SessionId,
    ) -> Result<CommitReceipt<u64>> {
        let receipt = self
            .0
            .command(request, Command::ClearQueued { session })
            .await?;
        match receipt.value {
            Mutation::ClearedQueued(value) => Ok(CommitReceipt {
                position: receipt.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn retry(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(request, Command::Retry { session, execution })
                .await?,
        )
    }
    pub async fn reply(
        &self,
        request: RequestId,
        session: SessionId,
        interaction: InteractionId,
        decision: InteractionDecision,
        remember: Option<RememberPermission>,
    ) -> Result<CommitReceipt<InteractionDecision>> {
        let result = self
            .0
            .command(
                request,
                Command::Reply {
                    session,
                    interaction,
                    decision,
                    remember,
                },
            )
            .await?;
        match result.value {
            Mutation::Decision(value) => Ok(CommitReceipt {
                position: result.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
}

fn execution_receipt(result: CommitReceipt<Mutation>) -> Result<CommitReceipt<ExecutionView>> {
    match result.value {
        Mutation::Execution(value) => Ok(CommitReceipt {
            position: result.position,
            value,
        }),
        _ => Err(unexpected()),
    }
}

impl ExecutorCommands {
    pub async fn claim(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<AttemptHandle>> {
        self.claim_ordered(request, session, execution, false, None)
            .await
    }
    /// Claim only the FIFO head, with no concurrent running owner. This writer
    /// fence also covers resume while an old paused supervisor is settling.
    pub async fn claim_next(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<CommitReceipt<AttemptHandle>> {
        self.claim_ordered(request, session, execution, true, None)
            .await
    }
    /// Claim the FIFO head only for the generation selected by this
    /// supervisor. Cancelling and retrying queued input must not transfer a
    /// later attempt to an older supervisor with different options or budget.
    pub async fn claim_next_generation(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
        expected_generation: AttemptGeneration,
    ) -> Result<CommitReceipt<AttemptHandle>> {
        self.claim_ordered(request, session, execution, true, Some(expected_generation))
            .await
    }

    /// Cancel the runnable FIFO head before claiming it, and record the reason
    /// in the same transaction. Unstarted cancelled inputs stay out of prompts.
    pub async fn cancel_next_generation(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
        expected_generation: AttemptGeneration,
        notice: String,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.0
                .command(
                    request,
                    Command::CancelNext {
                        session,
                        execution,
                        expected_generation,
                        notice,
                    },
                )
                .await?,
        )
    }

    async fn claim_ordered(
        &self,
        request: RequestId,
        session: SessionId,
        execution: ExecutionId,
        ordered: bool,
        expected_generation: Option<AttemptGeneration>,
    ) -> Result<CommitReceipt<AttemptHandle>> {
        let command = if ordered {
            Command::ClaimNext {
                session,
                execution,
                epoch: self.0.epoch,
                expected_generation,
            }
        } else {
            Command::Claim {
                session,
                execution,
                epoch: self.0.epoch,
            }
        };
        let result = execution_receipt(self.0.command(request, command).await?)?;
        let scope = Scope {
            session,
            execution,
            generation: result.value.generation,
            epoch: self.0.epoch,
        };
        Ok(CommitReceipt {
            position: result.position,
            value: AttemptHandle {
                inner: self.0.clone(),
                scope,
            },
        })
    }
}

impl AttemptHandle {
    pub fn execution_id(&self) -> ExecutionId {
        self.scope.execution
    }
    pub fn generation(&self) -> AttemptGeneration {
        self.scope.generation
    }
    pub async fn begin_round(
        &self,
        request: RequestId,
        inputs: Vec<EntryId>,
    ) -> Result<CommitReceipt<RoundHandle>> {
        let result = self
            .inner
            .command(
                request,
                Command::BeginRound {
                    scope: self.scope,
                    inputs,
                },
            )
            .await?;
        match result.value {
            Mutation::Round(id) => Ok(CommitReceipt {
                position: result.position,
                value: RoundHandle {
                    attempt: self.clone(),
                    id,
                },
            }),
            _ => Err(unexpected()),
        }
    }
    /// Capture the complete current model window in transcript order, using
    /// the latest committed checkpoint and excluding failed/compaction output.
    /// An oversized window fails admission; it is never silently shortened.
    pub async fn begin_current_round(
        &self,
        request: RequestId,
    ) -> Result<CommitReceipt<RoundHandle>> {
        self.round_command(
            request,
            Command::BeginCurrentRound {
                scope: self.scope,
                take_external_agent_resume: false,
            },
        )
        .await
    }

    /// Capture the prior continuation while this attempt opens the peer.
    /// Binding the active native conversation consumes it before prompting.
    pub async fn begin_external_agent_round(
        &self,
        request: RequestId,
    ) -> Result<CommitReceipt<ExternalAgentRoundStart>> {
        let receipt = self
            .inner
            .command(
                request,
                Command::BeginCurrentRound {
                    scope: self.scope,
                    take_external_agent_resume: true,
                },
            )
            .await?;
        match receipt.value {
            Mutation::ExternalAgentRound {
                round,
                previous,
                link,
                pending,
                selection,
                state,
                continuity,
            } => Ok(CommitReceipt {
                position: receipt.position,
                value: ExternalAgentRoundStart {
                    round: RoundHandle {
                        attempt: self.clone(),
                        id: round,
                    },
                    previous,
                    link,
                    pending,
                    selection,
                    state: *state,
                    continuity,
                },
            }),
            _ => Err(unexpected()),
        }
    }

    /// Capture a bounded prefix of the current window for incremental
    /// compaction. A successful checkpoint can cover only this captured prefix.
    pub async fn begin_compaction(
        &self,
        request: RequestId,
        max_entries: usize,
    ) -> Result<CommitReceipt<RoundHandle>> {
        self.round_command(
            request,
            Command::BeginCompactionRound {
                scope: self.scope,
                max_entries,
            },
        )
        .await
    }

    async fn round_command(
        &self,
        request: RequestId,
        command: Command,
    ) -> Result<CommitReceipt<RoundHandle>> {
        let receipt = self.inner.command(request, command).await?;
        match receipt.value {
            Mutation::Round(id) => Ok(CommitReceipt {
                position: receipt.position,
                value: RoundHandle {
                    attempt: self.clone(),
                    id,
                },
            }),
            _ => Err(unexpected()),
        }
    }
    /// Decide the normal stop boundary atomically with delivery publication.
    /// A ready decision fences guidance until this attempt begins a new round.
    pub async fn prepare_stop(
        &self,
        request: RequestId,
        conditions: StopConditions,
    ) -> Result<CommitReceipt<StopDecision>> {
        let receipt = self
            .inner
            .command(
                request,
                Command::PrepareStop {
                    scope: self.scope,
                    conditions,
                },
            )
            .await?;
        match receipt.value {
            Mutation::StopDecision(value) => Ok(CommitReceipt {
                position: receipt.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn finish(
        &self,
        request: RequestId,
        phase: ExecutionPhase,
    ) -> Result<CommitReceipt<ExecutionView>> {
        self.finish_with_resume(request, phase, None).await
    }

    pub async fn finish_external_agent(
        &self,
        request: RequestId,
        resume: ExternalAgentResume,
    ) -> Result<CommitReceipt<ExecutionView>> {
        self.finish_with_resume(request, ExecutionPhase::Succeeded, Some(resume))
            .await
    }

    async fn finish_with_resume(
        &self,
        request: RequestId,
        phase: ExecutionPhase,
        external_agent_resume: Option<ExternalAgentResume>,
    ) -> Result<CommitReceipt<ExecutionView>> {
        execution_receipt(
            self.inner
                .command(
                    request,
                    Command::Finish {
                        scope: self.scope,
                        phase,
                        external_agent_resume,
                    },
                )
                .await?,
        )
    }
}

impl ExecutorCommands {
    pub async fn set_external_agent_input(
        &self,
        request: RequestId,
        session: SessionId,
        input: RequestId,
        scope: Option<ExternalAgentInputScope>,
    ) -> Result<()> {
        self.0
            .command(
                request,
                Command::SetExternalAgentInput {
                    session,
                    epoch: self.0.epoch,
                    input,
                    scope,
                },
            )
            .await?;
        Ok(())
    }

    pub async fn refresh_idle_external_agent_state(
        &self,
        request: RequestId,
        resume: &ExternalAgentResume,
        state: ExternalAgentState,
    ) -> Result<()> {
        self.0
            .command(
                request,
                Command::RefreshIdleExternalAgentState {
                    session: resume.session,
                    round: resume.round,
                    native_id: resume.native_id.clone(),
                    state,
                },
            )
            .await?;
        Ok(())
    }

    pub async fn update_idle_external_agent_cursor(
        &self,
        request: RequestId,
        resume: &ExternalAgentResume,
        change: ExternalAgentCursorChange,
    ) -> Result<()> {
        self.0
            .command(
                request,
                Command::UpdateExternalAgentCursor {
                    session: resume.session,
                    round: resume.round,
                    active: None,
                    native_id: resume.native_id.clone(),
                    change,
                },
            )
            .await?;
        Ok(())
    }
}

impl RoundHandle {
    pub async fn update_external_agent_cursor(
        &self,
        request: RequestId,
        native_id: &str,
        change: ExternalAgentCursorChange,
    ) -> Result<()> {
        self.attempt
            .inner
            .command(
                request,
                Command::UpdateExternalAgentCursor {
                    session: self.session_id(),
                    round: self.id,
                    active: Some(self.attempt.scope),
                    native_id: native_id.to_owned(),
                    change,
                },
            )
            .await?;
        Ok(())
    }

    /// Bind the connected native peer before it can publish message updates.
    pub async fn bind_external_agent_link(
        &self,
        request: RequestId,
        link: ExternalAgentLink,
        pending: ExternalAgentPendingTurn,
    ) -> Result<()> {
        let receipt = self
            .attempt
            .inner
            .command(
                request,
                Command::BindExternalAgentLink {
                    scope: self.attempt.scope,
                    round: self.id,
                    link,
                    pending,
                },
            )
            .await?;
        match receipt.value {
            Mutation::Round(round) if round == self.id => Ok(()),
            _ => Err(unexpected()),
        }
    }

    pub async fn record_external_agent_prompt_delivery(
        &self,
        request: RequestId,
        delivery: ExternalAgentPromptDelivery,
    ) -> Result<()> {
        self.attempt
            .inner
            .command(
                request,
                Command::RecordExternalAgentPromptDelivery {
                    scope: self.attempt.scope,
                    round: self.id,
                    delivery,
                },
            )
            .await?;
        Ok(())
    }

    pub async fn record_external_agent_state(
        &self,
        request: RequestId,
        state: ExternalAgentState,
    ) -> Result<()> {
        self.attempt
            .inner
            .command(
                request,
                Command::RecordExternalAgentState {
                    scope: self.attempt.scope,
                    round: self.id,
                    state,
                },
            )
            .await?;
        Ok(())
    }

    pub fn id(&self) -> RoundId {
        self.id
    }
    pub fn session_id(&self) -> SessionId {
        self.attempt.scope.session
    }
    pub fn execution_id(&self) -> ExecutionId {
        self.attempt.execution_id()
    }
    pub fn generation(&self) -> AttemptGeneration {
        self.attempt.generation()
    }
    /// Atomically seal the summary, finish this compaction round, append its
    /// visible checkpoint and advance the model boundary. Failed, cancelled
    /// or unchanged rounds never advance it. Appended suffix entries survive.
    pub async fn commit_compaction(
        &self,
        request: RequestId,
        summary: ContentId,
        through: EntryId,
        provider_state: Option<serde_json::Value>,
    ) -> Result<CommitReceipt<EntryId>> {
        let receipt = self
            .attempt
            .inner
            .command(
                request,
                Command::CommitCompaction {
                    scope: self.attempt.scope,
                    round: self.id,
                    summary,
                    through,
                    provider_state,
                },
            )
            .await?;
        match receipt.value {
            Mutation::Checkpoint(id) => Ok(CommitReceipt {
                position: receipt.position,
                value: id,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn begin_tool(
        &self,
        request: RequestId,
        tool: ToolStart,
    ) -> Result<CommitReceipt<ToolHandle>> {
        self.begin_tool_kind(request, tool, ToolExecutionKind::Runtime, false)
            .await
    }
    /// Record a provider-reported operation before waiting for its terminal
    /// item. This handle does not enqueue local tool execution or permission.
    pub async fn begin_provider_tool(
        &self,
        request: RequestId,
        tool: ToolStart,
    ) -> Result<CommitReceipt<ToolHandle>> {
        self.begin_tool_kind(request, tool, ToolExecutionKind::ProviderHosted, false)
            .await
    }
    async fn begin_tool_kind(
        &self,
        request: RequestId,
        tool: ToolStart,
        execution_kind: ToolExecutionKind,
        preparing: bool,
    ) -> Result<CommitReceipt<ToolHandle>> {
        let result = self
            .attempt
            .inner
            .command(
                request,
                Command::BeginTool {
                    scope: self.attempt.scope,
                    round: self.id,
                    tool,
                    execution_kind,
                    preparing,
                },
            )
            .await?;
        match result.value {
            Mutation::Tool(id) => Ok(CommitReceipt {
                position: result.position,
                value: ToolHandle {
                    round: self.clone(),
                    id,
                },
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn begin_tool_draft(
        &self,
        request: RequestId,
        call_id: String,
        name: String,
    ) -> Result<CommitReceipt<ToolDraftHandle>> {
        let result = self
            .begin_tool_kind(
                request,
                ToolStart {
                    call_id,
                    name,
                    input: serde_json::Value::Null,
                },
                ToolExecutionKind::Runtime,
                true,
            )
            .await?;
        Ok(CommitReceipt {
            position: result.position,
            value: ToolDraftHandle(result.value),
        })
    }
    pub async fn finish(
        &self,
        request: RequestId,
        provider_state: Option<serde_json::Value>,
        succeeded: bool,
    ) -> Result<CommitReceipt<RoundId>> {
        let result = self
            .attempt
            .inner
            .command(
                request,
                Command::FinishRound {
                    scope: self.attempt.scope,
                    round: self.id,
                    provider_state,
                    succeeded,
                },
            )
            .await?;
        match result.value {
            Mutation::Round(value) => Ok(CommitReceipt {
                position: result.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
}

impl ToolHandle {
    pub fn id(&self) -> ToolId {
        self.id
    }
    /// Owning session and provider round. The round's frozen input is exactly
    /// the context the model held when it emitted this call.
    pub fn round_id(&self) -> RoundId {
        self.round.id
    }
    pub fn session_id(&self) -> SessionId {
        self.round.session_id()
    }

    pub async fn request_interaction(
        &self,
        request: RequestId,
        interaction: InteractionRequest,
    ) -> Result<CommitReceipt<InteractionId>> {
        let result = self
            .round
            .attempt
            .inner
            .command(
                request,
                Command::RequestInteraction {
                    scope: self.round.attempt.scope,
                    tool: self.id,
                    interaction,
                },
            )
            .await?;
        match result.value {
            Mutation::Interaction(value) => Ok(CommitReceipt {
                position: result.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
    pub async fn complete(
        &self,
        request: RequestId,
        result: ToolResult,
    ) -> Result<CommitReceipt<ToolId>> {
        let result = self
            .round
            .attempt
            .inner
            .command(
                request,
                Command::CompleteTool {
                    scope: self.round.attempt.scope,
                    tool: self.id,
                    result,
                    blobs: Vec::new(),
                    activity_reads: Vec::new(),
                },
            )
            .await?;
        match result.value {
            Mutation::Tool(value) => Ok(CommitReceipt {
                position: result.position,
                value,
            }),
            _ => Err(unexpected()),
        }
    }
}

impl KernelReader {
    /// Read session control facts together, with at most 128 pending requests
    /// and active executions. Warm reads share one accounting lease without
    /// SQL; the returned view never pins a transaction or admission permit.
    pub async fn control_snapshot(
        &self,
        session: SessionId,
        limit: usize,
    ) -> Result<ReadView<SessionControlSnapshot>> {
        self.0.backend.control_snapshot(session, limit).await
    }
    /// Read the immutable input facts and committed content boundaries captured
    /// when this provider round began. This does not select a new live window.
    pub async fn prompt(&self, session: SessionId, round: RoundId) -> Result<ReadView<PromptView>> {
        self.0.backend.prompt(session, round).await
    }
    pub async fn summaries(
        &self,
        workspace_id: i64,
        before: Option<SessionSummaryCursor>,
        limit: usize,
    ) -> Result<ReadView<SessionSummaryPage>> {
        self.0.backend.summaries(workspace_id, before, limit).await
    }
    pub async fn summary(&self, session: SessionId) -> Result<ReadView<SessionSummaryView>> {
        self.0.backend.summary(session).await
    }
    pub async fn pending_interactions(
        &self,
        session: SessionId,
        after: Option<PendingInteractionCursor>,
        limit: usize,
    ) -> Result<ReadView<PendingInteractionPage>> {
        self.0
            .backend
            .pending_interactions(session, after, limit)
            .await
    }
    pub async fn entry(&self, session: SessionId, entry: EntryId) -> Result<ReadView<EntryView>> {
        self.0.backend.entry(session, entry).await
    }
    pub async fn active_executions(
        &self,
        session: SessionId,
        after: Option<ActiveExecutionCursor>,
        limit: usize,
    ) -> Result<ReadView<ActiveExecutionPage>> {
        self.0
            .backend
            .active_executions(session, after, limit)
            .await
    }
    pub async fn tool(&self, session: SessionId, tool: ToolId) -> Result<ReadView<ToolView>> {
        self.0.backend.tool(session, tool).await
    }
    pub async fn interaction(
        &self,
        session: SessionId,
        interaction: InteractionId,
    ) -> Result<ReadView<InteractionView>> {
        self.0.backend.interaction(session, interaction).await
    }
    pub async fn round(
        &self,
        session: SessionId,
        round: RoundId,
    ) -> Result<ReadView<ProviderRoundView>> {
        self.0.backend.round(session, round).await
    }
    pub async fn failed_round(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<ReadView<Option<ProviderRoundView>>> {
        self.0
            .backend
            .failed_round(session, execution, generation)
            .await
    }
    pub async fn has_failure_notice(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<bool> {
        self.0
            .backend
            .has_failure_notice(session, execution, generation)
            .await
    }
    /// Subscribe before reading a snapshot. The returned head/replay and live
    /// receiver are installed under one feed lock, closing the read/watch gap.
    pub fn watch(&self, session: SessionId, after: Option<WatchCursor>) -> Result<KernelWatch> {
        self.0.backend.watch(session, after)
    }
    pub async fn metadata(&self, session: SessionId) -> Result<ReadView<SessionMetadata>> {
        self.0.backend.metadata(session).await
    }
    /// Monotonic version of durable session control changes. Coherent control
    /// projections use `control_snapshot`; metadata's optimistic concurrency
    /// version remains independent.
    pub async fn control_version(&self, session: SessionId) -> Result<ReadView<i64>> {
        self.0.backend.control_version(session).await
    }
    pub async fn execution(
        &self,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<ReadView<ExecutionView>> {
        self.0.backend.execution(session, execution).await
    }
    /// Identity of this live kernel, independent of Runtime reload generations.
    pub fn epoch(&self) -> KernelEpoch {
        self.0.epoch
    }
    pub async fn execution_attempt(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<ReadView<ExecutionAttemptView>> {
        self.0
            .backend
            .execution_attempt(session, execution, generation)
            .await
    }
    /// Visible assistant text sources for one execution in newest-first transcript order.
    /// Compaction summaries are available through the prompt window.
    pub async fn execution_text_sources(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: Option<AttemptGeneration>,
    ) -> Result<ReadView<Vec<ContentId>>> {
        self.0
            .backend
            .execution_text_sources(session, execution, generation)
            .await
    }
    pub async fn history(
        &self,
        session: SessionId,
        before: Option<HistoryCursor>,
        limit: usize,
    ) -> Result<ReadView<HistoryPage>> {
        self.0.backend.history(session, before, limit).await
    }
}

fn control_metadata_receipt(
    result: CommitReceipt<Mutation>,
) -> Result<CommitReceipt<SessionMetadata>> {
    match result.value {
        Mutation::Session(value) => Ok(CommitReceipt {
            position: result.position,
            value: *value,
        }),
        _ => Err(unexpected()),
    }
}
