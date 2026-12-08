use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Visual severity for a non-interactive transcript notification.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionNotificationLevel {
    /// Neutral informational notice.
    #[default]
    Info,
    /// Positive completion or confirmation notice.
    Success,
    /// Non-fatal cautionary notice.
    Warning,
    /// Error or failure notice.
    Error,
}

impl InteractionNotificationLevel {
    /// Returns the canonical snake_case severity string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}
