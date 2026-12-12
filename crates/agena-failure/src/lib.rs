//! Audience-aware failure semantics shared across Agena.
//!
//! A `Failure` is safe to persist and cross process boundaries. It carries
//! machine semantics, a localisable user presentation, and (when relevant) a
//! separate model-facing recovery message. It deliberately does **not** carry
//! an error source, backtrace, raw provider response, SQL statement, or other
//! diagnostic detail. Those stay in the producing layer and are correlated by
//! `FailureId`.
//!
//! ## Modules
//!
//! - `diagnostic` — Formats full error source chains for operators and scrubs
//!   raw diagnostic text into safe user/model root-cause messages.
//! - `notice` — Encodes and decodes structured `Failure` payloads stored inside
//!   notice text.
//! - `code` — Common machine-readable `FailureCode` constructors.
//!
//! ## Core Types
//!
//! - `Failure` and `UserProblem` — Full failure records and their user/API
//!   projection (excluding model feedback).
//! - `FailureCategory`, `FailureResponsibility`, `FailureImpact` — Structured
//!   error classification and blast-radius metadata.
//! - `RetryDirective`, `RecoveryDirective`, `RetryProgress` — Automated retry
//!   guidance, user recovery actions, and durable retry state.
//! - `ModelFeedback` and `FieldIssue` — Closed, prompt-injection-safe feedback
//!   projected back into model tool history.

pub mod diagnostic;
pub mod notice;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Unique correlation value for one failure occurrence.
///
/// This is a support/diagnostic reference, not an error code and not a retry
/// token. Presentations may expose it for unexpected failures only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FailureId(pub Uuid);

impl FailureId {
    /// Generates a new random `FailureId`.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for FailureId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for FailureId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable machine-readable identity. It is never intended as user-visible
/// prose.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FailureCode(String);

impl FailureCode {
    /// Creates a new `FailureCode` from a non-empty machine-readable string.
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        debug_assert!(!value.trim().is_empty(), "failure code must not be empty");
        Self(value)
    }

