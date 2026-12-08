use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumString};

/// Semantic author role of a conversation message.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, AsRefStr, Display, EnumString,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    /// Message authored by a human user or external chat participant.
    User,
    /// Response authored by the AI model.
    Assistant,
    /// System instruction or host-injected boundary message.
    System,
    /// Result returned from a tool invocation.
    Tool,
}
