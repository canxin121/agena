use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Cause that started a session execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionSource {
    /// Triggered by a new user message.
    #[default]
    User,
    /// Triggered by an explicit continuation request.
    Continue,
    /// Triggered by a prompt compaction run.
    Compaction,
    /// Resumed after a user permission reply.
    PermissionReply,
    /// Resumed after a structured user-input reply.
    UserInputReply,
}

/// Active phase of a session execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    /// Initializing the execution context.
    Starting,
    /// Assembling prompt inputs and selecting the model route.
    PreparingModel,
    /// Receiving streamed output from the model provider.
    StreamingModel,
    /// Running one or more requested tools.
    ExecutingTools,
    /// Paused waiting for a permission or user-input response.
    AwaitingInteraction,
    /// Cancellation has been requested and cleanup is in progress.
    Cancelling,
}

/// Stable category for a failed execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionFailureKind {
    /// Failure originated from the model provider or transport.
    Provider,
    /// Internal runtime or storage error.
    Internal,
    /// Interrupted because the host process restarted.
    ProcessRestart,
}

/// Terminal result of a session execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionOutcome {
    /// Execution finished normally.
    Completed,
    /// Execution was cancelled before completion.
    Cancelled,
    /// Execution failed with a structured user-facing problem.
    Failed { failure: agena_failure::UserProblem },
}
