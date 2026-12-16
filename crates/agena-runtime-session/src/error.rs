use agena_provider::ProviderErrorKind;
use thiserror::Error;

/// SQLite busy errors are transient database-lock conflicts: another process
/// holds the write lock. They should be retried rather than reported as a
/// terminal internal error.
pub(crate) fn is_database_busy(error: &sea_orm::DbErr) -> bool {
    agena_storage_sqlite::is_sqlite_busy(error)
        || agena_storage_sqlite::is_write_admission_busy(error)
}

pub(crate) struct ToolAvailability<'a> {
    pub reason: &'a str,
    pub suggestions: &'a [String],
    pub retryable: bool,
    code: &'static str,
    kind: agena_plugin_host::sdk::PluginErrorKind,
}

impl<'a> ToolAvailability<'a> {
    fn capability(value: &'a agena_domain::CapabilityUnavailableResult) -> Self {
        Self {
            code: "tool.capability_unavailable",
            kind: agena_plugin_host::sdk::PluginErrorKind::CapabilityUnavailable,
            reason: &value.reason,
            suggestions: &[],
            retryable: value.retryable,
        }
    }

    fn tool(value: &'a agena_domain::ToolUnavailableResult) -> Self {
        Self {
            code: "tool.unavailable",
            kind: agena_plugin_host::sdk::PluginErrorKind::ToolUnavailable,
            reason: &value.reason,
            suggestions: &value.suggestions,
            retryable: value.retryable,
        }
    }
}

