//! Facts and independent version domains of the session kernel.
//!
//! These values describe committed facts. They confer no write authority;
//! attempt capabilities are issued by storage after checking current ownership.

use serde::{Deserialize, Serialize};

/// Error returned when a kernel identifier or version number is non-positive or overflows `i64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("kernel identity/version must be positive and fit a SQLite integer")]
pub struct InvalidKernelNumber;

macro_rules! positive_number {
    ($($name:ident),+ $(,)?) => {$ (
        /// Positive SQLite-compatible session kernel identifier or version counter.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "i64", into = "i64")]
        pub struct $name(i64);

        impl $name {
            /// Return the underlying positive `i64` value.
            pub const fn get(self) -> i64 { self.0 }
        }
        impl TryFrom<i64> for $name {
            type Error = InvalidKernelNumber;
            fn try_from(value: i64) -> Result<Self, Self::Error> {
                if value > 0 { Ok(Self(value)) } else { Err(InvalidKernelNumber) }
            }
        }
        impl From<$name> for i64 {
            fn from(value: $name) -> Self { value.0 }
        }
    )+};
}

positive_number!(
    SessionId,
    EntryId,
    SegmentId,
    RoundId,
    ToolId,
    InteractionId
);
positive_number!(
    AttemptGeneration,
    EntryRevision,
    MetadataVersion,
    MembershipGeneration,
    CommitSequence
);

macro_rules! version_number {
    ($($name:ident),+ $(,)?) => {$ (
        impl $name {
            /// Initial version value (`1`).
            pub const INITIAL: Self = Self(1);
            /// Return the next strictly greater version number, or [`InvalidKernelNumber`] on overflow.
            pub fn next(self) -> Result<Self, InvalidKernelNumber> {
                self.0.checked_add(1).map(Self).ok_or(InvalidKernelNumber)
            }
        }
    )+};
}
version_number!(
    AttemptGeneration,
    EntryRevision,
    MetadataVersion,
    MembershipGeneration,
    CommitSequence
);

/// One actual transaction sequence plus its command ordinal. Idempotent
/// replays retain this position even after a new server epoch starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CommitPosition {
    pub sequence: CommitSequence,
    pub ordinal: u32,
}

/// Durable execution phase of a kernel run attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    /// Queued and waiting to be claimed by a runtime worker.
    Queued,
    /// Currently executing.
    Running,
    /// Completed successfully.
    Succeeded,
    /// Terminated with an error.
    Failed,
    /// Cancelled by the user or supervisor.
    Cancelled,
    /// Interrupted by a process restart or crash recovery.
    Interrupted,
}

impl ExecutionPhase {
    /// Return `true` when this phase is terminal (not `Queued` or `Running`).
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// Process-local supervision observed alongside a durable attempt outcome.
/// Settled concerns this exact attempt's provider/tool driver, post-run hooks
/// direct agent bookkeeping and accepted cancellation callbacks. It does not
/// wait for detached background work,
/// descendants, title generation, or the whole session to become idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionAttemptSettlement {
    /// The attempt is queued or running.
    Pending,
    /// A terminal decision is durable, but its effect owner is still retiring.
    Terminal,
    /// The current kernel's owners have finished retiring this terminal attempt.
    Settled,
    /// The attempt belonged to another kernel epoch. Recovery is not evidence
    /// that its former process completed post-run hooks or normal settlement.
    Recovered,
    /// A later generation owns the execution. This does not assert that the
    /// older supervisor has finished its own settlement.
    Superseded,
}

/// Whether a state transition mutated the execution state or was an idempotent no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionEffect {
    /// The transition updated the stored phase.
    Changed,
    /// The requested terminal phase was already recorded for this generation.
    Unchanged,
}

/// Error returned when an [`ExecutionState`] transition violates generation or phase invariants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    /// The caller's attempt generation has already been superseded by a retry.
    #[error("attempt generation has been superseded")]
    StaleAttempt,
    /// The current execution phase does not permit the requested transition.
    #[error("execution is not in a state which permits this operation")]
    Conflict,
    /// Incrementing the attempt generation overflowed the kernel integer range.
    #[error(transparent)]
    Exhausted(#[from] InvalidKernelNumber),
}

