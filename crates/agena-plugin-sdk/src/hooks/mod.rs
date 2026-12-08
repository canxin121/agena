//! Strongly-typed hook input, patch, and invocation structures.
//!
//! Plugin authors write against these types when implementing [`crate::Plugin`]
//! methods or `#[hook(...)]` handlers; the host serializes them as JSON-RPC
//! parameters and results across every transport.
//!
//! ## Submodules
//!
//! - [`tool`] — `tool.before`, `tool.after`, `tool.render`, `tool.failure`,
//!   `tool.definition`, `tool.invoke`, and streaming tool frames.
//! - [`chat`] — `chat.message`, `chat.messages`, `chat.params`, `chat.headers`,
//!   and `chat.system` (including ACP system-prompt append).
//! - [`agent`] — `agent.stop` (including ACP follow-up turns) and `agent.cancel`.
//! - [`lifecycle`] — model request, compaction, subagent, and permission-request
//!   interception hooks (including ACP compaction/subagent/permission guards).
//! - [`session`] — `run.pre`, `run.post`, `session.start`, and `session.end`.
//! - [`command`] — plugin command invocation context/results and `shell.before`/`shell.after`.
//! - [`shell`] — `shell.env` environment variable overrides.
//! - [`prompt`] — `prompt.submit` inspection and rewrite hooks.
//! - [`provider`] — `provider.list` provider catalog augmentation.
//! - [`config`] — `config.resolved` configuration merge hooks.
//! - [`notification`] — `notification` broadcasts and attention lifecycle types.
//! - [`event`] — runtime event envelopes and wire-safe [`EventFilter`].

/// Agent lifecycle and execution hook payloads.
pub mod agent;
/// Chat message and conversation hook payloads.
pub mod chat;
/// Slash command execution hook payloads.
pub mod command;
/// Configuration change hook payloads.
pub mod config;
/// Generic event bus hook payloads.
pub mod event;
/// Plugin and runtime lifecycle hook payloads.
pub mod lifecycle;
/// User notification hook payloads.
pub mod notification;
/// Prompt construction and mutation hook payloads.
pub mod prompt;
/// Model provider request and response hook payloads.
pub mod provider;
/// Session lifecycle and state hook payloads.
pub mod session;
/// Shell command execution hook payloads.
pub mod shell;
/// Tool invocation and result hook payloads.
pub mod tool;

pub use agent::*;
pub use chat::*;
pub use command::*;
pub use config::*;
pub use event::*;
pub use lifecycle::*;
pub use notification::*;
pub use prompt::*;
pub use provider::*;
pub use session::*;
pub use shell::*;
pub use tool::*;

/// Conversion into a hook output type.
pub trait IntoHookOutput<T> {
    /// Convert `self` into the expected hook return type `T`.
    fn into_hook_output(self) -> crate::Result<T>;
}

impl<T> IntoHookOutput<Option<T>> for Option<T> {
    fn into_hook_output(self) -> crate::Result<Option<T>> {
        Ok(self)
    }
}

impl<T> IntoHookOutput<Option<T>> for T {
    fn into_hook_output(self) -> crate::Result<Option<T>> {
        Ok(Some(self))
    }
}

impl<T, E> IntoHookOutput<Option<T>> for std::result::Result<Option<T>, E>
where
    E: Into<crate::PluginError>,
{
    fn into_hook_output(self) -> crate::Result<Option<T>> {
        self.map_err(Into::into)
    }
}

impl<T, E> IntoHookOutput<Option<T>> for std::result::Result<T, E>
where
    E: Into<crate::PluginError>,
{
    fn into_hook_output(self) -> crate::Result<Option<T>> {
        self.map(Some).map_err(Into::into)
    }
}

impl IntoHookOutput<()> for () {
    fn into_hook_output(self) -> crate::Result<()> {
        Ok(())
    }
}

impl<E> IntoHookOutput<()> for std::result::Result<(), E>
where
    E: Into<crate::PluginError>,
{
    fn into_hook_output(self) -> crate::Result<()> {
        self.map_err(Into::into)
    }
}