impl AppError {
    pub(crate) fn tool_availability(&self) -> Option<ToolAvailability<'_>> {
        match self {
            Self::CapabilityUnavailable(value) => Some(ToolAvailability::capability(value)),
            Self::ToolUnavailable(value) => Some(ToolAvailability::tool(value)),
            Self::Tool(error) => match error.as_ref() {
                crate::tool::ToolError::CapabilityUnavailable(value) => {
                    Some(ToolAvailability::capability(value))
                }
                crate::tool::ToolError::ToolUnavailable(value) => {
                    Some(ToolAvailability::tool(value))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

pub(crate) fn tool_model_failure(
    failure: &agena_failure::Failure,
    effect_completed: bool,
    availability: Option<ToolAvailability<'_>>,
) -> serde_json::Value {
    use agena_failure::{FailureImpact, RetryDirective as Retry};
    use serde_json::{Value, json};

    let retry = if effect_completed {
        Retry::Never
    } else {
        failure.retry
    };
    let effect_state = if effect_completed {
        "completed"
    } else {
        match failure.impact {
            FailureImpact::RequestRejected => "not_started",
            FailureImpact::PartialSuccess => "partially_completed",
            FailureImpact::OperationPaused => "paused",
            _ => "unknown",
        }
    };
    let retryable = !effect_completed
        && availability.as_ref().map_or_else(
            || {
                matches!(
                    retry,
                    Retry::CorrectInput
                        | Retry::AfterUserAction
                        | Retry::AfterRefresh
                        | Retry::ImmediateOnce
                        | Retry::Backoff
                )
            },
            |unavailable| unavailable.retryable,
        );
    let next_step = if effect_completed {
        "Inspect the recorded outcome before taking another action."
    } else {
        match retry {
            Retry::CorrectInput => {
                "Correct the arguments using the tool contract and any field hints, then retry."
            }
            Retry::AfterUserAction => "Wait for the required user action before retrying.",
            Retry::AfterRefresh => {
                "Refresh the affected configuration or capability before retrying."
            }
            Retry::ImmediateOnce => "Retry once.",
            Retry::Backoff => "Wait before retrying.",
            Retry::UseAlternative => "Choose an available alternative.",
            Retry::Never | Retry::Unknown => {
                "Check the reported outcome before considering another action."
            }
        }
    };
    // Keep the typed failure contract for consumers of model tool results.
    // The public problem is already available through the transcript.
    let mut model = json!({
        "id": failure.id, "code": failure.code, "category": failure.category,
        "responsibility": failure.responsibility, "impact": failure.impact,
        "retry": retry, "retryable": retryable, "effect_state": effect_state,
        "recovery": failure.recovery, "next_step": next_step, "user": failure.user,
    });
    if let Some(feedback) = &failure.model {
        let mut feedback_value = json!(feedback);
        if let Some(text) = feedback
            .text()
            .filter(|text| *text != failure.user.fallback)
        {
            feedback_value["text"] = Value::String(text.to_owned());
        }
        model["model"] = feedback_value;
    }
    if let Some(unavailable) = availability {
        let suggestions = unavailable
            .suggestions
            .iter()
            .take(8)
            .filter_map(|suggestion| {
                let text = agena_failure::diagnostic::user_message_default(suggestion);
                (!text.is_empty()).then_some(text)
            })
            .collect::<Vec<_>>();
        if !suggestions.is_empty() {
            model["suggestions"] = json!(suggestions);
        }
    }
    model
}

pub(crate) fn replay_tool_failure(
    stored: &serde_json::Value,
    phase: agena_storage::kernel::ToolPhase,
) -> Option<serde_json::Value> {
    use serde::Deserialize as _;
    if let Some(failure) = stored
        .get("model_failure")
        .filter(|failure| failure.is_object())
    {
        return Some(failure.clone());
    }
    let failure = stored
        .get("failure")
        .and_then(|value| agena_failure::Failure::deserialize(value).ok())
        .or_else(|| {
            agena_failure::UserProblem::deserialize(stored.get("error")?)
                .ok()
                .map(Into::into)
        });
    let effect_completed = stored.get("capture_error").is_some();
    failure
        .map(|failure| tool_model_failure(&failure, effect_completed, None))
        .or_else(|| {
            use agena_storage::kernel::ToolPhase;
            matches!(
                phase,
                ToolPhase::Failed | ToolPhase::Cancelled | ToolPhase::Interrupted
            )
            .then(|| {
                serde_json::json!({
                    "code": "tool.outcome_unavailable", "effect_state":"unknown", "retryable":false,
                    "next_step": "Check the tool outcome before retrying.",
                })
            })
        })
}

#[derive(Debug, Error)]
/// Top-level application error of the session runtime.
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error(transparent)]
    ConfigErr(Box<agena_runtime_config::ConfigError>),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("{}", .0.user.fallback)]
    ProviderRoundFailed(Box<agena_failure::Failure>),
    #[error("the provider refused or filtered the response")]
    ProviderRefused,
    #[error("database error: {0}")]
    Database(#[from] sea_orm::DbErr),
    #[error("database capacity is temporarily unavailable")]
    PersistenceBusy,
    #[error("database mutation conflict: {0}")]
    PersistenceConflict(String),
    #[error("serde json error: {0}")]
    SerdeJson(#[from] serde_json::Error),
    #[error("http client error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    StorageConfig(#[from] agena_storage::StorageConfigError),
    #[error("{provider} provider error: {message} (kind={kind:?}, retryable={retryable})")]
    ProviderClassified {
        provider: String,
        message: String,
        kind: ProviderErrorKind,
        retryable: bool,
    },
    #[error(
        "{provider} api request failed with status {status}: {body} (kind={kind:?}, retryable={retryable})"
    )]
    HttpStatus {
        provider: String,
        status: reqwest::StatusCode,
        body: String,
        kind: ProviderErrorKind,
        retryable: bool,
    },
    #[error(
        "session {session_id} version conflict: expected {expected}, current {current} \
         (a concurrent writer raced ahead — reload and retry)"
    )]
    Conflict {
        session_id: i64,
        expected: i64,
        current: i64,
    },
    #[error("execution cancelled")]
    Cancelled,
    #[error(
        "The external agent could not resume the linked conversation. Check the agent and retry this message."
    )]
    ExternalAgentResumeUnavailable,
    #[error(
        "The external agent may already have received this message. Reopen its native history to check, or send a new message to continue the same conversation."
    )]
    ExternalAgentPromptUncertain,
    #[error(
        "The external agent already accepted this message. Reopen its native history to see any saved output, or send a new message to continue the same conversation."
    )]
    ExternalAgentPromptAlreadyAccepted,
    #[error("{agent} sent no ACP prompt progress for {seconds} seconds")]
    ExternalAgentPromptInactive { agent: String, seconds: u64 },
    #[error("operation blocked by permission policy: {}", .0.reason)]
    PolicyDenied(Box<agena_domain::PolicyDeniedResult>),
    #[error("permission request declined by user")]
    UserDeclined(Box<agena_domain::UserDeclinedResult>),
    #[error("required execution capability is unavailable: {}", .0.reason)]
    CapabilityUnavailable(Box<agena_domain::CapabilityUnavailableResult>),
    #[error("tool is unavailable: {}", .0.reason)]
    ToolUnavailable(Box<agena_domain::ToolUnavailableResult>),
    #[error("tool execution error: {0}")]
    Tool(Box<crate::tool::ToolError>),
    #[error("automatic approval classification failed: {0}")]
    AutoApproveClassifyFailed(agena_permission::ClassifyFailure),
    #[error("agent usage budget exceeded: {0}")]
    AgentBudgetExceeded(String),
    #[error("session {0} already has an active execution")]
    ExecutionAlreadyActive(i64),
    #[error("session {0} mutation queue is full or did not become available before its deadline")]
    SessionMutationBusy(i64),
    #[error(
        "nested session mutation is forbidden: task holds session {held_session_id} and requested session {requested_session_id}"
    )]
    NestedSessionMutation {
        held_session_id: i64,
        requested_session_id: i64,
    },
    #[error("model returned an empty response")]
    EmptyResponse,
    #[error("model-turn budget exhausted (max_turns={max_turns}); the run stopped")]
    ModelTurnBudgetExhausted { max_turns: usize },
    #[error(
        "session {session_id} prompt is estimated at {estimated_tokens} tokens, above the model input limit of {limit_tokens}; compaction did not produce a usable window"
    )]
    PromptBudgetExceeded {
        session_id: i64,
        estimated_tokens: u64,
        limit_tokens: u64,
    },
    #[error("session {0} has no active execution")]
    NoActiveExecution(i64),
    #[error("{0}")]
    BotNotFound(String),
    #[error("{0}")]
    NotFound(String),
    /// Controlled registry reasons are safe to show directly; never raw DB diagnostics.
    #[error("{0}")]
    BotConflict(&'static str),
    #[error(
        "This local Bot conversation is preserved history. Continue in local session {canonical_session_id}."
    )]
    BotLocalHistory { canonical_session_id: i64 },
    #[error("{request_kind} request is no longer pending in this session: {request_id}")]
    InteractiveRequestNotPending {
        request_kind: String,
        request_id: String,
    },
    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    /// Constructs `AppError::Config` from an error's formatted source chain.
    pub fn config_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::Config(agena_failure::diagnostic::format_error_chain(error))
    }

    /// Constructs `AppError::Internal` from an error's formatted source chain.
    pub fn internal_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::Internal(agena_failure::diagnostic::format_error_chain(error))
    }

    /// Safe, audience-neutral summary for durable user activity. The original
    /// `Display` remains diagnostic and must not be persisted or rendered.
    pub fn public_message(&self) -> &'static str {
        match self {
            Self::Config(_) | Self::ConfigErr(_) => {
                "The runtime configuration is invalid. Review the settings."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::ContextOverflow,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::ContextOverflow,
                ..
            }
            | Self::PromptBudgetExceeded { .. } => {
                "The conversation is too large for the selected model. Compact the conversation or choose a model with a larger context window."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::Authentication,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Authentication,
                ..
            } => "Provider authentication failed. Sign in again or review the provider settings.",
            Self::HttpStatus {
                status: reqwest::StatusCode::PAYLOAD_TOO_LARGE,
                ..
            } => {
                "The request exceeds the provider's payload size limit. Remove or reduce large attachments, or shorten the request."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::RateLimited,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::RateLimited,
                ..
            } => "The provider is rate-limiting requests. Try again shortly.",
            Self::ProviderClassified {
                kind: ProviderErrorKind::QuotaExceeded,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::QuotaExceeded,
                ..
            } => {
                "The provider quota has been reached. Review the provider plan or choose another provider."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::Timeout,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Timeout,
                ..
            } => {
                "The provider timed out before completing the response. Check the connection and try again."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::Connection,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Connection,
                ..
            } => {
                "Could not connect to the provider. Check the endpoint URL and network connection."
            }
            Self::Http(error) => {
                agena_runtime_provider::provider::utils::classify_reqwest_error(error).summary
            }
            Self::ProviderClassified {
                kind:
                    ProviderErrorKind::MalformedResponse | ProviderErrorKind::ToolProtocolViolation,
                ..
            }
            | Self::HttpStatus {
                kind:
                    ProviderErrorKind::MalformedResponse | ProviderErrorKind::ToolProtocolViolation,
                ..
            } => {
                "The provider returned an invalid or unexpected response. Try again or choose another model."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::InvalidRequest,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::InvalidRequest,
                ..
            } => {
                "The provider rejected the request. Review the model settings or choose another model."
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::Misconfiguration,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Misconfiguration,
                ..
            } => "The provider is not configured correctly. Review the provider settings.",
            Self::HttpStatus { status, .. }
                if *status == reqwest::StatusCode::UNAUTHORIZED
                    || *status == reqwest::StatusCode::FORBIDDEN =>
            {
                "Provider authentication failed. Review the provider settings."
            }
            Self::HttpStatus { status, .. }
                if *status == reqwest::StatusCode::TOO_MANY_REQUESTS =>
            {
                "The provider is rate-limiting requests. Try again shortly."
            }
            Self::Provider(_)
            | Self::ProviderRoundFailed(_)
            | Self::ProviderClassified { .. }
            | Self::HttpStatus { .. } => {
                "The provider could not complete the response. Try again or choose another model."
            }
            Self::ProviderRefused => "The provider refused or filtered the response.",
            Self::Conflict { .. } | Self::PersistenceConflict(_) => {
                "The session changed while the request was running. Refresh and try again."
            }
            Self::Cancelled => "Response cancelled.",
            Self::ExternalAgentResumeUnavailable => {
                "The external agent could not resume the linked conversation. Check the agent and retry this message."
            }
            Self::ExternalAgentPromptUncertain => {
                "The external agent may already have received this message. Reopen its native history to check, or send a new message to continue the same conversation."
            }
            Self::ExternalAgentPromptAlreadyAccepted => {
                "The external agent already accepted this message. Reopen its native history to see any saved output, or send a new message to continue the same conversation."
            }
            Self::ExternalAgentPromptInactive { .. } => {
                "The external agent stopped sending updates. Reopen the native conversation to check its latest state."
            }
            Self::AutoApproveClassifyFailed(_) => {
                "Automatic approval could not classify this request. Choose an option below."
            }
            Self::AgentBudgetExceeded(_) => {
                "The agent reached its usage limit before it could finish."
            }
            Self::ExecutionAlreadyActive(_) => "This session is already running a response.",
            Self::SessionMutationBusy(_) => {
                "This session is busy applying another change. Try again shortly."
            }
            Self::EmptyResponse => {
                "The model returned an empty response. It may be temporarily unavailable or misconfigured; try again or choose another model."
            }
            Self::ModelTurnBudgetExhausted { .. } => {
                "The run reached the configured model-turn cap and stopped. Continue the same session: a root session can send a new message, and a delegated agent should be continued with `agent.followup` instead of spawning a new agent. Raise the cap via `session.max_turns` in the config (`0` means unlimited)."
            }
            Self::NoActiveExecution(_) => "This session has no active response.",
            Self::BotNotFound(_) => "No active Bot; select a Bot or create one.",
            Self::NotFound(_) => "The requested resource was not found.",
            Self::BotConflict(reason) => reason,
            Self::BotLocalHistory { .. } => {
                "This local Bot conversation is preserved history. Open the Bot's current local conversation to continue."
            }
            Self::InteractiveRequestNotPending { .. } => {
                "This request is no longer pending. Refresh to see its current status."
            }
            Self::PersistenceBusy => "The database is busy. Try again in a moment.",
            Self::Database(error) if is_database_busy(error) => {
                "The database is busy. Try again in a moment."
            }
            Self::CapabilityUnavailable(_) => "The required execution capability is unavailable.",
            Self::ToolUnavailable(_) => "The requested tool is unavailable.",
            Self::PolicyDenied(_) => "The operation was blocked by permission policy.",
            Self::UserDeclined(_) => "The user declined the permission request.",
            Self::Tool(_)
            | Self::Database(_)
            | Self::SerdeJson(_)
            | Self::Io(_)
            | Self::StorageConfig(_)
            | Self::NestedSessionMutation { .. }
            | Self::Internal(_) => "The operation failed. Review the logs for details.",
        }
    }

    /// Project an internal execution error into the safe command boundary.
    /// The caller must log `self` together with the returned id; diagnostic
    /// source data intentionally does not become part of this value. Root
    /// causes are extracted and scrubbed for the user channel so a real,
    /// human-readable message survives instead of a generic fallback.
    pub fn failure(&self) -> agena_failure::Failure {
        use agena_failure::{
            Failure, FailureCategory as Category, FailureCode, FailureImpact,
            FailureResponsibility as Responsibility, RecoveryDirective as Recovery,
            RetryDirective as Retry,
        };

        if let Self::ProviderRoundFailed(failure) = self {
            return (**failure).clone();
        }
        // These are expected access/availability outcomes, not internal faults.
        // Preserve SDK failures already rebuilt at the trusted executor boundary.
        if let Self::Tool(error) = self
            && let crate::tool::ToolError::Plugin(problem) = error.as_ref()
        {
            return problem.public.clone();
        }
        if let Some(unavailable) = self.tool_availability() {
            let code = unavailable.code;
            let mut failure =
                *agena_plugin_host::sdk::PluginError::from_kind(unavailable.kind, "").failure;
            failure.code = FailureCode::new(code);
            if unavailable.retryable {
                failure.retry = Retry::AfterRefresh;
            } else {
                failure.retry = Retry::UseAlternative;
            }
            failure.user = agena_failure::UserPresentation::validated(code, unavailable.reason);
            return failure.with_model_feedback(
                agena_failure::ModelFeedback::tool_unavailable().with_text(unavailable.reason),
            );
        }
        let access_failure = match self {
            Self::PolicyDenied(denial) => Some((
                "permission.denied",
                Responsibility::Policy,
                Retry::Never,
                Recovery::None,
                "The operation was blocked by permission policy.",
                agena_failure::ModelFeedback::permission_denied(),
                Some(denial.reason.as_str()),
            )),
            Self::UserDeclined(decline) => Some((
                "permission.user_declined",
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::None,
                "The user declined the permission request.",
                agena_failure::ModelFeedback::user_declined(),
                decline.reason.as_deref(),
            )),
            _ => None,
        };
        if let Some((code, responsibility, retry, recovery, fallback, feedback, reason)) =
            access_failure
        {
            let presentation = match reason.filter(|reason| !reason.trim().is_empty()) {
                Some(reason) => {
                    agena_failure::UserPresentation::validated(code, format!("{fallback} {reason}"))
                }
                None => agena_failure::UserPresentation::new(code, fallback),
            };
            return Failure::new(
                FailureCode::new(code),
                Category::PermissionDenied,
                responsibility,
                retry,
                recovery,
                FailureImpact::RequestRejected,
                presentation,
            )
            .with_model_feedback(feedback);
        }

        let (code, category, responsibility, retry, recovery) = match self {
            Self::Config(_) | Self::ConfigErr(_) => (
                "configuration.invalid",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::CorrectInput,
                Recovery::OpenSettings,
            ),
            Self::Tool(error)
                if matches!(
                    error.as_ref(),
                    crate::tool::ToolError::InvalidInput { .. }
                        | crate::tool::ToolError::InvalidPatch(_)
                        | crate::tool::ToolError::InvalidGlobPattern(_)
                        | crate::tool::ToolError::InvalidRegexPattern(_)
                ) =>
            {
                (
                    "tool.invalid_input",
                    Category::InvalidInput,
                    Responsibility::Caller,
                    Retry::CorrectInput,
                    Recovery::None,
                )
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::ContextOverflow,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::ContextOverflow,
                ..
            } => (
                "provider.context_overflow",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::Authentication,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Authentication,
                ..
            } => (
                "provider.authentication_required",
                Category::AuthenticationRequired,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::Reauthenticate,
            ),
            Self::HttpStatus {
                status: reqwest::StatusCode::PAYLOAD_TOO_LARGE,
                ..
            } => (
                "provider.request_too_large",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::CorrectInput,
                Recovery::None,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::RateLimited,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::RateLimited,
                ..
            } => (
                "provider.rate_limited",
                Category::RateLimited,
                Responsibility::Dependency,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::QuotaExceeded,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::QuotaExceeded,
                ..
            } => (
                "provider.quota_exceeded",
                Category::QuotaExceeded,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::Timeout,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Timeout,
                ..
            } => (
                "provider.connection_failed",
                Category::Timeout,
                Responsibility::Dependency,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::Connection,
                retryable,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Connection,
                retryable,
                ..
            } => (
                "provider.connection_failed",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                if *retryable {
                    Retry::Backoff
                } else {
                    Retry::AfterUserAction
                },
                if *retryable {
                    Recovery::Retry
                } else {
                    Recovery::OpenSettings
                },
            ),
            Self::Http(error) => {
                let classified =
                    agena_runtime_provider::provider::utils::classify_reqwest_error(error);
                match classified.kind {
                    ProviderErrorKind::Timeout => (
                        "provider.connection_failed",
                        Category::Timeout,
                        Responsibility::Dependency,
                        Retry::Backoff,
                        Recovery::Retry,
                    ),
                    ProviderErrorKind::Connection => (
                        "provider.connection_failed",
                        Category::DependencyUnavailable,
                        Responsibility::Dependency,
                        if classified.retryable {
                            Retry::Backoff
                        } else {
                            Retry::AfterUserAction
                        },
                        if classified.retryable {
                            Recovery::Retry
                        } else {
                            Recovery::OpenSettings
                        },
                    ),
                    ProviderErrorKind::Misconfiguration => (
                        "provider.misconfigured",
                        Category::InvalidInput,
                        Responsibility::Caller,
                        Retry::CorrectInput,
                        Recovery::OpenSettings,
                    ),
                    ProviderErrorKind::MalformedResponse => (
                        "provider.invalid_response",
                        Category::ProtocolFailure,
                        Responsibility::Dependency,
                        if classified.retryable {
                            Retry::Backoff
                        } else {
                            Retry::AfterUserAction
                        },
                        Recovery::Retry,
                    ),
                    _ => (
                        "provider.request_failed",
                        Category::DependencyUnavailable,
                        Responsibility::Dependency,
                        Retry::Backoff,
                        Recovery::ChooseAlternative,
                    ),
                }
            }
            Self::ProviderClassified {
                kind: ProviderErrorKind::ToolProtocolViolation,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::ToolProtocolViolation,
                ..
            } => (
                "provider.invalid_response",
                Category::ProtocolFailure,
                Responsibility::Dependency,
                Retry::Never,
                Recovery::ChooseAlternative,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::MalformedResponse,
                retryable,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::MalformedResponse,
                retryable,
                ..
            } => (
                "provider.invalid_response",
                Category::ProtocolFailure,
                Responsibility::Dependency,
                if *retryable {
                    Retry::Backoff
                } else {
                    Retry::AfterUserAction
                },
                if *retryable {
                    Recovery::Retry
                } else {
                    Recovery::ChooseAlternative
                },
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::InvalidRequest,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::InvalidRequest,
                ..
            } => (
                "provider.invalid_request",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::ProviderClassified {
                kind: ProviderErrorKind::Misconfiguration,
                ..
            }
            | Self::HttpStatus {
                kind: ProviderErrorKind::Misconfiguration,
                ..
            } => (
                "provider.misconfigured",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::CorrectInput,
                Recovery::OpenSettings,
            ),
            Self::HttpStatus { status, .. }
                if *status == reqwest::StatusCode::UNAUTHORIZED
                    || *status == reqwest::StatusCode::FORBIDDEN =>
            {
                (
                    "provider.authentication_required",
                    Category::AuthenticationRequired,
                    Responsibility::Caller,
                    Retry::AfterUserAction,
                    Recovery::Reauthenticate,
                )
            }
            Self::HttpStatus { status, .. }
                if *status == reqwest::StatusCode::TOO_MANY_REQUESTS =>
            {
                (
                    "provider.rate_limited",
                    Category::RateLimited,
                    Responsibility::Dependency,
                    Retry::Backoff,
                    Recovery::Retry,
                )
            }
            Self::ProviderClassified {
                retryable: false, ..
            }
            | Self::HttpStatus {
                retryable: false, ..
            } => (
                "provider.request_failed",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::Provider(_)
            | Self::ProviderRoundFailed(_)
            | Self::ProviderClassified { .. }
            | Self::HttpStatus { .. } => (
                "provider.request_failed",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::Backoff,
                Recovery::ChooseAlternative,
            ),
            Self::ProviderRefused => (
                "provider.refused",
                Category::PermissionDenied,
                Responsibility::Policy,
                Retry::Never,
                Recovery::None,
            ),
            Self::InteractiveRequestNotPending { .. } => (
                "interaction.request_not_pending",
                Category::Conflict,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::SessionMutationBusy(_) => (
                "session.busy",
                Category::DependencyUnavailable,
                Responsibility::System,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::Conflict { .. }
            | Self::PersistenceConflict(_)
            | Self::ExecutionAlreadyActive(_) => (
                "session.conflict",
                Category::Conflict,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::EmptyResponse => (
                "provider.empty_response",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::ModelTurnBudgetExhausted { .. } => (
                "session.model_turn_budget_exhausted",
                Category::QuotaExceeded,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::None,
            ),
            Self::PromptBudgetExceeded { .. } => (
                "session.prompt_budget_exceeded",
                Category::InvalidInput,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::ChooseAlternative,
            ),
            Self::ExternalAgentResumeUnavailable => (
                "external_agent.resume_unavailable",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::ExternalAgentPromptUncertain => (
                "external_agent.prompt_uncertain",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::Never,
                Recovery::Refresh,
            ),
            Self::ExternalAgentPromptAlreadyAccepted => (
                "external_agent.prompt_accepted",
                Category::Conflict,
                Responsibility::Dependency,
                Retry::Never,
                Recovery::Refresh,
            ),
            Self::ExternalAgentPromptInactive { .. } => (
                "external_agent.prompt_inactive",
                Category::Timeout,
                Responsibility::Dependency,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::Cancelled => (
                // Cancellation is a terminal outcome. If it reaches a
                // failure-only boundary, report the invariant violation
                // safely instead of reintroducing a cancelled error kind.
                "internal.cancelled_as_failure",
                Category::Internal,
                Responsibility::System,
                Retry::Unknown,
                Recovery::Retry,
            ),
            Self::AutoApproveClassifyFailed(_) => (
                "permission.auto_approve_classify_failed",
                Category::DependencyUnavailable,
                Responsibility::Dependency,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::AgentBudgetExceeded(_) => (
                "agent.budget_exceeded",
                Category::QuotaExceeded,
                Responsibility::Caller,
                Retry::AfterUserAction,
                Recovery::None,
            ),
            Self::BotNotFound(_) => (
                "bot.not_found",
                Category::NotFound,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::NotFound(_) => (
                "resource.not_found",
                Category::NotFound,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::BotConflict(_) => (
                "bot.conflict",
                Category::Conflict,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            Self::BotLocalHistory { .. } => (
                "bot.local_history_read_only",
                Category::Conflict,
                Responsibility::Caller,
                Retry::Never,
                Recovery::Refresh,
            ),
            Self::NoActiveExecution(_) => (
                "execution.not_active",
                Category::NotFound,
                Responsibility::Caller,
                Retry::AfterRefresh,
                Recovery::Refresh,
            ),
            // A transient SQLite lock conflict ("database is locked") is a
            // dependency-level, retryable condition, not an internal error.
            // This guard must precede the `Database` catch-all arm below.
            Self::PersistenceBusy => (
                "database.busy",
                Category::DependencyUnavailable,
                Responsibility::System,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::Database(error) if is_database_busy(error) => (
                "database.busy",
                Category::DependencyUnavailable,
                Responsibility::System,
                Retry::Backoff,
                Recovery::Retry,
            ),
            Self::PolicyDenied(_)
            | Self::UserDeclined(_)
            | Self::CapabilityUnavailable(_)
            | Self::ToolUnavailable(_)
            | Self::Tool(_)
            | Self::Database(_)
            | Self::SerdeJson(_)
            | Self::Io(_)
            | Self::StorageConfig(_)
            | Self::NestedSessionMutation { .. }
            | Self::Internal(_) => (
                "internal.unexpected",
                Category::Internal,
                Responsibility::System,
                Retry::Unknown,
                Recovery::Retry,
            ),
        };
        let impact = match self {
            Self::ExternalAgentPromptAlreadyAccepted | Self::ExternalAgentPromptUncertain => {
                FailureImpact::PartialSuccess
            }
            Self::ExternalAgentPromptInactive { .. }
            | Self::ModelTurnBudgetExhausted { .. }
            | Self::AgentBudgetExceeded(_)
            | Self::Database(_)
            | Self::Io(_)
            | Self::Internal(_) => FailureImpact::OperationFailed,
            Self::Tool(error)
                if matches!(
                    error.as_ref(),
                    crate::tool::ToolError::Shell(_) | crate::tool::ToolError::Io(_)
                ) =>
            {
                FailureImpact::OperationFailed
            }
            _ => FailureImpact::RequestRejected,
        };
        let failure = Failure::new(
            FailureCode::new(code),
            category,
            responsibility,
            retry,
            recovery,
            impact,
            self.user_presentation(code),
        );
        self.attach_model_feedback(failure)
    }

    /// Presentation for the user channel. Classified/expected failures keep
    /// their reviewed static prose; diagnostics-bearing failures surface a
    /// scrubbed root cause so the user sees a real message.
    fn user_presentation(&self, code: &str) -> agena_failure::UserPresentation {
        use agena_failure::UserPresentation;
        if matches!(
            code,
            "provider.authentication_required"
                | "provider.context_overflow"
                | "provider.request_too_large"
        ) {
            return UserPresentation::new(code, self.public_message());
        }
        match self {
            Self::Http(error) => {
                let classified =
                    agena_runtime_provider::provider::utils::classify_reqwest_error(error);
                UserPresentation::new(classified.key, classified.summary)
            }
            Self::HttpStatus { body, .. } | Self::ProviderClassified { message: body, .. } => {
                let clean = agena_runtime_provider::provider::utils::strip_request_id_tags(body);
                if let Some(semantic_key) = agena_runtime_provider::provider::utils::user_presentation_key_for_provider_summary(clean) {
                    UserPresentation::validated_with_fallback(
                        semantic_key,
                        clean,
                        self.public_message(),
                    )
                } else if !clean.is_empty() {
                    UserPresentation::validated_with_context_and_fallback(
                        code,
                        clean,
                        self.public_message(),
                    )
                } else {
                    UserPresentation::new(code, self.public_message())
                }
            }
            Self::Provider(message) => UserPresentation::validated_with_context_and_fallback(
                code,
                message,
                self.public_message(),
            ),
            Self::Tool(error) => match error.actionable_message() {
                Some(actionable) => UserPresentation::validated_with_context_and_fallback(
                    code,
                    actionable,
                    self.public_message(),
                ),
                None => UserPresentation::new(code, self.public_message()),
            },
            Self::PersistenceBusy => UserPresentation::new(code, self.public_message()),
            Self::Database(error) if is_database_busy(error) => {
                // A lock conflict is a transient condition with a stable,
                // localizable message — don't surface the internal SQLite
                // `(code: 5)` detail to the user.
                UserPresentation::new(code, self.public_message())
            }
            Self::Database(error) => UserPresentation::validated_with_context_and_fallback(
                code,
                agena_failure::diagnostic::format_error_chain(error),
                self.public_message(),
            ),
            Self::SerdeJson(error) => UserPresentation::validated_with_context_and_fallback(
                code,
                agena_failure::diagnostic::format_error_chain(error),
                self.public_message(),
            ),
            Self::Io(error) => UserPresentation::validated_with_context_and_fallback(
                code,
                agena_failure::diagnostic::format_error_chain(error),
                self.public_message(),
            ),
            Self::StorageConfig(error) => UserPresentation::validated_with_context_and_fallback(
                code,
                agena_failure::diagnostic::format_error_chain(error),
                self.public_message(),
            ),
            Self::Internal(diagnostic) => UserPresentation::validated_with_context_and_fallback(
                code,
                diagnostic,
                self.public_message(),
            ),
            // Permission validation already provides the field, conflicting
            // resource and corrective reason. Treating its colons as a generic
            // error chain would discard the field and the offending rule.
            Self::Config(detail)
                if [
                    "session.permission:",
                    "session.permission_ceiling:",
                    "session.permission_ceiling_layers[",
                    "effective session.permission:",
                ]
                .iter()
                .any(|prefix| detail.starts_with(prefix)) =>
            {
                UserPresentation::validated_with_fallback(code, detail, self.public_message())
            }
            // Manager-level configuration stops carry the actionable reason
            // (repeat guard, continuation limit, turn cap). Keep the generic
            // static prose for settings-validation errors only.
            Self::Config(detail) | Self::BotNotFound(detail) | Self::NotFound(detail) => {
                UserPresentation::validated_with_context_and_fallback(
                    code,
                    detail,
                    self.public_message(),
                )
            }
            Self::BotConflict(reason) => UserPresentation::new(code, reason),
            Self::BotLocalHistory { .. } => UserPresentation::validated_with_context_and_fallback(
                code,
                self.to_string(),
                self.public_message(),
            ),
            Self::ConfigErr(error) => UserPresentation::validated_with_context_and_fallback(
                code,
                agena_failure::diagnostic::format_error_chain(error.as_ref()),
                self.public_message(),
            ),
            // ClassifyFailure is a display-only value with no Error/source
            // implementation, so Display is the full available diagnostic.
            Self::AutoApproveClassifyFailed(failure) => {
                UserPresentation::validated_with_context_and_fallback(
                    code,
                    failure.to_string(),
                    self.public_message(),
                )
            }
            _ => UserPresentation::new(code, self.public_message()),
        }
    }

    /// Attach scrubbed model feedback for tool failures so the model can act
    /// on the real root cause rather than only a closed kind.
    fn attach_model_feedback(&self, failure: agena_failure::Failure) -> agena_failure::Failure {
        use agena_failure::{ModelFeedback, ModelFeedbackKind};
        let feedback = match self {
            Self::Tool(error) => match error.as_ref() {
                crate::tool::ToolError::InvalidPatch(d) => Some(
                    ModelFeedback::internal_tool_failure()
                        .with_text(d.to_string())
                        .with_kind(ModelFeedbackKind::InvalidInput),
                ),
                crate::tool::ToolError::InvalidInput { diagnostic, .. } => Some(
                    ModelFeedback::invalid_input_with_fields(error.field_issues().to_vec())
                        .with_text(diagnostic.to_string()),
                ),
                crate::tool::ToolError::InvalidGlobPattern(e) => {
                    Some(ModelFeedback::invalid_pattern().with_text(e.to_string()))
                }
                crate::tool::ToolError::InvalidRegexPattern(e) => {
                    Some(ModelFeedback::invalid_pattern().with_text(e.to_string()))
                }
                crate::tool::ToolError::Shell(e) => {
                    Some(ModelFeedback::internal_tool_failure().with_text(e.to_string()))
                }
                crate::tool::ToolError::Io(e) => {
                    Some(ModelFeedback::internal_tool_failure().with_text(e.to_string()))
                }
                crate::tool::ToolError::Plugin(p) => {
                    Some(ModelFeedback::plugin_failure().with_text(p.public.user.fallback.clone()))
                }
                _ => None,
            },
            _ => None,
        };
        match feedback {
            Some(feedback) => failure.with_model_feedback(feedback),
            None => failure,
        }
    }

    /// Returns `true` if this error represents a transient failure eligible for retry.
    pub fn retryable(&self) -> bool {
        match self {
            Self::HttpStatus { retryable, .. } | Self::ProviderClassified { retryable, .. } => {
                *retryable
            }
            Self::Http(err) => {
                agena_runtime_provider::provider::utils::classify_reqwest_error(err).retryable
            }
            Self::ExternalAgentResumeUnavailable => true,
            _ => self
                .tool_availability()
                .is_some_and(|unavailable| unavailable.retryable),
        }
    }

    /// Maps this error to a `ProviderErrorKind` when it originated from a provider or transport failure.
    pub fn provider_error_kind(&self) -> Option<ProviderErrorKind> {
        match self {
            Self::HttpStatus { kind, .. } | Self::ProviderClassified { kind, .. } => Some(*kind),
            Self::Http(error) => {
                Some(agena_runtime_provider::provider::utils::classify_reqwest_error(error).kind)
            }
            _ => None,
        }
    }
}

impl From<agena_provider::ToolStreamError> for AppError {
    fn from(error: agena_provider::ToolStreamError) -> Self {
        Self::ProviderClassified {
            provider: "provider".to_owned(),
            message: error.to_string(),
            kind: ProviderErrorKind::ToolProtocolViolation,
            retryable: false,
        }
    }
}

impl From<agena_provider::ProviderToolModeViolation> for AppError {
    fn from(error: agena_provider::ProviderToolModeViolation) -> Self {
        Self::ProviderClassified {
            provider: "provider".to_owned(),
            message: error.to_string(),
            kind: ProviderErrorKind::ToolProtocolViolation,
            retryable: false,
        }
    }
}

impl From<agena_runtime_provider::ProviderError> for AppError {
    fn from(error: agena_runtime_provider::ProviderError) -> Self {
        match error {
            agena_runtime_provider::ProviderError::Config(message) => Self::Config(message),
            agena_runtime_provider::ProviderError::Provider(message) => Self::Provider(message),
            agena_runtime_provider::ProviderError::Database(message) => Self::Internal(message),
            agena_runtime_provider::ProviderError::SerdeJson(error) => Self::SerdeJson(error),
            agena_runtime_provider::ProviderError::Http(error) => Self::Http(error),
            agena_runtime_provider::ProviderError::Io(error) => Self::Io(error),
            agena_runtime_provider::ProviderError::HttpStatus {
                provider,
                status,
                body,
                kind,
                retryable,
                ..
            } => Self::HttpStatus {
                provider,
                status,
                body,
                kind,
                retryable,
            },
            agena_runtime_provider::ProviderError::ProviderClassified {
                provider,
                message,
                kind,
                retryable,
                ..
            } => Self::ProviderClassified {
                provider,
                message,
                kind,
                retryable,
            },
            agena_runtime_provider::ProviderError::MediaBudgetExceeded { protocol, .. } => {
                Self::HttpStatus {
                    provider: protocol.to_owned(),
                    status: reqwest::StatusCode::PAYLOAD_TOO_LARGE,
                    body: agena_runtime_provider::provider::utils::PAYLOAD_TOO_LARGE_SUMMARY
                        .to_owned(),
                    kind: ProviderErrorKind::InvalidRequest,
                    retryable: false,
                }
            }
            agena_runtime_provider::ProviderError::Internal(message) => Self::Internal(message),
        }
    }
}

impl From<agena_runtime_provider::ProviderJsonStreamError> for AppError {
    fn from(error: agena_runtime_provider::ProviderJsonStreamError) -> Self {
        Self::Provider(error.to_string())
    }
}

impl From<agena_runtime_config::ConfigError> for AppError {
    fn from(value: agena_runtime_config::ConfigError) -> Self {
        Self::ConfigErr(Box::new(value))
    }
}

#[cfg(test)]
mod provider_failure_tests {
    use super::*;
    use agena_failure::RecoveryDirective;
    use agena_runtime_provider::provider::utils::classify_http_response_error;
    use reqwest::{StatusCode, header::HeaderMap};

    #[test]
    fn payload_limit_and_context_limit_have_distinct_recovery_advice() {
        let failure = |status, body| {
            AppError::from(classify_http_response_error(
                "fixture",
                status,
                &HeaderMap::new(),
                body,
            ))
            .failure()
        };
        let payload = failure(StatusCode::PAYLOAD_TOO_LARGE, "request too large");
        assert_eq!(payload.code.as_str(), "provider.request_too_large");
        assert!(payload.user.fallback.contains("attachments"));
        let context = failure(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"context_length_exceeded"}}"#,
        );
        assert_eq!(context.code.as_str(), "provider.context_overflow");
        assert!(context.user.fallback.contains("context window"));
    }

    #[test]
    fn typed_refresh_error_keeps_reauthentication_through_round_settlement() {
        let error = classify_http_response_error(
            "fixture",
            StatusCode::BAD_REQUEST,
            &HeaderMap::new(),
            r#"{"error":{"code":"refresh_token_reused"}}"#,
        );
        let failure = AppError::from(error).failure();
        let settled = AppError::ProviderRoundFailed(Box::new(failure)).failure();
        assert_eq!(settled.code.as_str(), "provider.authentication_required");
        assert_eq!(settled.recovery, RecoveryDirective::Reauthenticate);
        assert!(settled.user.fallback.contains("Sign in again"));
    }

    #[test]
    fn http_status_preserves_provider_error_kind_across_failure_codes() {
        use agena_failure::{FailureCategory, FailureResponsibility, RetryDirective};

        let failure = |status, body| {
            AppError::from(classify_http_response_error(
                "local",
                status,
                &HeaderMap::new(),
                body,
            ))
            .failure()
        };

        let missing_model = failure(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"model_not_found","message":"unknown provider for model gpt-6.3-astra","param":"model","type":"invalid_request_error"}}"#,
        );
        assert_eq!(missing_model.code.as_str(), "provider.invalid_request");
        assert_eq!(missing_model.category, FailureCategory::InvalidInput);
        assert_eq!(missing_model.responsibility, FailureResponsibility::Caller);
        assert_eq!(missing_model.retry, RetryDirective::AfterUserAction);
        assert_eq!(missing_model.recovery, RecoveryDirective::ChooseAlternative);
        assert!(
            missing_model
                .user
                .fallback
                .contains("selected model is not available on this provider"),
            "{}",
            missing_model.user.fallback
        );

        let quota = failure(
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"code":"insufficient_quota","message":"billing limit reached"}}"#,
        );
        assert_eq!(quota.code.as_str(), "provider.quota_exceeded");
        assert_eq!(quota.category, FailureCategory::QuotaExceeded);
        assert_eq!(quota.retry, RetryDirective::AfterUserAction);

        let throttled = failure(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"ThrottlingException","message":"slow down"}}"#,
        );
        assert_eq!(throttled.code.as_str(), "provider.rate_limited");
        assert_eq!(throttled.category, FailureCategory::RateLimited);
        assert_eq!(throttled.retry, RetryDirective::Backoff);

        let timeout = failure(StatusCode::GATEWAY_TIMEOUT, "gateway timed out");
        assert_eq!(timeout.code.as_str(), "provider.connection_failed");
        assert_eq!(timeout.category, FailureCategory::Timeout);
        assert_eq!(timeout.retry, RetryDirective::Backoff);
    }

    #[test]
    fn provider_classified_media_budget_and_request_id_stripping_are_consistent() {
        use agena_failure::{FailureCategory, RetryDirective};
        use agena_runtime_provider::ProviderError;
        use agena_runtime_provider::provider::utils::MODEL_NOT_AVAILABLE_SUMMARY;

        // MediaBudgetExceeded maps to provider.request_too_large, not configuration.invalid.
        let media_budget = AppError::from(ProviderError::MediaBudgetExceeded {
            protocol: "OpenAI Responses",
            limit: 1024,
        })
        .failure();
        assert_eq!(media_budget.code.as_str(), "provider.request_too_large");
        assert_eq!(media_budget.category, FailureCategory::InvalidInput);
        assert_eq!(media_budget.recovery, RecoveryDirective::None);

        // Stream-level ProviderClassified preserves specific safe summary & semantic key symmetrically with HttpStatus.
        let stream_missing = AppError::from(ProviderError::classified(
            "local",
            ProviderErrorKind::InvalidRequest,
            MODEL_NOT_AVAILABLE_SUMMARY,
            false,
        ))
        .failure();
        assert_eq!(stream_missing.code.as_str(), "provider.invalid_request");
        assert_eq!(stream_missing.user.key, "provider.model_not_available");
        assert_eq!(stream_missing.user.fallback, MODEL_NOT_AVAILABLE_SUMMARY);

        // Request-ID tags stay in logs/Display but are stripped from user-facing fallback prose.
        let mut headers = HeaderMap::new();
        headers.insert("x-request-id", "req_abc123".parse().unwrap());
        let tagged = AppError::from(classify_http_response_error(
            "local",
            StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"code":"model_not_found","message":"unknown model"}}"#,
        ))
        .failure();
        assert_eq!(tagged.user.key, "provider.model_not_available");
        assert_eq!(tagged.user.fallback, MODEL_NOT_AVAILABLE_SUMMARY);
        assert!(!tagged.user.fallback.contains("req_abc123"));

        // ToolProtocolViolation maps to ProtocolFailure + Retry::Never.
        let proto = AppError::from(ProviderError::classified(
            "openai",
            ProviderErrorKind::ToolProtocolViolation,
            "tool protocol error",
            false,
        ))
        .failure();
        assert_eq!(proto.code.as_str(), "provider.invalid_response");
        assert_eq!(proto.category, FailureCategory::ProtocolFailure);
        assert_eq!(proto.retry, RetryDirective::Never);

        // Non-retryable Unavailable does not instruct Retry::Backoff.
        let non_retryable = AppError::from(ProviderError::classified(
            "local",
            ProviderErrorKind::Unavailable,
            "Provider reported a stream error.",
            false,
        ))
        .failure();
        assert_eq!(non_retryable.retry, RetryDirective::AfterUserAction);

        // SessionMutationBusy maps to transient DependencyUnavailable + Retry::Backoff.
        let busy = AppError::SessionMutationBusy(7).failure();
        assert_eq!(busy.code.as_str(), "session.busy");
        assert_eq!(busy.category, FailureCategory::DependencyUnavailable);
        assert_eq!(busy.retry, RetryDirective::Backoff);
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;
    #[test]
    fn rejected_permissions_are_not_internal_faults_or_retry_instructions() {
        let action = agena_domain::PermissionAction::NetworkAccess {
            target: "https://example.org/".into(),
            host: "example.org".into(),
            port: Some(443),
        };
        let declined = AppError::UserDeclined(Box::new(agena_domain::UserDeclinedResult {
            request_id: "12".into(),
            action: action.clone(),
            related_actions: vec![],
            reason: Some("cancelled by user".into()),
            persisted_scope: None,
        }))
        .failure();
        assert_eq!(declined.code.as_str(), "permission.user_declined");
        assert_eq!(
            declined.category,
            agena_failure::FailureCategory::PermissionDenied
        );
        assert_eq!(
            declined.retry,
            agena_failure::RetryDirective::AfterUserAction
        );
        let denied = AppError::PolicyDenied(Box::new(agena_domain::PolicyDeniedResult {
            action: action.clone(),
            related_actions: vec![],
            denied_actions: vec![action],
            reason: "automatic review rejected this action".into(),
            explanation: String::new(),
            source: None,
            scope: None,
            operator: None,
            authority: agena_domain::PermissionAuthorityKind::AutoApprovalModel,
            rule_id: None,
            rule_revision_ms: None,
            trace: vec![],
        }))
        .failure();
        assert_eq!(denied.code.as_str(), "permission.denied");
        assert_eq!(denied.retry, agena_failure::RetryDirective::Never);
        assert!(denied.user.fallback.contains("automatic review"));
    }
    #[test]
    fn executor_validated_plugin_failure_keeps_its_classification() {
        let error = crate::tool::ToolError::from_plugin_error(
            agena_plugin_host::sdk::PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "plugin policy",
            ),
        );
        let failure = AppError::Tool(Box::new(error)).failure();
        assert_eq!(failure.code.as_str(), "plugin.policy_denied");
        assert_eq!(
            failure.category,
            agena_failure::FailureCategory::PermissionDenied
        );
        assert_eq!(failure.retry, agena_failure::RetryDirective::Never);
    }

    #[test]
    fn unavailable_tool_reason_survives_direct_and_wrapped_runtime_errors() {
        for wrapped in [false, true] {
            let unavailable = Box::new(agena_domain::ToolUnavailableResult {
                tool_name: "custom.missing".into(),
                reason: "tool 'custom.missing' is not registered; token=private-token-sentinel"
                    .into(),
                suggestions: vec![],
                source: "tool_registry".into(),
                retryable: false,
            });
            let error = if wrapped {
                AppError::Tool(Box::new(crate::tool::ToolError::ToolUnavailable(
                    unavailable,
                )))
            } else {
                AppError::ToolUnavailable(unavailable)
            };
            let failure = error.failure();
            assert_eq!(failure.code.as_str(), "tool.unavailable");
            assert_eq!(failure.category, agena_failure::FailureCategory::NotFound);
            assert_eq!(failure.retry, agena_failure::RetryDirective::UseAlternative);
            assert_eq!(
                failure.recovery,
                agena_failure::RecoveryDirective::ChooseAlternative
            );
            assert!(failure.user.fallback.contains("custom.missing"));
            assert!(failure.user.fallback.contains("not registered"));
            assert!(!failure.user.fallback.contains("private-token-sentinel"));
            let persisted: agena_failure::Failure =
                serde_json::from_value(serde_json::to_value(&failure).unwrap()).unwrap();
            assert_eq!(
                agena_failure::UserProblem::from(&persisted),
                agena_failure::UserProblem::from(&failure)
            );
            assert_eq!(
                serde_json::to_value(persisted).unwrap()["model"]["kind"],
                "tool_unavailable"
            );
        }
    }

    #[test]
    fn unavailable_capability_preserves_runtime_boundary_reason() {
        for wrapped in [false, true] {
            let unavailable = Box::new(agena_domain::CapabilityUnavailableResult {
                capability: "interactive_permission".into(),
                tool_name: Some("shell.exec".into()),
                reason: "Delegated agents cannot request interactive permission; ask the parent session.".into(),
                source: agena_domain::CapabilitySourceKind::AgentProfile,
                retryable: false,
            });
            let error = if wrapped {
                AppError::Tool(Box::new(crate::tool::ToolError::CapabilityUnavailable(
                    unavailable,
                )))
            } else {
                AppError::CapabilityUnavailable(unavailable)
            };
            let failure = error.failure();
            assert_eq!(failure.code.as_str(), "tool.capability_unavailable");
            assert_eq!(failure.category, agena_failure::FailureCategory::NotFound);
            assert_eq!(failure.retry, agena_failure::RetryDirective::UseAlternative);
            assert_eq!(
                failure.recovery,
                agena_failure::RecoveryDirective::ChooseAlternative
            );
            assert!(failure.user.fallback.contains("ask the parent session"));
            assert!(failure.model.is_some());
        }
    }

    #[test]
    fn typed_tool_input_errors_are_actionable_caller_failures() {
        let error = AppError::Tool(Box::new(crate::tool::ToolError::invalid_field(
            "file_path",
            agena_failure::FieldIssueKind::Invalid,
            "file_path is required; token=private-token-sentinel",
        )));
        let failure = error.failure();
        assert_eq!(failure.code.as_str(), "tool.invalid_input");
        assert_eq!(
            failure.category,
            agena_failure::FailureCategory::InvalidInput
        );
        assert_eq!(
            failure.responsibility,
            agena_failure::FailureResponsibility::Caller
        );
        assert_eq!(failure.retry, agena_failure::RetryDirective::CorrectInput);
        assert!(failure.user.fallback.contains("file_path is required"));
        assert!(!failure.user.fallback.contains("private-token-sentinel"));
        let persisted: agena_failure::Failure =
            serde_json::from_value(serde_json::to_value(&failure).unwrap()).unwrap();
        let feedback = agena_domain::OperationError { failure: persisted }
            .model_message()
            .unwrap();
        assert!(feedback.contains("file_path"));
        assert!(!feedback.contains("private-token-sentinel"));

        let invalid_patch = AppError::Tool(Box::new(crate::tool::ToolError::invalid_patch(
            "invalid patch hunk",
        )))
        .failure();
        assert_eq!(
            invalid_patch.category,
            agena_failure::FailureCategory::InvalidInput
        );
        assert_eq!(
            invalid_patch.retry,
            agena_failure::RetryDirective::CorrectInput
        );
        assert!(invalid_patch.user.fallback.contains("invalid patch hunk"));

        let unexpected = AppError::Tool(Box::new(crate::tool::ToolError::Io(
            std::io::Error::other("storage failure"),
        )))
        .failure();
        assert_eq!(
            unexpected.category,
            agena_failure::FailureCategory::Internal
        );
    }
}

#[cfg(test)]
mod bot_registry_failure_tests {
    #[test]
    fn registry_conflicts_preserve_the_actionable_controlled_reason() {
        for reason in [
            "an active Bot already has this name",
            "Bot must be idle with no queued executions or pending native interactions before archiving",
            "stale Bot revision; reload the profile before editing",
        ] {
            let failure = super::AppError::BotConflict(reason).failure();
            assert_eq!(failure.code.as_str(), "bot.conflict");
            assert_eq!(failure.category, agena_failure::FailureCategory::Conflict);
            assert!(failure.user.fallback.contains(reason));
        }
        let private =
            super::AppError::PersistenceConflict("private SQL diagnostic sentinel".into())
                .failure();
        assert!(
            !private
                .user
                .fallback
                .contains("private SQL diagnostic sentinel")
        );
    }
}
