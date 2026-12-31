//! Static bundled-plugin factories owned by the plugin crate.

use std::sync::Arc;

pub use agena_runtime_tools::tool::*;

use crate::plugins::provided::{
    agent, bot, commands, cron, fs, interaction, lsp, mcp, notifications, planning, report,
    session, settings, shell, skills, team, telegram,
};

/// Returns the canonical plugin ID for the bundled slash-commands plugin (`agena.commands`).
pub fn commands_plugin_id() -> &'static str {
    commands::COMMANDS_PLUGIN_ID
}

/// Constructs a new instance of the bundled slash-commands plugin.
pub fn new_commands_plugin() -> impl agena_plugin_host::sdk::Plugin {
    commands::CommandsPlugin
}

/// Returns the canonical plugin ID for the bundled skills plugin (`agena.skills`).
pub fn skills_plugin_id() -> &'static str {
    skills::SKILLS_PLUGIN_ID
}

/// Constructs a new instance of the bundled skills plugin without an MCP manager.
pub fn new_skills_plugin() -> impl agena_plugin_host::sdk::Plugin {
    skills::SkillsPlugin::new()
}

/// Constructs a new instance of the bundled skills plugin wired to an optional MCP connection manager.
pub fn new_skills_plugin_with_mcp(
    mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
) -> impl agena_plugin_host::sdk::Plugin {
    skills::SkillsPlugin::new_with_mcp(mcp_manager)
}

/// Returns the canonical plugin ID for the bundled LSP plugin (`agena.lsp`).
pub fn lsp_plugin_id() -> &'static str {
    "agena.lsp"
}

/// Constructs a new instance of the bundled Language Server Protocol plugin.
pub fn new_lsp_plugin() -> impl agena_plugin_host::sdk::Plugin {
    lsp::LspPlugin::new()
}

/// Returns the canonical plugin ID for the bundled cron scheduler plugin (`agena.cron`).
pub fn cron_plugin_id() -> &'static str {
    cron::CRON_PLUGIN_ID
}

/// Constructs a new instance of the bundled cron scheduler plugin.
pub fn new_cron_plugin() -> impl agena_plugin_host::sdk::Plugin {
    cron::CronPlugin::new()
}

/// Returns the canonical plugin ID for the bundled filesystem plugin (`agena.fs`).
pub fn fs_plugin_id() -> &'static str {
    fs::FS_PLUGIN_ID
}

/// Constructs a new instance of the bundled filesystem plugin.
pub fn new_fs_plugin() -> impl agena_plugin_host::sdk::Plugin {
    fs::new_plugin()
}

/// Returns the canonical plugin ID for the bundled settings plugin (`agena.settings`).
pub fn settings_plugin_id() -> &'static str {
    settings::SETTINGS_PLUGIN_ID
}

/// Constructs a new instance of the bundled settings plugin.
pub fn new_settings_plugin() -> impl agena_plugin_host::sdk::Plugin {
    settings::SettingsPlugin::new()
}

/// Returns the canonical plugin ID for the bundled shell execution plugin (`agena.shell`).
pub fn shell_plugin_id() -> &'static str {
    shell::SHELL_PLUGIN_ID
}

/// Constructs a new instance of the bundled shell execution plugin.
pub fn new_shell_plugin() -> impl agena_plugin_host::sdk::Plugin {
    shell::new_plugin()
}

/// Returns the canonical plugin ID for the bundled session management plugin (`agena.session`).
pub fn session_plugin_id() -> &'static str {
    session::SESSION_PLUGIN_ID
}

/// Constructs a new instance of the bundled session management plugin.
pub fn new_session_plugin() -> impl agena_plugin_host::sdk::Plugin {
    session::SessionPlugin::new()
}

/// Returns the canonical plugin ID for the bundled provider catalog plugin (`agena.provider`).
pub fn provider_plugin_id() -> &'static str {
    crate::plugins::provided::provider::PROVIDER_PLUGIN_ID
}