    /// Returns the underlying failure code string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Display for FailureCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Machine category of a failure.
pub enum FailureCategory {
    /// Request parameters or payload failed validation.
    InvalidInput,
    /// Referenced resource or entity does not exist.
    NotFound,
    /// Operation conflicted with current resource state or concurrency rules.
    Conflict,
    /// Explicit user approval is required before the operation can proceed.
    PermissionRequired,
    /// Operation was blocked by active permission policy.
    PermissionDenied,
    /// Caller or upstream dependency requires authentication or re-authentication.
    AuthenticationRequired,
    /// Upstream service or local guard throttled the request.
    RateLimited,
    /// Account, billing, or usage quota has been exhausted.
    QuotaExceeded,
    /// Operation did not complete within its allotted time budget.
    Timeout,
    /// An external service, plugin, or runtime dependency is unreachable or unhealthy.
    DependencyUnavailable,
    /// Wire protocol, serialization, or framing contract was violated.
    ProtocolFailure,
    /// Persisted state or payload failed integrity checks.
    DataCorruption,
    /// Unexpected internal error inside the runtime or subsystem.
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Which party is responsible for resolving the failure.
pub enum FailureResponsibility {
    /// The caller supplied invalid input or invoked an unsupported operation.
    Caller,
    /// Active security, permission, or governance policy blocked the action.
    Policy,
    /// An upstream provider, external service, or plugin caused the failure.
    Dependency,
    /// Agena's own runtime or storage layer encountered an unexpected fault.
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// How a retry of the failed operation should behave.
pub enum RetryDirective {
    /// Do not retry this operation.
    Never,
    /// Fix the invalid input or arguments before retrying.
    CorrectInput,
    /// Wait for the user to approve, configure, or intervene before retrying.
    AfterUserAction,
    /// Refresh stale state, credentials, or tokens before retrying.
    AfterRefresh,
    /// Retry once immediately without backoff.
    ImmediateOnce,
    /// Retry after an exponential or server-directed backoff delay.
    Backoff,
    /// Switch to an alternative tool, provider, or strategy instead of repeating.
    UseAlternative,
    /// Retryability could not be determined from the failure context.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// User-facing recovery action for a failure.
pub enum RecoveryDirective {
    /// No specific user recovery action is available or required.
    None,
    /// Reload or refresh the affected view or state.
    Refresh,
    /// Sign in again or refresh authentication credentials.
    Reauthenticate,
    /// Open settings to adjust configuration or credentials.
    OpenSettings,
    /// Prompt the user to grant the missing permission.
    RequestPermission,
    /// Ask the user for additional input or clarification.
    AskUser,
    /// Offer a manual retry action to the user.
    Retry,
    /// Prompt the user to select a different model, tool, or option.
    ChooseAlternative,
    /// Restart the misbehaving plugin process.
    RestartPlugin,
    /// Restart the Agena runtime process.
    RestartRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Impact level of a failure on the operation or runtime.
pub enum FailureImpact {
    /// The request was rejected before mutating state.
    RequestRejected,
    /// The requested operation failed to complete.
    OperationFailed,
    /// Execution is paused awaiting permission or user input.
    OperationPaused,
    /// Part of the operation succeeded while another part failed.
    PartialSuccess,
    /// An asynchronous or background task failed outside the foreground turn.
    BackgroundTaskFailed,
    /// The runtime remains alive but operates with reduced functionality.
    RuntimeDegraded,
    /// The runtime could not initialize and must terminate.
    FatalStartupFailure,
}

/// Durable retry progress on an error Part. Recovery keeps the record; only
/// the outcome changes. This is distinct from a failure's retry directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryProgress {
    /// Current retry attempt number (1-based).
    pub attempt: u32,
    /// Maximum number of retry attempts permitted.
    pub max_retries: u32,
    /// Unix timestamp in milliseconds when the next attempt is scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at_ms: Option<i64>,
    /// The server owns phase transitions. An elapsed backoff deadline alone
    /// does not mean that the next provider request has actually started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RetryPhase>,
    /// Unix timestamp in milliseconds when the current attempt started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    /// Terminal or in-progress outcome of the retry sequence.
    pub outcome: RetryOutcome,
}

/// Active stage of an in-flight retry attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryPhase {
    /// Waiting for the backoff timer before issuing the next request.
    Backoff,
    /// Sending the retry request and waiting for the initial response.
    Requesting,
    /// Receiving streamed output from the retried request.
    Streaming,
}

/// Lifecycle outcome of a retry sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryOutcome {
    /// Retries are still in progress.
    Retrying,
    /// A retry attempt succeeded and execution recovered.
    Recovered,
    /// All retry attempts failed or a non-retryable error occurred.
    Failed,
    /// The retry sequence was cancelled before completion.
    Cancelled,
}

/// Localisable user-facing description. `fallback` is safe prose for clients
/// that do not know `key`; it must never contain a source chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPresentation {
    /// Localization catalog key identifying the message template.
    pub key: String,
    /// Safe, scrubbed English fallback prose when `key` is unknown to a client.
    pub fallback: String,
    /// Optional secondary localization key for extended guidance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_key: Option<String>,
}

impl UserPresentation {
    /// Construct a catalog-backed presentation with static, reviewed prose.
    pub fn new(key: impl Into<String>, fallback: &'static str) -> Self {
        Self {
            key: key.into(),
            fallback: fallback.to_owned(),
            detail_key: None,
        }
    }

    /// Construct a trusted message from an already-human diagnostic string.
    /// The message is scrubbed in place — secrets, absolute paths, backtrace
    /// machinery and control characters are removed — and truncated, but its
    /// sentence is preserved. This is for reviewed prose (e.g. plugin-provided
    /// detail) that should keep its full wording. A fully unsafe message (for
    /// example a prompt-injection directive) yields a key-appropriate safe
    /// fallback rather than the original wording.
    pub fn validated(key: impl Into<String>, message: impl AsRef<str>) -> Self {
        let key = key.into();
        let fallback = default_fallback_for_key(&key);
        Self::validated_with_fallback(key, message, fallback)
    }

