//! Typed execution lifecycle state machine.
//!
//! This value is intentionally independent of session storage and execution
//! orchestration. The session layer owns when transitions are requested; the
//! domain layer owns which transitions are valid.

use crate::{ExecutionId, ExecutionOutcome, ExecutionPhase};

#[derive(Debug, Clone, PartialEq, Eq)]
/// Lifecycle state machine of a model execution.
pub enum ExecutionLifecycle {
    /// Execution is currently in progress at the given phase.
    Active {
        execution_id: ExecutionId,
        phase: ExecutionPhase,
    },
    /// Execution has reached a terminal outcome.
    Terminal {
        execution_id: ExecutionId,
        outcome: ExecutionOutcome,
    },
}

impl ExecutionLifecycle {
    /// Begin a new active execution lifecycle in [`ExecutionPhase::Starting`].
    pub fn start(execution_id: ExecutionId) -> Self {
        Self::Active {
            execution_id,
            phase: ExecutionPhase::Starting,
        }
    }

    /// Return the identifier of the tracked execution.
    pub fn execution_id(&self) -> ExecutionId {
        match self {
            Self::Active { execution_id, .. } | Self::Terminal { execution_id, .. } => {
                *execution_id
            }
        }
    }

    /// Advance an active execution to `phase`, returning an error if terminal or disallowed.
    pub fn transition(&mut self, phase: ExecutionPhase) -> Result<(), ExecutionTransitionError> {
        let Self::Active {
            execution_id,
            phase: current,
        } = self
        else {
            return Err(ExecutionTransitionError::AlreadyTerminal);
        };
        if !phase_transition_allowed(*current, phase) {
            return Err(ExecutionTransitionError::InvalidPhase {
                from: *current,
                to: phase,
            });
        }
        *self = Self::Active {
            execution_id: *execution_id,
            phase,
        };
        Ok(())
    }

    /// Transition an active execution to its terminal [`ExecutionOutcome`].
    pub fn finish(&mut self, outcome: ExecutionOutcome) -> Result<(), ExecutionTransitionError> {
        let Self::Active { execution_id, .. } = self else {
            return Err(ExecutionTransitionError::AlreadyTerminal);
        };
        *self = Self::Terminal {
            execution_id: *execution_id,
            outcome,
        };
        Ok(())
    }
}

fn phase_transition_allowed(from: ExecutionPhase, to: ExecutionPhase) -> bool {
    from == to
        || matches!(
            (from, to),
            (ExecutionPhase::Starting, ExecutionPhase::PreparingModel)
                | (ExecutionPhase::Starting, ExecutionPhase::ExecutingTools)
                | (
                    ExecutionPhase::Starting,
                    ExecutionPhase::AwaitingInteraction
                )
                | (ExecutionPhase::Starting, ExecutionPhase::Cancelling)
                | (
                    ExecutionPhase::PreparingModel,
                    ExecutionPhase::StreamingModel
                )
                | (ExecutionPhase::PreparingModel, ExecutionPhase::Cancelling)
                | (
                    ExecutionPhase::StreamingModel,
                    ExecutionPhase::ExecutingTools
                )
                | (
                    ExecutionPhase::StreamingModel,
                    ExecutionPhase::PreparingModel
                )
                | (ExecutionPhase::StreamingModel, ExecutionPhase::Cancelling)
                | (
                    ExecutionPhase::ExecutingTools,
                    ExecutionPhase::PreparingModel
                )
                | (ExecutionPhase::ExecutingTools, ExecutionPhase::Cancelling)
                | (
                    ExecutionPhase::ExecutingTools,
                    ExecutionPhase::AwaitingInteraction
                )
                | (
                    ExecutionPhase::AwaitingInteraction,
                    ExecutionPhase::ExecutingTools
                )
                | (
                    ExecutionPhase::AwaitingInteraction,
                    ExecutionPhase::PreparingModel
                )
                | (
                    ExecutionPhase::AwaitingInteraction,
                    ExecutionPhase::Cancelling
                )
        )
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
/// Error for an invalid execution lifecycle transition.
pub enum ExecutionTransitionError {
    #[error("execution is already terminal")]
    AlreadyTerminal,
    #[error("invalid execution phase transition: {from:?} -> {to:?}")]
    InvalidPhase {
        from: ExecutionPhase,
        to: ExecutionPhase,
    },
}