/// Constructs a new instance of the bundled provider catalog plugin.
pub fn new_provider_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::provider::ProviderPlugin::new()
}

/// Returns the canonical plugin ID for the bundled user-interaction plugin (`agena.interaction`).
pub fn interaction_plugin_id() -> &'static str {
    interaction::INTERACTION_PLUGIN_ID
}

/// Constructs a new instance of the bundled user-interaction plugin.
pub fn new_interaction_plugin() -> impl agena_plugin_host::sdk::Plugin {
    interaction::InteractionPlugin::new()
}

/// Returns the canonical plugin ID for the bundled notifications plugin (`agena.notifications`).
pub fn notifications_plugin_id() -> &'static str {
    notifications::NOTIFICATIONS_PLUGIN_ID
}

/// Constructs a new instance of the bundled notifications plugin without an external notification source.
pub fn new_notifications_plugin() -> impl agena_plugin_host::sdk::Plugin {
    notifications::NotificationsPlugin::new()
}

pub use notifications::{BackgroundProcessProbe, NotificationSource};

/// Constructs a new instance of the bundled notifications plugin with an optional live notification source.
pub fn new_notifications_plugin_with_source(
    source: Option<NotificationSource>,
) -> impl agena_plugin_host::sdk::Plugin {
    notifications::NotificationsPlugin::new().with_notifications(source)
}

/// Returns the canonical plugin ID for the bundled planning plugin (`agena.plan`).
pub fn plan_plugin_id() -> &'static str {
    planning::PLAN_PLUGIN_ID
}

/// Constructs a new instance of the bundled planning plugin.
pub fn new_plan_plugin() -> impl agena_plugin_host::sdk::Plugin {
    planning::PlanPlugin::new()
}

/// Returns the canonical plugin ID for the bundled companion plugin (`agena.companion`).
pub fn companion_plugin_id() -> &'static str {
    "agena.companion"
}

/// Constructs a new instance of the bundled companion plugin.
pub fn new_companion_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::companion::CompanionPlugin::new()
}

/// Returns the canonical plugin ID for the bundled bot management plugin (`agena.bot`).
pub fn bot_plugin_id() -> &'static str {
    "agena.bot"
}

/// Constructs a new instance of the bundled bot management plugin.
pub fn new_bot_plugin() -> impl agena_plugin_host::sdk::Plugin {
    bot::BotPlugin::new()
}

/// Returns the canonical plugin ID for the bundled Telegram channel plugin (`agena.telegram`).
pub fn telegram_plugin_id() -> &'static str {
    telegram::TELEGRAM_PLUGIN_ID
}

/// Constructs a new instance of the bundled Telegram channel plugin.
pub fn new_telegram_plugin() -> impl agena_plugin_host::sdk::Plugin {
    telegram::TelegramPlugin::new()
}

/// Returns the canonical plugin ID for the bundled sub-agent plugin (`agena.agent`).
pub fn agent_plugin_id() -> &'static str {
    agent::AGENT_PLUGIN_ID
}

/// Constructs a new instance of the bundled sub-agent plugin.
pub fn new_agent_plugin() -> impl agena_plugin_host::sdk::Plugin {
    agent::AgentPlugin::new()
}

/// Returns the canonical plugin ID for the bundled team orchestration plugin (`agena.team`).
pub fn team_plugin_id() -> &'static str {
    team::TEAM_PLUGIN_ID
}

/// Constructs a new instance of the bundled team orchestration plugin.
pub fn new_team_plugin() -> impl agena_plugin_host::sdk::Plugin {
    team::TeamPlugin::new()
}

/// Returns the canonical plugin ID for the bundled report plugin (`agena.report`).
pub fn report_plugin_id() -> &'static str {
    report::REPORT_PLUGIN_ID
}