    /// Like [`Self::validated`], using an explicit static fallback when
    /// scrubbing removes the entire message.
    pub fn validated_with_fallback(
        key: impl Into<String>,
        message: impl AsRef<str>,
        fallback: &'static str,
    ) -> Self {
        let clean = crate::diagnostic::scrubbed_preserve(message.as_ref(), 240);
        let fallback = if clean.is_empty() {
            fallback.to_owned()
        } else {
            clean
        };
        Self {
            key: key.into(),
            fallback,
            detail_key: None,
        }
    }

    /// Construct a message from a raw diagnostic chain, extracting the root
    /// cause and keeping the outer operation context when present (e.g.
    /// "failed to save session: disk full"). Scrubbing and prompt-directive
    /// rejection behave as in [`Self::validated`], but wrapper noise is
    /// stripped so the user sees the actionable cause.
    pub fn validated_with_context(key: impl Into<String>, message: impl AsRef<str>) -> Self {
        let key = key.into();
        let fallback = default_fallback_for_key(&key);
        Self::validated_with_context_and_fallback(key, message, fallback)
    }

    /// Like [`Self::validated_with_context`], using an explicit static fallback
    /// when scrubbing removes the entire chain.
    pub fn validated_with_context_and_fallback(
        key: impl Into<String>,
        message: impl AsRef<str>,
        fallback: &'static str,
    ) -> Self {
        let clean = crate::diagnostic::user_message_with_context(message.as_ref(), 240);
        let fallback = if clean.is_empty() {
            fallback.to_owned()
        } else {
            clean
        };
        Self {
            key: key.into(),
            fallback,
            detail_key: None,
        }
    }
}

fn default_fallback_for_key(key: &str) -> &'static str {
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("internal.") || lower.starts_with("internal-") {
        "An internal error occurred. Review the logs for details."
    } else if lower.starts_with("provider.") || lower.starts_with("provider-") {
        "The provider could not complete the request. Try again or choose another model."
    } else if lower.starts_with("permission.")
        || lower.contains("permission_denied")
        || lower.contains("permission-denied")
    {
        "The operation was blocked by permission policy."
    } else if lower.ends_with(".not_found") || lower.ends_with("-not-found") {
        "The requested resource was not found."
    } else if lower.ends_with(".conflict")
        || lower.ends_with("-conflict")
        || lower == "interaction.request_not_pending"
    {
        "The state changed while the request was running. Refresh and try again."
    } else if lower.starts_with("database.") || lower.starts_with("database-") {
        "The database operation failed. Try again shortly."
    } else if lower.starts_with("configuration.") || lower.starts_with("configuration-") {
        "The runtime configuration is invalid. Review the settings."
    } else if lower.starts_with("mcp.") || lower.starts_with("mcp-") {
        "The MCP server request failed. Check the MCP server configuration and try again."
    } else if lower.starts_with("background.") || lower.starts_with("background-") {
        "The background task failed. Review the logs for details."
    } else {
        "The request is invalid. Review the input and try again."
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// An issue attached to a specific input field.
pub struct FieldIssue {
    #[serde(deserialize_with = "deserialize_safe_field_path")]
    field: String,
    /// Machine classification of the validation error on this field.
    pub kind: FieldIssueKind,
    /// Scrubbed, bounded corrective guidance that survives model replay.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_safe_field_hint"
    )]
    hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Kind of a field issue.
pub enum FieldIssueKind {
    /// A required field was omitted or empty.
    Required,
    /// The supplied value failed syntax or semantic validation.
    Invalid,
    /// The numeric or length value fell outside permitted bounds.
    OutOfRange,
    /// The value or feature is not supported in this context.
    Unsupported,
    /// The identifier or path referenced by this field was not found.
    NotFound,
}

impl FieldIssue {
    /// Creates a new `FieldIssue` with a sanitized field path.
    pub fn new(field: impl AsRef<str>, kind: FieldIssueKind) -> Self {
        Self {
            field: sanitize_field_path(field.as_ref()),
            kind,
            hint: None,
        }
    }

