//! Managed Chrome runtime and interactive browser tools.

pub mod driver;
mod plugin;
pub mod runtime;

pub use plugin::BrowserSessionPool;
pub use plugin::{BROWSER_PLUGIN_ID, BrowserPlugin};
