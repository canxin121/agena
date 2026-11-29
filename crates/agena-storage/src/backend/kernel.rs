//! Infrastructure port. Product composition passes separately scoped
//! `SessionCommands`, `ExecutorCommands` and `KernelReader` to consumers.

use std::sync::Arc;

use agena_domain::{
    ActivityId, ActivityOutputChunk, BlobId, CommandId, ComposerDocument, ContentEpoch, ContentId, ExecutionId,
    KernelEpoch,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use crate::kernel::watch::ChangeFeed;
use crate::kernel::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub session: SessionId,
    pub execution: ExecutionId,
    pub generation: AttemptGeneration,
    pub epoch: KernelEpoch,
}

/// Independent background authority. This lease carries no attempt-control
/// capability and survives completion/cancellation/retry of its launch attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityScope {
    pub id: ActivityId,
    pub session: SessionId,
    pub epoch: KernelEpoch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputScope {
    Attempt(Scope),
    Activity(ActivityScope),
}

impl OutputScope {
    pub fn session(self) -> SessionId {
        match self {
            Self::Attempt(scope) => scope.session,
            Self::Activity(scope) => scope.session,
        }
    }

    pub fn check(self, other: Self) -> Result<()> {
        if let (Self::Attempt(a), Self::Attempt(b)) = (self, other)
            && a.generation != b.generation
        {
            return Err(KernelError::StaleAttempt);
        }
        if self != other {
            return Err(KernelError::Ownership);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantDocumentTarget {
    Round { scope: Scope, round: RoundId },
    Parked(Box<ExternalAgentResume>),
}

impl AssistantDocumentTarget {
    pub fn session(&self) -> SessionId {
        match self {
            Self::Round { scope, .. } => scope.session,
            Self::Parked(resume) => resume.session,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    RecordCompaction {
        scope: Scope,
        policy_key: String,
        outcome: CompactionPolicyOutcome,
    },
    PresentInteraction {
        session: SessionId,
        interaction: InteractionId,
    },
    SetExternalAgentInput {
        session: SessionId,
        epoch: KernelEpoch,
        input: RequestId,
        /// A live scope publishes the input. Clearing removes only this token.
        scope: Option<ExternalAgentInputScope>,
    },
    CreateConfigured {
        workspace_id: i64,
        title: String,
        configuration: SessionConfiguration,
    },
    CreateGlobal {
        title: String,
        configuration: SessionConfiguration,
    },
    /// Create a delegated session with the parent's completed context frozen at this commit.
    CreateSeededAgent {
        parent: SessionId,
        title: String,
        configuration: SessionConfiguration,
    },
    ImportExternalAgent {
        workspace_id: i64,
        agent: agena_domain::ExternalAgent,
        title: String,
        link: ExternalAgentLink,
        #[serde(with = "native_history_turns")]
        turns: Arc<[ExternalAgentHistoryTurn]>,
        state: ExternalAgentState,
        replace_view: Option<SessionId>,
    },
    DetachExternalAgent {
        session: SessionId,
        expected: ExternalAgentLink,
    },
    /// Resolve or create the one local root of this Bot in one transaction.
    EnsureLocalBotSession {
        bot: uuid::Uuid,
        title: String,
    },
    DetachGlobal {
        session: SessionId,
        guard: DetachGlobalGuard,
    },
    Configure {
        session: SessionId,
        change: SessionConfigurationChange,
    },
    RegisterWorkingDirectory {
        session: SessionId,
        metadata_version: MetadataVersion,
        workspace_root: std::path::PathBuf,
        directory: std::path::PathBuf,
        #[serde(default)]
        access: agena_domain::SessionWorkingDirectoryAccess,
    },
    RemoveWorkingDirectory {
        session: SessionId,
        metadata_version: MetadataVersion,
        directory: std::path::PathBuf,
    },
    RecoverChannelAuthority {
        session: SessionId,
        recovery: Box<ChannelAuthorityRecovery>,
    },
    /// Atomically publish an agent outcome and its durable parent handoff.
    FinishAgent {
        session: SessionId,
        agent: SessionAgentConfiguration,
        business_key: String,
        payload: serde_json::Value,
    },
    Fork {
        session: SessionId,
        through: EntryId,
        rewind: bool,
        conversation_mode: Option<agena_domain::ConversationMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        management: Option<ForkGuard>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_agent: Option<ExternalAgentFork>,
    },
    Withdraw {
        session: SessionId,
        message: EntryId,
    },
    /// Hard-truncate this session's own history before a completed user
    /// message. Unlike `Fork` this creates no branch; the retracted facts stop
    /// being members of this session.
    Truncate {
        session: SessionId,
        message: EntryId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_agent: Option<Box<ExternalAgentRewind>>,
    },
    /// Start this conversation over without deleting its history.
    ///
    /// `history` retires every segment, so neither the transcript nor the
    /// model sees the old turns; `context` only advances the prompt window, so
    /// the transcript stays readable while the model starts from nothing. In
    /// both modes the entries, content and segments stay stored.
    Clear {
        session: SessionId,
        mode: ClearMode,
    },
    DeleteSession {
        session: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guard: Option<DeleteGuard>,
    },
    Continue {
        session: SessionId,
        message: EntryId,
    },
    StartControlExecution {
        session: SessionId,
        purpose: ControlExecutionPurpose,
    },
    Notice {
        scope: Scope,
        text: String,
    },
    Deliver {
        session: SessionId,
        business_key: String,
        payload: serde_json::Value,
    },
    DeliverToExecution {
        session: SessionId,
        execution: ExecutionId,
        business_key: String,
        payload: serde_json::Value,
    },
    DeliverAndResume {
        session: SessionId,
        business_key: String,
        payload: serde_json::Value,
        message: Option<EntryId>,
        text: String,
    },
    ResumeDelivery {
        session: SessionId,
        delivery: CommandId,
        message: Option<EntryId>,
        text: String,
    },
    ConsumeDelivery {
        session: SessionId,
        delivery: CommandId,
        message: EntryId,
        text: String,
    },
    CreateSession {
        workspace_id: i64,
        title: String,
    },
    Metadata {
        session: SessionId,
        change: MetadataChange,
    },
    SelectionPatch {
        session: SessionId,
        expected_version: i64,
        changes: Vec<SelectionChange>,
    },
    QueueControl {
        session: SessionId,
        expected_control_version: i64,
        change: QueueChange,
    },
    Selection {
        session: SessionId,
        change: SelectionChange,
    },
    Send {
        session: SessionId,
        document: ComposerDocument,
        blobs: Vec<BlobLease>,
        /// Verified sender and arrival origin. `None` means "recorded before
        /// identity existed"; such entries are never instance-operator input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<agena_domain::MessageAuthor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<agena_domain::MessageOrigin>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        model_context: Vec<String>,
    },
    EditQueued {
        session: SessionId,
        execution: ExecutionId,
        expected_revision: EntryRevision,
        document: ComposerDocument,
        blobs: Vec<BlobLease>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        model_context: Vec<String>,
    },
    Claim {
        session: SessionId,
        execution: ExecutionId,
        epoch: KernelEpoch,
    },
    ClaimNext {
        session: SessionId,
        execution: ExecutionId,
        epoch: KernelEpoch,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_generation: Option<AttemptGeneration>,
    },
    CancelNext {
        session: SessionId,
        execution: ExecutionId,
        expected_generation: AttemptGeneration,
        notice: String,
    },
    Cancel {
        session: SessionId,
        execution: ExecutionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_generation: Option<AttemptGeneration>,
        /// Runtime-owned cancellation callbacks can run even for unclaimed
        /// input. Preserve their process ownership for recovery observation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<KernelEpoch>,
    },
    CancelQueued {
        session: SessionId,
        execution: ExecutionId,
    },
    ClearQueued {
        session: SessionId,
    },
    Retry {
        session: SessionId,
        execution: ExecutionId,
    },
    BeginRound {
        scope: Scope,
        inputs: Vec<EntryId>,
    },
    BeginCurrentRound {
        scope: Scope,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        take_external_agent_resume: bool,
    },
    RecordExternalAgentState {
        scope: Scope,
        round: RoundId,
        state: ExternalAgentState,
    },
    RefreshIdleExternalAgentState {
        session: SessionId,
        round: RoundId,
        native_id: String,
        state: ExternalAgentState,
    },
    UpdateExternalAgentCursor {
        session: SessionId,
        round: RoundId,
        active: Option<Scope>,
        native_id: String,
        change: ExternalAgentCursorChange,
    },
    BeginCompactionRound {
        scope: Scope,
        max_entries: usize,
    },
    CommitCompaction {
        scope: Scope,
        round: RoundId,
        summary: ContentId,
        through: EntryId,
        provider_state: Option<serde_json::Value>,
    },
    FinishRound {
        scope: Scope,
        round: RoundId,
        provider_state: Option<serde_json::Value>,
        succeeded: bool,
    },
    BeginTool {
        scope: Scope,
        round: RoundId,
        tool: ToolStart,
        execution_kind: ToolExecutionKind,
        preparing: bool,
    },
    FinalizeTool {
        scope: Scope,
        tool: ToolId,
        input: serde_json::Value,
    },
    RequestInteraction {
        scope: Scope,
        tool: ToolId,
        interaction: InteractionRequest,
    },
    Reply {
        session: SessionId,
        interaction: InteractionId,
        decision: InteractionDecision,
        remember: Option<RememberPermission>,
    },
    CompleteTool {
        scope: Scope,
        tool: ToolId,
        result: ToolResult,
        blobs: Vec<BlobLease>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        activity_reads: Vec<ActivityOutputRead>,
    },
    Finish {
        scope: Scope,
        phase: ExecutionPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_agent_resume: Option<ExternalAgentResume>,
    },
    PrepareStop {
        scope: Scope,
        conditions: StopConditions,
    },
    BeginActivity {
        scope: Scope,
        tool: ToolId,
        activity: BackgroundActivityStart,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_retention: Option<ActivityOutputRetention>,
    },
    BeginPluginCommandActivity {
        scope: Scope,
        origin: PluginCommandActivityOrigin,
        activity: BackgroundActivityStart,
        retention: ActivityOutputRetention,
    },
    EndActivity {
        scope: ActivityScope,
        outcome: BackgroundActivityOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<BackgroundActivityNotice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_terminal: Option<ActivityOutputTerminal>,
    },
    AppendActivityOutput {
        scope: ActivityScope,
        total: u64,
        chunks: Vec<ActivityOutputChunk>,
    },
    SetActivityOutputSpillPaths {
        scope: ActivityScope,
        paths: Vec<String>,
    },
    AcknowledgeActivityOutput {
        session: SessionId,
        read: ActivityOutputRead,
        expected: ActivityOutputPosition,
    },
    UnlistSettledActivity {
        session: SessionId,
        activity: ActivityId,
    },
    OpenActivityOutput {
        scope: ActivityScope,
        kind: agena_domain::ContentKind,
    },
    OpenText {
        scope: Scope,
        round: RoundId,
        tool: Option<ToolId>,
        reasoning: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        display: bool,
    },
    OpenEvents {
        scope: Scope,
        round: RoundId,
        tool: ToolId,
        kind: EventKind,
    },
    WriteAssistantDocument {
        target: AssistantDocumentTarget,
        update: AssistantDocumentUpdate,
        blobs: Vec<BlobLease>,
    },
    BindExternalAgentLink {
        scope: Scope,
        round: RoundId,
        link: ExternalAgentLink,
        pending: ExternalAgentPendingTurn,
    },
    RecordExternalAgentPromptDelivery {
        scope: Scope,
        round: RoundId,
        delivery: ExternalAgentPromptDelivery,
    },
    SealContent {
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        ending: CaptureEnd,
    },
    PrepareBlob {
        session: SessionId,
        expected_bytes: u64,
    },
    PinBlob {
        session: SessionId,
        blob: BlobId,
        epoch: KernelEpoch,
        preparation: bool,
    },
    PinSnapshotBlob {
        snapshot: HistorySnapshotLease,
        position: SnapshotCursor,
        blob: BlobId,
    },
    WriteBlob {
        lease: BlobLease,
        offset: u64,
        bytes: Vec<u8>,
    },
    ReadyBlob {
        lease: BlobLease,
        sha256: [u8; 32],
    },
    PruneContent {
        session: SessionId,
        content: ContentId,
        before: u64,
    },
}

mod native_history_turns {
    use super::*;

    pub(super) fn serialize<S: serde::Serializer>(
        turns: &[ExternalAgentHistoryTurn],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        turns.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Arc<[ExternalAgentHistoryTurn]>, D::Error> {
        Vec::<ExternalAgentHistoryTurn>::deserialize(deserializer).map(Arc::from)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobLease {
    pub id: BlobId,
    pub session: SessionId,
    pub token: CommandId,
    pub epoch: KernelEpoch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRecord {
    pub id: BlobId,
    pub byte_len: u64,
    pub sha256: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPin {
    pub lease: BlobLease,
    pub record: BlobRecord,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobGc {
    pub retired: u64,
    pub chunks: u64,
    pub blobs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySnapshotLease {
    pub token: CommandId,
    pub session: SessionId,
    pub generation: MembershipGeneration,
    pub epoch: KernelEpoch,
}

pub struct HistorySnapshotOpened {
    pub lease: HistorySnapshotLease,
    pub info: ReadView<HistorySnapshotInfo>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistorySnapshotGc {
    pub roots: usize,
    pub references: usize,
    pub segments: usize,
}

/// Infrastructure-only maintenance. Product callers receive the separately
/// issued session/executor/reader capabilities.
#[derive(Clone)]
pub struct KernelMaintenance(Arc<dyn KernelBackend>);
impl KernelMaintenance {
    pub async fn collect_history_snapshots(&self) -> Result<HistorySnapshotGc> {
        self.0.collect_history_snapshots().await
    }
    pub fn invalidate_read_cache(&self) {
        self.0.invalidate_read_cache();
    }
    pub fn new(backend: Arc<dyn KernelBackend>) -> Self {
        Self(backend)
    }
    pub async fn collect_blobs(&self) -> Result<BlobGc> {
        self.0.collect_blobs().await
    }
    /// Retention is an infrastructure policy. One command establishes the
    /// logical gap and reclaims a bounded batch. Further reclamation uses a new
    /// request identity; retrying one request preserves its original receipt.
    pub async fn prune_content(
        &self,
        request: RequestId,
        session: SessionId,
        content: ContentId,
        before: u64,
    ) -> Result<CommitReceipt<ContentRetention>> {
        let receipt = self
            .0
            .commit(
                request,
                Command::PruneContent {
                    session,
                    content,
                    before,
                },
            )
            .await?;
        match receipt.value {
            Mutation::Retention(value) => Ok(CommitReceipt {
                position: receipt.position,
                value,
            }),
            _ => Err(KernelError::Storage("incompatible retention result".into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Mutation {
    DetachedGlobal(DetachGlobalResult),
    PromptWindowStatus(PromptWindowStatus),
    InteractionView(Box<InteractionView>),
    Configuration(Box<SessionConfiguration>),
    WorkingDirectoryRegistration(agena_domain::SessionWorkingDirectoryRegistration),
    WorkingDirectoryRemoval(agena_domain::SessionWorkingDirectoryRemoval),
    Rewind(Box<RewindResult>),
    Delivery(DeliveryView),
    Session(Box<SessionMetadata>),
    Execution(ExecutionView),
    ClearedQueued(u64),
    StopDecision(StopDecision),
    Round(RoundId),
    ExternalAgentRound {
        round: RoundId,
        previous: Option<ExternalAgentResume>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<ExternalAgentLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending: Option<ExternalAgentPendingTurn>,
        #[serde(default)]
        selection: agena_domain::ExternalAgentSelection,
        #[serde(default, skip_serializing_if = "ExternalAgentState::is_empty")]
        state: Box<ExternalAgentState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continuity: Option<ExternalAgentRoundContinuity>,
    },
    Checkpoint(EntryId),
    Tool(ToolId),
    Activity(ActivityId),
    PluginCommandActivity { anchor: EntryId, id: ActivityId },
    ActivityOutput(ActivityOutputHead),
    ActivityOutputAcknowledged(bool),
    ActivityUnlisted(bool),
    Interaction(InteractionId),
    Decision(InteractionDecision),
    Content(ContentStreamView),
    TextWithDisplay {
        original: ContentStreamView,
        display: ContentStreamView,
    },
    BlobRecord(BlobRecord),
    BlobPin(Box<BlobPin>),
    BlobOffset(u64),
    BlobReady(BlobDescriptor),
    Retention(ContentRetention),
}

pub enum EventInput {
    Mixed(Box<agena_domain::ContentInput>),
    Log {
        channel: agena_domain::CommandOutputStream,
        text: String,
    },
    Document(Box<agena_domain::DocumentMutation>),
    Terminal(Box<agena_domain::TerminalSnapshot>),
    TerminalPatch {
        base: EventCursor,
        screen: Box<agena_domain::TerminalSnapshot>,
        rows_changed: Vec<u16>,
    },
}

#[async_trait]
pub trait KernelBackend: Send + Sync {
    async fn storage_list(&self, query: SessionStorageQuery) -> Result<SessionStorageList>;
    async fn storage_detail(
        &self,
        session: SessionId,
        query: SessionStorageDetailQuery,
    ) -> Result<SessionStorageDetail>;
    async fn storage_operation(&self, session: SessionId) -> Result<Option<StorageOperation>>;
    async fn storage_preview(
        &self,
        session: SessionId,
        selection: StorageSelection,
    ) -> Result<StorageCleanupPreview>;
    async fn storage_confirm(
        &self,
        session: SessionId,
        confirmation: ConfirmStorageCleanup,
    ) -> Result<StorageOperation>;
    async fn storage_reclaim_database(&self) -> Result<DatabaseReclaimResult>;

    async fn prompt_window_status(
        &self,
        session: SessionId,
    ) -> Result<ReadView<PromptWindowStatus>>;

    async fn background_activities(
        &self,
        session: Option<SessionId>,
        after: Option<ActivityId>,
        active_only: bool,
        limit: usize,
    ) -> Result<ReadView<Vec<BackgroundActivityView>>>;
    async fn activity_output_position(
        &self,
        session: SessionId,
        activity: ActivityId,
    ) -> Result<ActivityOutputPosition>;
    async fn activity_output(
        &self,
        session: SessionId,
        activity: ActivityId,
        from: Option<u64>,
    ) -> Result<ReadView<Option<ActivityOutputPage>>>;

    async fn session_activities_by_label(
        &self,
        session: SessionId,
        prefix: &str,
        limit: usize,
    ) -> Result<ReadView<Vec<BackgroundActivityView>>>;

    async fn history_after(
        &self,
        session: SessionId,
        after_entry: Option<EntryId>,
        limit: usize,
    ) -> Result<ReadView<HistoryPage>>;
    async fn find_agent(
        &self,
        parent: SessionId,
        agent_name: &str,
    ) -> Result<ReadView<Option<SessionId>>>;
    async fn agent_catalog(
        &self,
        parent: SessionId,
        limit: usize,
    ) -> Result<ReadView<Vec<AgentCatalogMember>>>;
    async fn active_agent_count(&self, root: SessionId) -> Result<ReadView<u64>>;

    async fn import_archive(
        &self,
        request: RequestId,
        workspace_id: i64,
        path: &std::path::Path,
    ) -> Result<CommitReceipt<SessionMetadata>>;
    async fn import_archive_validated(
        &self,
        _request: RequestId,
        _workspace_id: i64,
        _path: &std::path::Path,
        _validator: crate::kernel::SessionImportValidator,
    ) -> Result<CommitReceipt<SessionMetadata>> {
        Err(KernelError::Invalid(
            "this storage backend does not support validated archive imports".into(),
        ))
    }
    async fn latest_round(&self, session: SessionId)
    -> Result<ReadView<Option<ProviderRoundView>>>;
    /// Most recent completed round that retained provider usage. A later
    /// failed round or timing-only observation can finish without token usage;
    /// it must not hide the context size measured by the previous request.
    async fn latest_usage_round(
        &self,
        session: SessionId,
    ) -> Result<ReadView<Option<ProviderRoundView>>>;
    async fn session_resume_facts(
        &self,
        session: SessionId,
    ) -> Result<ReadView<Option<SessionResumeFacts>>>;
    /// Up to `limit` most recent completed rounds that retained provider usage,
    /// ordered newest-first. Used for consecutive cache-reuse comparison.
    async fn recent_usage_rounds(
        &self,
        session: SessionId,
        limit: usize,
    ) -> Result<ReadView<Vec<ProviderRoundView>>>;
    /// Most recent visible failed round with provider state for an execution
    /// generation. Branches see the round state frozen in their history.
    async fn failed_round(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<ReadView<Option<ProviderRoundView>>>;
    /// Whether this attempt has a valid failure notice in the requested
    /// session's visible history, even when that notice is on another page.
    async fn has_failure_notice(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<bool>;
    async fn configuration(&self, session: SessionId) -> Result<ReadView<SessionConfiguration>>;
    async fn local_bot_session(&self, bot: uuid::Uuid) -> Result<ReadView<Option<SessionId>>>;
    async fn management_ancestry(
        &self,
        session: SessionId,
    ) -> Result<ReadView<Vec<ManagementAncestor>>>;
    async fn query_summaries(&self, query: SummaryQuery) -> Result<ReadView<SessionSummaryPage>>;
    async fn overview_summaries(
        &self,
        workspace: i64,
        recent_limit: usize,
    ) -> Result<ReadView<Vec<SessionSummaryView>>>;
    async fn activity_summary(&self) -> Result<ReadView<SessionActivitySummary>>;
    async fn workspace_statistics(
        &self,
        workspace_ids: &[i64],
    ) -> Result<ReadView<std::collections::BTreeMap<i64, WorkspaceStatistics>>>;
    async fn rounds(
        &self,
        session: SessionId,
        after: Option<RoundId>,
        limit: usize,
    ) -> Result<ReadView<Vec<ProviderRoundView>>>;
    async fn visit_usage_observations(
        &self,
        scope: UsageScope<'_>,
        visit: &mut (dyn FnMut(StoredUsageObservation) + Send),
    ) -> Result<()>;
    fn watch_all(&self, after: Option<WatchCursor>) -> Result<KernelWatch>;
    async fn delivery(&self, session: SessionId, id: CommandId) -> Result<ReadView<DeliveryView>>;
    async fn resumed_delivery(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<ReadView<Option<DeliveryView>>>;
    async fn pending_deliveries(
        &self,
        session: SessionId,
        after: Option<CommandId>,
        limit: usize,
    ) -> Result<ReadView<Vec<DeliveryView>>>;
    async fn notice_wakes_since_user_message(
        &self,
        session: SessionId,
        source: &str,
    ) -> Result<u64>;
    async fn export_jsonl(
        &self,
        lease: HistorySnapshotLease,
        info: &ReadView<HistorySnapshotInfo>,
        target: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<ExportReport>;
    async fn open_history_snapshot(
        &self,
        session: SessionId,
        epoch: KernelEpoch,
    ) -> Result<HistorySnapshotOpened>;
    fn retain_history_snapshot(&self, lease: HistorySnapshotLease) -> Result<()>;
    fn release_history_snapshot(&self, lease: HistorySnapshotLease);
    async fn collect_history_snapshots(&self) -> Result<HistorySnapshotGc>;
    async fn snapshot_page(
        &self,
        lease: HistorySnapshotLease,
        after: Option<SnapshotCursor>,
        limit: usize,
    ) -> Result<ReadView<SnapshotPage>>;
    async fn prompt(&self, session: SessionId, round: RoundId) -> Result<ReadView<PromptView>>;
    /// Read a round's frozen provider input without already holding its
    /// ownership handle. Tool results keep their round identity only, so this
    /// is how a late reader recovers the exact context the model saw.
    async fn prompt_session(&self, round: RoundId) -> Result<ReadView<PromptView>>;
    async fn text_range_at(
        &self,
        session: SessionId,
        boundary: &ContentStreamView,
        after: Option<TextCursor>,
        limit: usize,
    ) -> Result<ReadView<TextRange>>;
    async fn event_page_at(
        &self,
        session: SessionId,
        boundary: &ContentStreamView,
        after: Option<EventCursor>,
        limit: usize,
    ) -> Result<ReadView<EventPage>>;
    async fn event_snapshot_at(
        &self,
        session: SessionId,
        boundary: &ContentStreamView,
    ) -> Result<ReadView<EventSnapshot>>;
    async fn summaries(
        &self,
        workspace_id: i64,
        before: Option<SessionSummaryCursor>,
        limit: usize,
    ) -> Result<ReadView<SessionSummaryPage>>;
    async fn summary(&self, session: SessionId) -> Result<ReadView<SessionSummaryView>>;
    async fn control_snapshot(
        &self,
        session: SessionId,
        limit: usize,
    ) -> Result<ReadView<SessionControlSnapshot>>;
    async fn pending_interactions(
        &self,
        session: SessionId,
        after: Option<PendingInteractionCursor>,
        limit: usize,
    ) -> Result<ReadView<PendingInteractionPage>>;
    async fn entry(&self, session: SessionId, entry: EntryId) -> Result<ReadView<EntryView>>;
    async fn owned_tool_entries(
        &self,
        session: SessionId,
        after: Option<OwnedToolCursor>,
        limit: usize,
    ) -> Result<ReadView<OwnedToolPage>>;
    async fn active_executions(
        &self,
        session: SessionId,
        after: Option<ActiveExecutionCursor>,
        limit: usize,
    ) -> Result<ReadView<ActiveExecutionPage>>;
    fn invalidate_read_cache(&self);
    fn admit_blob_upload(&self) -> Result<tokio::sync::OwnedSemaphorePermit>;
    fn retain_blob(&self, lease: BlobLease) -> Result<()>;
    fn release_blob(&self, lease: BlobLease);
    async fn collect_blobs(&self) -> Result<BlobGc>;
    async fn blob_range(
        &self,
        lease: BlobLease,
        offset: u64,
        limit: usize,
    ) -> Result<ReadView<BlobRange>>;
    async fn entry_blobs(
        &self,
        session: SessionId,
        entry: EntryId,
    ) -> Result<ReadView<Vec<BlobDescriptor>>>;
    async fn append_event(
        &self,
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        timestamp_ms: Option<i64>,
        input: EventInput,
    ) -> Result<EventCursor>;
    /// Memory-only admission for OS pipe/PTY readers. Busy admits nothing;
    /// success returns the canonical accepted cursor immediately.
    fn try_append_event(
        &self,
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        timestamp_ms: Option<i64>,
        input: EventInput,
    ) -> Result<EventCursor>;
    /// Record input deliberately discarded by a pipe/PTY producer. This is a
    /// short memory operation, never a persistence wait. Report each discarded
    /// packet once, including non-text packets whose byte count is zero.
    fn record_capture_loss(
        &self,
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        bytes: u64,
        diagnostic: &str,
    ) -> Result<()>;
    async fn capture_losses(
        &self,
        session: SessionId,
        content: ContentId,
        after: Option<CaptureLossCursor>,
        limit: usize,
    ) -> Result<ReadView<CaptureLossPage>>;
    async fn event_page(
        &self,
        session: SessionId,
        content: ContentId,
        after: Option<EventCursor>,
        limit: usize,
    ) -> Result<ReadView<EventPage>>;
    async fn event_snapshot(
        &self,
        session: SessionId,
        content: ContentId,
    ) -> Result<ReadView<EventSnapshot>>;
    fn retain_output(&self, scope: OutputScope, stream: &ContentStreamView) -> Result<()>;
    fn release_output(&self, scope: OutputScope, content: ContentId);
    async fn append_text(
        &self,
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        text: &str,
    ) -> Result<TextCursor>;
    fn try_append_text(
        &self,
        scope: OutputScope,
        content: ContentId,
        epoch: ContentEpoch,
        text: &str,
    ) -> Result<TextCursor>;
    async fn text_range(
        &self,
        session: SessionId,
        content: ContentId,
        after: Option<TextCursor>,
        limit: usize,
    ) -> Result<ReadView<TextRange>>;
    async fn watch_content(&self, session: SessionId, content: ContentId) -> Result<ContentWatch>;
    async fn activity(
        &self,
        session: SessionId,
        activity: ActivityId,
        listed_only: bool,
    ) -> Result<ReadView<BackgroundActivityView>>;
    async fn active_activities(
        &self,
        session: SessionId,
        after: Option<ActiveActivityCursor>,
        limit: usize,
    ) -> Result<ReadView<ActiveActivityPage>>;
    async fn tool(&self, session: SessionId, tool: ToolId) -> Result<ReadView<ToolView>>;
    async fn interaction(
        &self,
        session: SessionId,
        interaction: InteractionId,
    ) -> Result<ReadView<InteractionView>>;
    async fn round(
        &self,
        session: SessionId,
        round: RoundId,
    ) -> Result<ReadView<ProviderRoundView>>;
    async fn external_agent_fork_points(
        &self,
        session: SessionId,
        link: &ExternalAgentLink,
        message: Option<EntryId>,
    ) -> Result<Vec<(ExternalAgentForkCursor, String)>>;
    fn watch(&self, session: SessionId, after: Option<WatchCursor>) -> Result<KernelWatch>;
    async fn shutdown(&self) -> Result<()>;
    async fn commit(&self, request: RequestId, command: Command)
    -> Result<CommitReceipt<Mutation>>;
    async fn metadata(&self, session: SessionId) -> Result<ReadView<SessionMetadata>>;
    async fn control_version(&self, session: SessionId) -> Result<ReadView<i64>>;
    async fn execution(
        &self,
        session: SessionId,
        execution: ExecutionId,
    ) -> Result<ReadView<ExecutionView>>;
    async fn execution_attempt(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<ReadView<ExecutionAttemptView>>;
    async fn execution_text_sources(
        &self,
        session: SessionId,
        execution: ExecutionId,
        generation: Option<AttemptGeneration>,
    ) -> Result<ReadView<Vec<ContentId>>>;
    async fn transcript_page(
        &self,
        session: SessionId,
        position: TranscriptPosition,
        limit: usize,
    ) -> Result<ReadView<TranscriptPage>>;
    async fn history_window(
        &self,
        session: SessionId,
        before: Option<HistoryCursor>,
        message_ids: &[i64],
        limit: usize,
    ) -> Result<ReadView<HistoryPage>>;
    async fn history_by_ids(
        &self,
        session: SessionId,
        ids: &[i64],
    ) -> Result<ReadView<HistoryPage>>;
    async fn message_history(
        &self,
        session: SessionId,
        before: Option<HistoryCursor>,
        message_limit: usize,
        entry_limit: usize,
    ) -> Result<ReadView<MessageHistoryPage>>;
    async fn history(
        &self,
        session: SessionId,
        before: Option<HistoryCursor>,
        limit: usize,
    ) -> Result<ReadView<HistoryPage>>;
}

#[derive(Clone)]
pub struct KernelPorts {
    pub sessions: SessionCommands,
    pub executor: ExecutorCommands,
    pub reader: KernelReader,
}

impl KernelPorts {
    pub fn storage(&self) -> SessionStorage {
        SessionStorage(self.reader.0.backend.clone())
    }

    /// Infrastructure lifecycle boundary: drain accepted commands and close
    /// connections. Business handles expose no storage flush/shutdown API.
    pub async fn shutdown(self) -> Result<()> {
        self.reader.0.backend.shutdown().await
    }
}

pub fn session_kernel(backend: Arc<dyn KernelBackend>, epoch: KernelEpoch) -> KernelPorts {
    let inner = Arc::new(crate::kernel::KernelInner { backend, epoch });
    KernelPorts {
        sessions: SessionCommands(inner.clone()),
        executor: ExecutorCommands(inner.clone()),
        reader: KernelReader(inner),
    }
}