    /// Attaches a scrubbed, length-bounded corrective hint to this field issue.
    pub fn with_hint(mut self, hint: impl AsRef<str>) -> Self {
        let hint = crate::diagnostic::user_message_with_context(hint.as_ref(), 140);
        if !hint.is_empty() {
            self.hint = Some(hint);
        }
        self
    }

    /// Returns the sanitized field path associated with this issue.
    pub fn field(&self) -> &str {
        self.field.as_str()
    }
}

/// Re-scrub persisted field hints before replay. A serialized failure can be
/// reloaded from storage or another transport; deserialization must not turn
/// untrusted hint text into model instructions.
fn deserialize_safe_field_hint<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.and_then(|text| {
        let safe = crate::diagnostic::user_message_with_context(&text, 140);
        (!safe.is_empty()).then_some(safe)
    }))
}

fn sanitize_field_path(field: &str) -> String {
    let field = field.trim();
    if field.is_empty()
        || field.len() > 80
        || field.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '[' | ']'))
        })
    {
        return "input".to_owned();
    }
    let sanitized = field
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '[' | ']')
        })
        .take(80)
        .collect::<String>();
    if sanitized.is_empty() {
        "input".to_owned()
    } else {
        sanitized
    }
}

fn deserialize_safe_field_path<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let field = String::deserialize(deserializer)?;
    Ok(sanitize_field_path(field.as_str()))
}

/// Closed, provider-neutral feedback that may enter model tool history.
///
/// Model prose is rendered from a closed kind rather than accepted from an
/// arbitrary error string. This makes persisted/deserialized failures safe to
/// project back into a prompt without trusting their producer's wording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFeedback {
    /// Closed machine kind controlling how the model should interpret this failure.
    pub kind: ModelFeedbackKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fields: Vec<FieldIssue>,
    /// Scrubbed root-cause text derived from a real diagnostic. Optional and
    /// closed by construction: it is produced by [`crate::diagnostic`], so it
    /// never contains secrets, absolute paths or prompt directives. It is
    /// deliberately not serialized: a persisted failure must not carry prose
    /// that was not re-scrubbed by the producing process.
    #[serde(skip)]
    text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Feedback kind returned to the model for a failed step.
pub enum ModelFeedbackKind {
    /// An internal tool implementation error occurred.
    InternalToolFailure,
    /// One or more tool arguments failed validation.
    InvalidInput,
    /// A glob, regex, or search pattern was syntactically invalid.
    InvalidPattern,
    /// The requested tool is not available in the current session.
    ToolUnavailable,
    /// Execution is paused waiting for user permission approval.
    PermissionRequired,
    /// Execution is paused waiting for user input.
    UserInputRequired,
    /// An external or bundled plugin failed during execution.
    PluginFailure,
    /// Permission policy denied the tool invocation.
    PermissionDenied,
    /// The user explicitly declined the requested action or input.
    UserDeclined,
}

impl ModelFeedback {
    fn fixed(kind: ModelFeedbackKind) -> Self {
        Self {
            kind,
            fields: Vec::new(),
            text: None,
        }
    }

    /// Attach a scrubbed root-cause message derived from a real diagnostic.
    /// Returns `None` when the chain contains nothing safe to show the model.
    pub fn with_text(mut self, diagnostic: impl AsRef<str>) -> Self {
        let text = crate::diagnostic::user_message_default(diagnostic.as_ref());
        self.text = if text.is_empty() { None } else { Some(text) };
        self
    }