/// Constructs a new instance of the bundled report plugin.
pub fn new_report_plugin() -> impl agena_plugin_host::sdk::Plugin {
    report::ReportPlugin::new()
}

/// Returns the canonical plugin ID for the bundled MCP bridge plugin (`agena.mcp`).
pub fn mcp_plugin_id() -> &'static str {
    crate::MCP_PLUGIN_ID
}

/// Constructs a new instance of the bundled MCP bridge plugin backed by `manager`.
pub fn new_mcp_plugin(
    manager: Arc<agena_mcp_client::McpConnectionManager>,
) -> impl agena_plugin_host::sdk::Plugin {
    mcp::McpPlugin::new(manager)
}

/// Returns the canonical plugin ID for the bundled web research plugin (`agena.web`).
pub fn web_plugin_id() -> &'static str {
    crate::web::WEB_PLUGIN_ID
}

/// Constructs a new instance of the bundled web research plugin.
pub fn new_web_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::web::WebPlugin::new()
}

/// Constructs a bundled web research plugin sharing `agena.browser`'s managed Chrome pool.
pub fn new_web_plugin_with_browser(
    browser: BrowserSessionPool,
) -> impl agena_plugin_host::sdk::Plugin {
    crate::web::WebPlugin::with_browser(browser)
}

/// Returns the canonical plugin ID for the bundled interactive browser plugin (`agena.browser`).
pub fn browser_plugin_id() -> &'static str {
    crate::browser::BROWSER_PLUGIN_ID
}

/// Constructs a new instance of the bundled interactive browser plugin.
pub fn new_browser_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::browser::BrowserPlugin::new()
}

pub use crate::browser::BrowserSessionPool;
pub use crate::plugins::provided::desktop::DesktopWindowPool;

pub(crate) fn new_desktop_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::desktop::DesktopPlugin::default()
}

pub(crate) use crate::plugins::provided::chat_channels::{CHAT_PLATFORM_PLUGINS, ChatChannel};

/// Returns the canonical plugin ID for the bundled durable memory plugin (`agena.memory`).
pub fn memory_plugin_id() -> &'static str {
    crate::memory::MEMORY_PLUGIN_ID
}

/// Constructs a new instance of the bundled durable memory plugin.
pub fn new_memory_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::memory::MemoryPlugin::new()
}

/// Returns the canonical plugin ID for the bundled ChatGPT provider tools plugin.
pub fn chatgpt_plugin_id() -> &'static str {
    crate::plugins::provided::chatgpt::CHATGPT_PLUGIN_ID
}

/// Constructs a new instance of the bundled ChatGPT provider tools plugin.
pub fn new_chatgpt_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::chatgpt::ChatGptToolsPlugin::new()
}

/// Returns the canonical plugin ID for the bundled Gemini provider tools plugin.
pub fn gemini_plugin_id() -> &'static str {
    crate::plugins::provided::gemini::GEMINI_PLUGIN_ID
}

/// Constructs a new instance of the bundled Gemini provider tools plugin.
pub fn new_gemini_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::gemini::GeminiToolsPlugin::new()
}

/// Returns the canonical plugin ID for the bundled Claude provider tools plugin.
pub fn claude_plugin_id() -> &'static str {
    crate::plugins::provided::claude::CLAUDE_PLUGIN_ID
}

/// Constructs a new instance of the bundled Claude provider tools plugin.
pub fn new_claude_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::claude::ClaudeToolsPlugin::new()
}

/// Returns the canonical plugin ID for the bundled inline-UI plugin (`agena.inline_ui`).
pub fn inline_ui_plugin_id() -> &'static str {
    crate::plugins::provided::inline_ui::INLINE_UI_PLUGIN_ID
}

/// Constructs a new instance of the bundled inline-UI plugin.
pub fn new_inline_ui_plugin() -> impl agena_plugin_host::sdk::Plugin {
    crate::plugins::provided::inline_ui::InlineUiPlugin::new()
}
