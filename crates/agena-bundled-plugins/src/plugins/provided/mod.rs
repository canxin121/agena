//! Re-exports of the split built-in plugin implementation modules and tool
//! router aggregated by `agena-bundled-plugins`.

pub use agena_plugin_channels::{chat_channels, telegram};
pub use agena_plugin_core::{
    agent, bot, commands, companion, inline_ui, interaction, notifications, planning, provider,
    report, session, settings, team, workflow,
};
pub use agena_plugin_mcp::mcp;
pub use agena_plugin_providers::{chatgpt, claude, gemini, official_service, provider_api};
pub use agena_plugin_workspace::{cron, desktop, fs, lsp, shell, skills};
pub use agena_runtime_tools::tool::router;
