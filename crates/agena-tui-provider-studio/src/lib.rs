//! Presentation and editing helpers for the Provider Studio.

mod auth;

pub use auth::*;
pub mod provider_model_helpers;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Field of a provider model configuration.
pub enum ProviderModelConfigField {
    ModelId,
    Enabled,
    NativeCompaction,
    AgenaToolMode,
    DisplayName,
    Lifecycle,
    ContextWindowTokens,
    MaxInputTokens,
    MaxOutputTokens,
    Features,
    InputModalities,
    OutputModalities,
    ThinkingModes,
    SpeedModes,
    Description,
}
