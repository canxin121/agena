//! Text rendering helpers for plugin workbench and schema editors.

mod config;
mod editor;
mod hooks;
mod plugin;

pub(crate) use self::{config::*, editor::*, hooks::*, plugin::*};

/// Public helper exports for pair editor labels and aggregated plugin diagnostics.
pub mod api {
    pub use super::config::{pair_editor_labels, plugin_all_diagnostics};
}
