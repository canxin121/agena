/// Conditionally update a queued message in place, preserving its FIFO identity.
#[derive(Debug, Clone)]
pub struct SessionQueuedMessageEditRequest {
    pub request_id: agena_domain::CommandId,
    pub session_id: i64,
    pub execution_id: agena_domain::ExecutionId,
    pub expected_revision: i64,
    pub document: agena_domain::ComposerDocument,
}

#[derive(Debug, Clone)]
/// Request to create a session.
pub struct SessionCreateRequest {
    /// None inherits the parent or configured default; empty opts out.
    pub profile: Option<String>,
    pub title: String,
    pub auto_title: bool,
    pub parent_session_id: Option<i64>,
}

/// Provider/model options for one session execution.
#[derive(Debug, Clone)]
/// Options of a session run.
pub struct SessionRunOptions {
    /// Raw explicit request changes before resolving profile/provider defaults.
    /// Some(empty) inherits without pinning; None is a complete internal selection.
    pub selection_override: Option<agena_domain::ExecutionSelection>,
    pub model: agena_domain::ModelRef,
    pub thinking_mode: Option<String>,
    pub speed_mode: Option<String>,
    pub verbosity: Option<String>,
    /// Model capability used only to construct protocol-specific request flags.
    /// Local tool execution is governed by the session scheduler.
    pub model_supports_parallel_tool_calls: Option<bool>,
    pub thinking: Option<agena_domain::ThinkingRequest>,
    pub request_override: agena_domain::ModelSpeedModeRequestOverride,
    pub system: Option<String>,
    pub temperature: Option<f32>,
    pub max_output_tokens: Option<u32>,
}

impl SessionRunOptions {
    /// Creates `SessionRunOptions` preconfigured to run an external ACP `agent`.
    pub fn for_external_agent(agent: agena_domain::ExternalAgent) -> Self {
        Self {
            selection_override: Some(Default::default()),
            model: agent.run_identity(),
            thinking_mode: None,
            speed_mode: None,
            verbosity: None,
            model_supports_parallel_tool_calls: None,
            thinking: None,
            request_override: Default::default(),
            system: None,
            temperature: None,
            max_output_tokens: None,
        }
    }
}

#[derive(Debug, Clone)]
/// Request to execute a session run.
pub struct SessionExecutionRequest {
    pub session_id: i64,
    pub options: SessionRunOptions,
}

impl SessionExecutionRequest {
    /// Creates a `SessionExecutionRequest` targeting `session_id` with the given `options`.
    pub fn new(session_id: i64, options: SessionRunOptions) -> Self {
        Self {
            session_id,
            options,
        }
    }
}

#[derive(Debug, Clone)]
/// Request to reply to a pending interaction.
pub struct SessionExecutionReplyRequest<T> {
    pub session_id: i64,
    pub options: SessionRunOptions,
    pub reply: T,
}

impl<T> SessionExecutionReplyRequest<T> {
    /// Creates a reply request carrying `reply` for a suspended interactive prompt in `session_id`.
    pub fn new(session_id: i64, options: SessionRunOptions, reply: T) -> Self {
        Self {
            session_id,
            options,
            reply,
        }
    }
}

#[derive(Debug, Clone)]
/// Request to submit a user message to a session.
pub struct SessionUserRunRequest {
    pub run: SessionExecutionRequest,
    pub document: agena_domain::ComposerDocument,
    /// An opaque, stable delivery key supplied by an external scheduler or
    /// connector. It is persisted with the resulting user message so callers
    /// can detect replay after an interrupted acknowledgement.
    pub idempotency_key: Option<String>,
    /// Host-verified sender of the input, when the surface records one.
    pub author: Option<agena_domain::MessageAuthor>,
    /// Platform and external conversation the input arrived from.
    pub origin: Option<agena_domain::MessageOrigin>,
}

#[derive(Debug, Clone)]
/// Request to reply to a pending permission request.
pub struct SessionPermissionReplyRequest {
    pub request: SessionExecutionReplyRequest<agena_domain::PermissionReply>,
    pub operator: Option<String>,
}

impl SessionPermissionReplyRequest {
    /// Creates a permission-reply request targeting a pending permission prompt in `session_id`.
    pub fn new(
        session_id: i64,
        options: SessionRunOptions,
        reply: agena_domain::PermissionReply,
        operator: Option<String>,
    ) -> Self {
        Self {
            request: SessionExecutionReplyRequest::new(session_id, options, reply),
            operator,
        }
    }
}

impl SessionUserRunRequest {
    /// Creates a user-message run request targeting `session_id` with `options` and `document`.
    pub fn new(
        session_id: i64,
        options: SessionRunOptions,
        document: agena_domain::ComposerDocument,
    ) -> Self {
        Self {
            run: SessionExecutionRequest::new(session_id, options),
            document,
            idempotency_key: None,
            author: None,
            origin: None,
        }
    }

    /// Attach the host-verified identity this input arrived with.
    pub fn with_identity(
        mut self,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> Self {
        self.author = author;
        self.origin = origin;
        self
    }

    /// Attaches a non-empty idempotency key to deduplicate retried user-run submissions.
    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.idempotency_key = (!key.trim().is_empty()).then_some(key);
        self
    }
}

/// Input for forking a session's persisted history.
#[derive(Debug, Clone)]
/// Request to fork a session.
pub struct SessionForkRequest {
    pub conversation_mode: Option<agena_domain::ConversationMode>,
    pub session_id: i64,
    pub at_message_id: Option<i64>,
    pub title: Option<String>,
    #[doc(hidden)]
    pub expected_version: Option<i64>,
}

pub use agena_domain::RewindMode;

/// What a `clear` hides. Both modes keep every stored fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionClearMode {
    /// Start over completely: the transcript and the model both see nothing
    /// from before the clear.
    History,
    /// Keep the transcript readable and restart only the model's context.
    Context,
}

impl From<SessionClearMode> for agena_storage::kernel::ClearMode {
    fn from(value: SessionClearMode) -> Self {
        match value {
            SessionClearMode::History => Self::History,
            SessionClearMode::Context => Self::Context,
        }
    }
}

/// Input for rewinding a session before a completed user message.
#[derive(Debug, Clone)]
pub struct SessionRewindRequest {
    pub session_id: i64,
    pub at_message_id: i64,
    pub mode: RewindMode,
    /// When true, also restore the workspace working tree to the automatic file
    /// checkpoint recorded immediately before `at_message_id` ran.
    pub restore_files: bool,
    #[doc(hidden)]
    pub expected_version: Option<i64>,
}