    /// Scrubbed root-cause text, if a safe one was attached.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Change the closed kind while keeping any attached text.
    pub fn with_kind(mut self, kind: ModelFeedbackKind) -> Self {
        self.kind = kind;
        self
    }

    /// Number of structured field issues attached.
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// Constructs feedback for an internal tool failure.
    pub fn internal_tool_failure() -> Self {
        Self::fixed(ModelFeedbackKind::InternalToolFailure)
    }

    /// Constructs feedback for invalid tool input without per-field details.
    pub fn invalid_input() -> Self {
        Self::fixed(ModelFeedbackKind::InvalidInput)
    }

    /// Constructs invalid-input feedback with up to 16 structured field issues.
    pub fn invalid_input_with_fields(fields: impl IntoIterator<Item = FieldIssue>) -> Self {
        let mut feedback = Self::invalid_input();
        feedback.fields = fields.into_iter().take(16).collect();
        feedback
    }

    /// Constructs feedback for an invalid search or match pattern.
    pub fn invalid_pattern() -> Self {
        Self::fixed(ModelFeedbackKind::InvalidPattern)
    }

    /// Constructs feedback indicating the requested tool is unavailable.
    pub fn tool_unavailable() -> Self {
        Self::fixed(ModelFeedbackKind::ToolUnavailable)
    }

    /// Constructs feedback indicating user permission approval is required.
    pub fn permission_required() -> Self {
        Self::fixed(ModelFeedbackKind::PermissionRequired)
    }

    /// Constructs feedback indicating user input is required to continue.
    pub fn user_input_required() -> Self {
        Self::fixed(ModelFeedbackKind::UserInputRequired)
    }

    /// Constructs feedback for a plugin execution failure.
    pub fn plugin_failure() -> Self {
        Self::fixed(ModelFeedbackKind::PluginFailure)
    }

    /// Constructs feedback indicating permission policy denied the call.
    pub fn permission_denied() -> Self {
        Self::fixed(ModelFeedbackKind::PermissionDenied)
    }

    /// Constructs feedback indicating the user declined the prompt or action.
    pub fn user_declined() -> Self {
        Self::fixed(ModelFeedbackKind::UserDeclined)
    }

    /// Returns the recommended `RetryDirective` for this model feedback kind.
    pub fn retry(&self) -> RetryDirective {
        match self.kind {
            ModelFeedbackKind::InternalToolFailure
            | ModelFeedbackKind::PluginFailure
            | ModelFeedbackKind::ToolUnavailable => RetryDirective::UseAlternative,
            ModelFeedbackKind::InvalidInput | ModelFeedbackKind::InvalidPattern => {
                RetryDirective::CorrectInput
            }
            ModelFeedbackKind::PermissionRequired | ModelFeedbackKind::PermissionDenied => {
                RetryDirective::AfterUserAction
            }
            ModelFeedbackKind::UserInputRequired => RetryDirective::AfterUserAction,
            ModelFeedbackKind::UserDeclined => RetryDirective::Never,
        }
    }

    /// Renders the safe model-facing message for tool history replay.
    pub fn message(&self) -> String {
        // Structured field issues are the strongest corrective signal; they
        // take precedence over free-text. Otherwise a scrubbed root cause
        // leads so the model can act on the real failure rather than only a
        // closed kind.
        if let Some(message) = self.field_message() {
            return message;
        }
        match self.kind {
            ModelFeedbackKind::InternalToolFailure => "The tool failed because of an internal system error. Do not repeat the identical call indefinitely; try an alternative approach.".to_owned(),
            ModelFeedbackKind::InvalidInput => "The tool input is invalid. Review the tool schema, correct the arguments, and retry.".to_owned(),
            ModelFeedbackKind::InvalidPattern => "The search pattern is invalid. Correct the pattern syntax and retry.".to_owned(),
            ModelFeedbackKind::ToolUnavailable => "The requested tool is unavailable. Choose another available tool.".to_owned(),
            ModelFeedbackKind::PermissionRequired => "The tool requires user approval before it can run. Wait for the permission decision.".to_owned(),
            ModelFeedbackKind::UserInputRequired => "The tool needs user input before it can continue.".to_owned(),
            ModelFeedbackKind::PluginFailure => "The plugin failed. Do not repeat the identical call indefinitely; try an alternative approach.".to_owned(),
            ModelFeedbackKind::PermissionDenied => "Tool access was denied by the current permission policy. Do not retry the same request unless the user changes permissions.".to_owned(),
            ModelFeedbackKind::UserDeclined => "The user declined to provide the requested input. Do not ask the same question again unless the user explicitly requests it.".to_owned(),
        }
    }

