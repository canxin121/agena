//! Static bundled-plugin factories owned by the plugin crate.

use std::sync::Arc;

pub use agena_runtime_tools::tool::*;

use crate::plugins::provided::{
    agent, bot, commands, cron, fs, interaction, lsp, mcp, notifications, planning, report,
    session, settings, shell, skills, team, telegram, tool_script,
};

pub fn commands_plugin_id() -> &'static str {
    commands::COMMANDS_PLUGIN_ID
}

pub fn new_commands_plugin() -> impl agena_plugin_host::sdk::Plugin {
    commands::CommandsPlugin
}

pub fn skills_plugin_id() -> &'static str {
    skills::SKILLS_PLUGIN_ID
}

pub fn new_skills_plugin() -> impl agena_plugin_host::sdk::Plugin {
    skills::SkillsPlugin::new()
}

pub fn new_skills_plugin_with_mcp(
    mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
) -> impl agena_plugin_host::sdk::Plugin {
    skills::SkillsPlugin::new_with_mcp(mcp_manager)
}

pub fn lsp_plugin_id() -> &'static str {
    "agena.lsp"
}

pub fn new_lsp_plugin() -> impl agena_plugin_host::sdk::Plugin {
    lsp::LspPlugin::new()
}

pub fn cron_plugin_id() -> &'static str {
    cron::CRON_PLUGIN_ID
}

pub fn new_cron_plugin() -> impl agena_plugin_host::sdk::Plugin {
    cron::CronPlugin::new()
}

pub fn tool_script_plugin_id() -> &'static str {
    tool_script::TOOL_SCRIPT_PLUGIN_ID
}

pub fn new_tool_script_plugin() -> impl agena_plugin_host::sdk::Plugin {
    tool_script::ToolScriptPlugin::default()
}

pub fn fs_plugin_id() -> &'static str {
    fs::FS_PLUGIN_ID
}

pub fn new_fs_plugin() -> impl agena_plugin_host::sdk::Plugin {
    fs::new_plugin()
}

pub fn settings_plugin_id() -> &'static str {
    settings::SETTINGS_PLUGIN_ID
}

pub fn new_settings_plugin() -> impl agena_plugin_host::sdk::Plugin {
    settings::SettingsPlugin::new()
}

pub fn shell_plugin_id() -> &'static str {
    shell::SHELL_PLUGIN_ID
}

pub fn new_shell_plugin() -> impl agena_plugin_host::sdk::Plugin {
    shell::new_plugin()
}

pub fn session_plugin_id() -> &'static str {
    session::SESSION_PLUGIN_ID
}

pub fn new_session_plugin() -> impl agena_plugin_host::sdk::Plugin {
    session::SessionPlugin::new()
}

pub fn provider_plugin_id() -> &'static str {
    crate::plugins::provided::provider::PROVIDER_PLUGIN_ID
}

pub fn new_provider_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::provider::ProviderPlugin::new()
}

pub fn interaction_plugin_id() -> &'static str {
    interaction::INTERACTION_PLUGIN_ID
}

pub fn new_interaction_plugin() -> impl agena_plugin_host::sdk::Plugin {
    interaction::InteractionPlugin::new()
}

pub fn notifications_plugin_id() -> &'static str {
    notifications::NOTIFICATIONS_PLUGIN_ID
}

pub fn new_notifications_plugin() -> impl agena_plugin_host::sdk::Plugin {
    notifications::NotificationsPlugin::new()
}

pub use notifications::NotificationSource;

pub fn new_notifications_plugin_with_source(
    source: Option<NotificationSource>,
) -> impl agena_plugin_host::sdk::Plugin {
    notifications::NotificationsPlugin::new().with_notifications(source)
}

pub fn plan_plugin_id() -> &'static str {
    planning::PLAN_PLUGIN_ID
}

pub fn new_plan_plugin() -> impl agena_plugin_host::sdk::Plugin {
    planning::PlanPlugin::new()
}

pub fn companion_plugin_id() -> &'static str {
    "agena.companion"
}
pub fn new_companion_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::companion::CompanionPlugin::new()
}

pub fn bot_plugin_id() -> &'static str {
    "agena.bot"
}

pub fn new_bot_plugin() -> impl agena_plugin_host::sdk::Plugin {
    bot::BotPlugin::new()
}

pub fn telegram_plugin_id() -> &'static str {
    telegram::TELEGRAM_PLUGIN_ID
}

pub fn new_telegram_plugin() -> impl agena_plugin_host::sdk::Plugin {
    telegram::TelegramPlugin::new()
}

pub fn agent_plugin_id() -> &'static str {
    agent::AGENT_PLUGIN_ID
}

pub fn new_agent_plugin() -> impl agena_plugin_host::sdk::Plugin {
    agent::AgentPlugin::new()
}

pub fn team_plugin_id() -> &'static str {
    team::TEAM_PLUGIN_ID
}

pub fn new_team_plugin() -> impl agena_plugin_host::sdk::Plugin {
    team::TeamPlugin::new()
}

pub fn report_plugin_id() -> &'static str {
    report::REPORT_PLUGIN_ID
}

pub fn new_report_plugin() -> impl agena_plugin_host::sdk::Plugin {
    report::ReportPlugin::new()
}

pub fn mcp_plugin_id() -> &'static str {
    crate::MCP_PLUGIN_ID
}

pub fn new_mcp_plugin(
    manager: Arc<agena_mcp_client::McpConnectionManager>,
) -> impl agena_plugin_host::sdk::Plugin {
    mcp::McpPlugin::new(manager)
}

pub fn web_plugin_id() -> &'static str {
    crate::web::WEB_PLUGIN_ID
}

pub fn new_web_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::web::WebPlugin::new()
}

pub fn browser_plugin_id() -> &'static str {
    crate::browser::BROWSER_PLUGIN_ID
}

pub fn new_browser_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::browser::BrowserPlugin::new()
}

pub use crate::browser::BrowserSessionPool;
pub use crate::plugins::provided::desktop::DesktopWindowPool;

pub(crate) fn new_desktop_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::desktop::DesktopPlugin::default()
}

pub(crate) use crate::plugins::provided::chat_channels::{CHAT_PLATFORM_PLUGINS, ChatChannel};

pub fn memory_plugin_id() -> &'static str {
    crate::memory::MEMORY_PLUGIN_ID
}

pub fn new_memory_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::memory::MemoryPlugin::new()
}

pub fn chatgpt_plugin_id() -> &'static str {
    crate::plugins::provided::chatgpt::CHATGPT_PLUGIN_ID
}

pub fn new_chatgpt_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::chatgpt::ChatGptToolsPlugin::new()
}

pub fn gemini_plugin_id() -> &'static str {
    crate::plugins::provided::gemini::GEMINI_PLUGIN_ID
}

pub fn new_gemini_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::gemini::GeminiToolsPlugin::new()
}

pub fn claude_plugin_id() -> &'static str {
    crate::plugins::provided::claude::CLAUDE_PLUGIN_ID
}

pub fn new_claude_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::claude::ClaudeToolsPlugin::new()
}

pub fn inline_ui_plugin_id() -> &'static str {
    crate::plugins::provided::inline_ui::INLINE_UI_PLUGIN_ID
}
pub fn new_inline_ui_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::inline_ui::InlineUiPlugin::new()
}
