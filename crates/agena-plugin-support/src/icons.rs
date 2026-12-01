//! Bundled SVG icons embedded once in `agena-plugin-support` so split plugin
//! crates do not duplicate assets or depend on relative manifest paths.

pub const AGENT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/agent.svg"
));
pub fn agent() -> String {
    crate::plugin_metadata::icon(AGENT_SVG)
}

pub const BOT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/bot.svg"
));
pub fn bot() -> String {
    crate::plugin_metadata::icon(BOT_SVG)
}

pub const CHATGPT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/chatgpt.svg"
));
pub fn chatgpt() -> String {
    crate::plugin_metadata::icon(CHATGPT_SVG)
}

pub const CLAUDE_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/claude.svg"
));
pub fn claude() -> String {
    crate::plugin_metadata::icon(CLAUDE_SVG)
}

pub const COMMANDS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/commands.svg"
));
pub fn commands() -> String {
    crate::plugin_metadata::icon(COMMANDS_SVG)
}

pub const COMPANION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/companion.svg"
));
pub fn companion() -> String {
    crate::plugin_metadata::icon(COMPANION_SVG)
}

pub const CRON_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/cron.svg"
));
pub fn cron() -> String {
    crate::plugin_metadata::icon(CRON_SVG)
}

pub const DESKTOP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/desktop.svg"
));
pub fn desktop() -> String {
    crate::plugin_metadata::icon(DESKTOP_SVG)
}

pub const DISCORD_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/discord.svg"
));
pub fn discord() -> String {
    crate::plugin_metadata::icon(DISCORD_SVG)
}

pub const FEISHU_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/feishu.svg"
));
pub fn feishu() -> String {
    crate::plugin_metadata::icon(FEISHU_SVG)
}

pub const FS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/fs.svg"
));
pub fn fs() -> String {
    crate::plugin_metadata::icon(FS_SVG)
}

pub const GEMINI_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/gemini.svg"
));
pub fn gemini() -> String {
    crate::plugin_metadata::icon(GEMINI_SVG)
}

pub const INLINE_UI_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/inline_ui.svg"
));
pub fn inline_ui() -> String {
    crate::plugin_metadata::icon(INLINE_UI_SVG)
}

pub const INTERACTION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/interaction.svg"
));
pub fn interaction() -> String {
    crate::plugin_metadata::icon(INTERACTION_SVG)
}

pub const LSP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/lsp.svg"
));
pub fn lsp() -> String {
    crate::plugin_metadata::icon(LSP_SVG)
}

pub const MCP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/mcp.svg"
));
pub fn mcp() -> String {
    crate::plugin_metadata::icon(MCP_SVG)
}

pub const MEMORY_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/memory.svg"
));
pub fn memory() -> String {
    crate::plugin_metadata::icon(MEMORY_SVG)
}

pub const NOTIFICATIONS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/notifications.svg"
));
pub fn notifications() -> String {
    crate::plugin_metadata::icon(NOTIFICATIONS_SVG)
}

pub const PLAN_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/plan.svg"
));
pub fn plan() -> String {
    crate::plugin_metadata::icon(PLAN_SVG)
}

pub const PROVIDER_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/provider.svg"
));
pub fn provider() -> String {
    crate::plugin_metadata::icon(PROVIDER_SVG)
}

pub const REPORT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/report.svg"
));
pub fn report() -> String {
    crate::plugin_metadata::icon(REPORT_SVG)
}

pub const SESSION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/session.svg"
));
pub fn session() -> String {
    crate::plugin_metadata::icon(SESSION_SVG)
}

pub const SETTINGS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/settings.svg"
));
pub fn settings() -> String {
    crate::plugin_metadata::icon(SETTINGS_SVG)
}

pub const SHELL_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/shell.svg"
));
pub fn shell() -> String {
    crate::plugin_metadata::icon(SHELL_SVG)
}

pub const SKILLS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/skills.svg"
));
pub fn skills() -> String {
    crate::plugin_metadata::icon(SKILLS_SVG)
}

pub const SLACK_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/slack.svg"
));
pub fn slack() -> String {
    crate::plugin_metadata::icon(SLACK_SVG)
}

pub const TEAM_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/team.svg"
));
pub fn team() -> String {
    crate::plugin_metadata::icon(TEAM_SVG)
}

pub const TELEGRAM_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/telegram.svg"
));
pub fn telegram() -> String {
    crate::plugin_metadata::icon(TELEGRAM_SVG)
}

pub const WEB_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/web.svg"
));
pub fn web() -> String {
    crate::plugin_metadata::icon(WEB_SVG)
}

pub const WHATSAPP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/whatsapp.svg"
));
pub fn whatsapp() -> String {
    crate::plugin_metadata::icon(WHATSAPP_SVG)
}