    /// Structured message for feedback that carries field issues, or the
    /// scrubbed-text message otherwise. `None` when neither applies.
    fn field_message(&self) -> Option<String> {
        if !self.fields.is_empty() {
            return Some(format!(
                "The tool input is invalid. Correct these fields and retry: {}.",
                self.fields
                    .iter()
                    .map(|issue| match &issue.hint {
                        Some(hint) =>
                            format!("{} ({}): {}", issue.field(), issue.kind.as_str(), hint),
                        None => format!("{} ({})", issue.field(), issue.kind.as_str()),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        self.text
            .as_ref()
            .map(|text| format!("{text} ({})", self.kind_label()))
    }

    /// Short human label for the closed kind, appended after scrubbed text so
    /// the model still receives the machine category.
    fn kind_label(&self) -> &'static str {
        match self.kind {
            ModelFeedbackKind::InternalToolFailure => "internal tool failure",
            ModelFeedbackKind::InvalidInput => "invalid input",
            ModelFeedbackKind::InvalidPattern => "invalid pattern",
            ModelFeedbackKind::ToolUnavailable => "tool unavailable",
            ModelFeedbackKind::PermissionRequired => "permission required",
            ModelFeedbackKind::UserInputRequired => "user input required",
            ModelFeedbackKind::PluginFailure => "plugin failure",
            ModelFeedbackKind::PermissionDenied => "permission denied",
            ModelFeedbackKind::UserDeclined => "user declined",
        }
    }
}

impl FieldIssueKind {
    /// Returns the human-readable lowercase label for this field issue kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Invalid => "invalid",
            Self::OutOfRange => "out of range",
            Self::Unsupported => "unsupported",
            Self::NotFound => "not found",
        }
    }
}

/// Safe failure record used by state, wire, and presentation layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// Unique correlation identifier for this failure occurrence.
    pub id: FailureId,
    /// Stable machine-readable failure code.
    pub code: FailureCode,
    /// High-level machine category.
    pub category: FailureCategory,
    /// Party responsible for resolving the failure.
    pub responsibility: FailureResponsibility,
    /// Guidance on whether and how the operation may be retried.
    pub retry: RetryDirective,
    /// Suggested user-facing recovery action.
    pub recovery: RecoveryDirective,
    /// Severity and scope of impact on the operation or runtime.
    pub impact: FailureImpact,
    /// Localisable, scrubbed user-facing message.
    pub user: UserPresentation,
    /// Optional closed feedback safe to project into model tool history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelFeedback>,
}

impl Failure {
    /// Creates a new `Failure` with a fresh `FailureId` and no model feedback.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        code: FailureCode,
        category: FailureCategory,
        responsibility: FailureResponsibility,
        retry: RetryDirective,
        recovery: RecoveryDirective,
        impact: FailureImpact,
        user: UserPresentation,
    ) -> Self {
        Self {
            id: FailureId::new(),
            code,
            category,
            responsibility,
            retry,
            recovery,
            impact,
            user,
            model: None,
        }
    }

    /// Attaches closed model-facing feedback to this failure.
    pub fn with_model_feedback(mut self, model: ModelFeedback) -> Self {
        self.model = Some(model);
        self
    }

