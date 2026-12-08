use serde::{Deserialize, Serialize};

/// Structured error information attached to an operation or tool result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationError {
    pub failure: agena_failure::Failure,
}

impl OperationError {
    /// Returns the fallback human-readable error message.
    pub fn user_message(&self) -> &str {
        self.failure.user.fallback.as_str()
    }

    /// Returns the model-facing feedback message, if one is attached.
    pub fn model_message(&self) -> Option<String> {
        self.failure
            .model
            .as_ref()
            .map(|feedback| feedback.message())
    }
}