/// The current generation and the execution's one authoritative decision.
/// Historical attempt outcomes are separately immutable records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionState {
    generation: AttemptGeneration,
    phase: ExecutionPhase,
}

impl Default for ExecutionState {
    fn default() -> Self {
        Self {
            generation: AttemptGeneration::INITIAL,
            phase: ExecutionPhase::Queued,
        }
    }
}

impl ExecutionState {
    /// Reconstruct an execution state from a persisted generation and phase.
    pub fn from_stored(generation: AttemptGeneration, phase: ExecutionPhase) -> Self {
        Self { generation, phase }
    }
    /// Return the current attempt generation.
    pub fn generation(self) -> AttemptGeneration {
        self.generation
    }
    /// Return the current execution phase.
    pub fn phase(self) -> ExecutionPhase {
        self.phase
    }

    /// Verify that `generation` is current and the execution is in [`ExecutionPhase::Running`].
    pub fn check_running(self, generation: AttemptGeneration) -> Result<(), TransitionError> {
        if generation != self.generation {
            return Err(TransitionError::StaleAttempt);
        }
        if self.phase != ExecutionPhase::Running {
            return Err(TransitionError::Conflict);
        }
        Ok(())
    }

    /// Transition a `Queued` execution to `Running`.
    pub fn claim(&mut self) -> Result<(), TransitionError> {
        if self.phase != ExecutionPhase::Queued {
            return Err(TransitionError::Conflict);
        }
        self.phase = ExecutionPhase::Running;
        Ok(())
    }

    /// Same terminal decision is idempotent within the same generation.
    /// A different decision, including a late success after cancel, conflicts.
    pub fn finish(
        &mut self,
        generation: AttemptGeneration,
        phase: ExecutionPhase,
    ) -> Result<TransitionEffect, TransitionError> {
        if generation != self.generation {
            return Err(TransitionError::StaleAttempt);
        }
        if !phase.is_terminal() {
            return Err(TransitionError::Conflict);
        }
        if self.phase == phase {
            return Ok(TransitionEffect::Unchanged);
        }
        if self.phase.is_terminal() {
            return Err(TransitionError::Conflict);
        }
        if self.phase == ExecutionPhase::Queued
            && !matches!(
                phase,
                ExecutionPhase::Cancelled | ExecutionPhase::Interrupted
            )
        {
            return Err(TransitionError::Conflict);
        }
        self.phase = phase;
        Ok(TransitionEffect::Changed)
    }

    /// Advance a terminal execution to a new `Queued` attempt generation.
    pub fn retry(&mut self) -> Result<AttemptGeneration, TransitionError> {
        if !self.phase.is_terminal() {
            return Err(TransitionError::Conflict);
        }
        let generation = self.generation.next()?;
        self.generation = generation;
        self.phase = ExecutionPhase::Queued;
        Ok(generation)
    }
}

/// Independent capture and process outcomes allow a successful process exit
/// to coexist with interrupted log capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    Open,
    Complete,
    Interrupted,
}

/// Lifecycle phase of a single tool invocation within a kernel run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPhase {
    /// Tool invocation is being validated or authorized.
    Preparing,
    /// Tool is actively executing.
    Running,
    /// Tool finished successfully.
    Succeeded,
    /// Tool failed with an error or denial.
    Failed,
    /// Tool was cancelled before completion.
    Cancelled,
    /// Tool was interrupted by process termination or recovery.
    Interrupted,
}

/// The provider may report work it performs itself. That lifecycle is a
/// transcript fact, and never a request for the local tool executor to run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecutionKind {
    Runtime,
    ProviderHosted,
}

/// Lifecycle phase of a single model provider round within a kernel run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRoundPhase {
    /// Provider request is in flight or streaming.
    Running,
    /// Provider round completed normally.
    Succeeded,
    /// Provider round failed with an error.
    Failed,
    /// Provider round was interrupted before finishing.
    Interrupted,
}

/// Committed user decision resolving a pending kernel interaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum InteractionDecision {
    /// Permission prompt reply paired with the resolved allow/deny boolean.
    Permission {
        reply: crate::PermissionReply,
        allowed: bool,
    },
    /// Structured user-input answer payload.
    Input(String),
    /// Interaction was cancelled without a reply.
    Cancel,
}