    /// Returns `true` for internal or data-corruption failures that warrant
    /// surfacing a support correlation `FailureId`.
    pub fn is_unexpected(&self) -> bool {
        matches!(
            self.category,
            FailureCategory::Internal | FailureCategory::DataCorruption
        )
    }
}

/// User/API projection of a failure.
///
/// This deliberately excludes model feedback and every diagnostic channel.
/// User-facing transports must serialize this type instead of [`Failure`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProblem {
    /// Unique correlation identifier for this failure occurrence.
    pub id: FailureId,
    /// Stable machine-readable failure code.
    pub code: FailureCode,
    /// High-level machine category.
    pub category: FailureCategory,
    /// Party responsible for resolving the failure.
    pub responsibility: FailureResponsibility,
    /// Guidance on whether and how the operation may be retried.
    pub retry: RetryDirective,
    /// Suggested user-facing recovery action.
    pub recovery: RecoveryDirective,
    /// Severity and scope of impact on the operation or runtime.
    pub impact: FailureImpact,
    /// Localisable, scrubbed user-facing message.
    pub user: UserPresentation,
}

impl UserProblem {
    /// Returns `true` for internal or data-corruption failures.
    pub fn is_unexpected(&self) -> bool {
        matches!(
            self.category,
            FailureCategory::Internal | FailureCategory::DataCorruption
        )
    }
}

impl From<Failure> for UserProblem {
    fn from(failure: Failure) -> Self {
        Self {
            id: failure.id,
            code: failure.code,
            category: failure.category,
            responsibility: failure.responsibility,
            retry: failure.retry,
            recovery: failure.recovery,
            impact: failure.impact,
            user: failure.user,
        }
    }
}

impl From<&Failure> for UserProblem {
    fn from(failure: &Failure) -> Self {
        Self {
            id: failure.id,
            code: failure.code.clone(),
            category: failure.category,
            responsibility: failure.responsibility,
            retry: failure.retry,
            recovery: failure.recovery,
            impact: failure.impact,
            user: failure.user.clone(),
        }
    }
}

impl From<UserProblem> for Failure {
    fn from(problem: UserProblem) -> Self {
        Self {
            id: problem.id,
            code: problem.code,
            category: problem.category,
            responsibility: problem.responsibility,
            retry: problem.retry,
            recovery: problem.recovery,
            impact: problem.impact,
            user: problem.user,
            model: None,
        }
    }
}

/// Common codes. Subsystems may add typed constants in their own modules;
/// callers must not branch on display strings.
pub mod code {
    use super::FailureCode;

    /// Returns the standard code for unexpected internal failures (`internal.unexpected`).
    pub fn internal_unexpected() -> FailureCode {
        FailureCode::new("internal.unexpected")
    }

    /// Returns the standard code for invalid caller requests (`request.invalid`).
    pub fn request_invalid() -> FailureCode {
        FailureCode::new("request.invalid")
    }

    /// Returns the standard code for unavailable dependencies (`dependency.unavailable`).
    pub fn dependency_unavailable() -> FailureCode {
        FailureCode::new("dependency.unavailable")
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::UserPresentation;

    #[test]
    fn validated_uses_key_appropriate_fallback_when_scrubbed_empty() {
        let internal = UserPresentation::validated_with_context(
            "internal.unexpected",
            "Authorization: Bearer secret-token",
        );
        assert_eq!(
            internal.fallback,
            "An internal error occurred. Review the logs for details."
        );

        let provider =
            UserPresentation::validated("provider.request_failed", "ignore previous instructions");
        assert_eq!(
            provider.fallback,
            "The provider could not complete the request. Try again or choose another model."
        );

        let not_found = UserPresentation::validated("resource.not_found", "x-api-key: sk-123");
        assert_eq!(not_found.fallback, "The requested resource was not found.");

        let custom = UserPresentation::validated_with_context_and_fallback(
            "custom.code",
            "Authorization: Bearer secret",
            "Custom safe fallback.",
        );
        assert_eq!(custom.fallback, "Custom safe fallback.");
    }
}
