//! Bundled SVG icons embedded once in `agena-plugin-support` so split plugin
//! crates do not duplicate assets or depend on relative manifest paths.

/// Raw SVG markup for the `agena.agent` plugin icon.
pub const AGENT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/agent.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.agent`.
pub fn agent() -> String {
    crate::plugin_metadata::icon(AGENT_SVG)
}

/// Raw SVG markup for the `agena.bot` plugin icon.
pub const BOT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/bot.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.bot`.
pub fn bot() -> String {
    crate::plugin_metadata::icon(BOT_SVG)
}

/// Raw SVG markup for the `agena.chatgpt` plugin icon.
pub const CHATGPT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/chatgpt.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.chatgpt`.
pub fn chatgpt() -> String {
    crate::plugin_metadata::icon(CHATGPT_SVG)
}

/// Raw SVG markup for the `agena.claude` plugin icon.
pub const CLAUDE_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/claude.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.claude`.
pub fn claude() -> String {
    crate::plugin_metadata::icon(CLAUDE_SVG)
}

/// Raw SVG markup for the `agena.commands` plugin icon.
pub const COMMANDS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/commands.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.commands`.
pub fn commands() -> String {
    crate::plugin_metadata::icon(COMMANDS_SVG)
}

/// Raw SVG markup for the `agena.companion` plugin icon.
pub const COMPANION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/companion.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.companion`.
pub fn companion() -> String {
    crate::plugin_metadata::icon(COMPANION_SVG)
}

/// Raw SVG markup for the `agena.cron` plugin icon.
pub const CRON_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/cron.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.cron`.
pub fn cron() -> String {
    crate::plugin_metadata::icon(CRON_SVG)
}

/// Raw SVG markup for the `agena.desktop` plugin icon.
pub const DESKTOP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/desktop.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.desktop`.
pub fn desktop() -> String {
    crate::plugin_metadata::icon(DESKTOP_SVG)
}

/// Raw SVG markup for the Discord chat-channel plugin icon.
pub const DISCORD_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/discord.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for the Discord channel plugin.
pub fn discord() -> String {
    crate::plugin_metadata::icon(DISCORD_SVG)
}

/// Raw SVG markup for the Feishu chat-channel plugin icon.
pub const FEISHU_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/feishu.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for the Feishu channel plugin.
pub fn feishu() -> String {
    crate::plugin_metadata::icon(FEISHU_SVG)
}

/// Raw SVG markup for the `agena.fs` plugin icon.
pub const FS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/fs.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.fs`.
pub fn fs() -> String {
    crate::plugin_metadata::icon(FS_SVG)
}

/// Raw SVG markup for the `agena.gemini` plugin icon.
pub const GEMINI_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/gemini.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.gemini`.
pub fn gemini() -> String {
    crate::plugin_metadata::icon(GEMINI_SVG)
}

/// Raw SVG markup for the `agena.inline_ui` plugin icon.
pub const INLINE_UI_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/inline_ui.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.inline_ui`.
pub fn inline_ui() -> String {
    crate::plugin_metadata::icon(INLINE_UI_SVG)
}

/// Raw SVG markup for the `agena.interaction` plugin icon.
pub const INTERACTION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/interaction.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.interaction`.
pub fn interaction() -> String {
    crate::plugin_metadata::icon(INTERACTION_SVG)
}

/// Raw SVG markup for the `agena.lsp` plugin icon.
pub const LSP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/lsp.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.lsp`.
pub fn lsp() -> String {
    crate::plugin_metadata::icon(LSP_SVG)
}

/// Raw SVG markup for the `agena.mcp` plugin icon.
pub const MCP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/mcp.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.mcp`.
pub fn mcp() -> String {
    crate::plugin_metadata::icon(MCP_SVG)
}

/// Raw SVG markup for the `agena.memory` plugin icon.
pub const MEMORY_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/memory.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.memory`.
pub fn memory() -> String {
    crate::plugin_metadata::icon(MEMORY_SVG)
}

/// Raw SVG markup for the `agena.notifications` plugin icon.
pub const NOTIFICATIONS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/notifications.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.notifications`.
pub fn notifications() -> String {
    crate::plugin_metadata::icon(NOTIFICATIONS_SVG)
}

/// Raw SVG markup for the `agena.plan` plugin icon.
pub const PLAN_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/plan.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.plan`.
pub fn plan() -> String {
    crate::plugin_metadata::icon(PLAN_SVG)
}

/// Raw SVG markup for the `agena.provider` plugin icon.
pub const PROVIDER_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/provider.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.provider`.
pub fn provider() -> String {
    crate::plugin_metadata::icon(PROVIDER_SVG)
}

/// Raw SVG markup for the `agena.report` plugin icon.
pub const REPORT_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/report.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.report`.
pub fn report() -> String {
    crate::plugin_metadata::icon(REPORT_SVG)
}

/// Raw SVG markup for the `agena.session` plugin icon.
pub const SESSION_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/session.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.session`.
pub fn session() -> String {
    crate::plugin_metadata::icon(SESSION_SVG)
}

/// Raw SVG markup for the `agena.settings` plugin icon.
pub const SETTINGS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/settings.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.settings`.
pub fn settings() -> String {
    crate::plugin_metadata::icon(SETTINGS_SVG)
}

/// Raw SVG markup for the `agena.shell` plugin icon.
pub const SHELL_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/shell.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.shell`.
pub fn shell() -> String {
    crate::plugin_metadata::icon(SHELL_SVG)
}

/// Raw SVG markup for the `agena.skills` plugin icon.
pub const SKILLS_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/skills.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.skills`.
pub fn skills() -> String {
    crate::plugin_metadata::icon(SKILLS_SVG)
}

/// Raw SVG markup for the Slack chat-channel plugin icon.
pub const SLACK_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/slack.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for the Slack channel plugin.
pub fn slack() -> String {
    crate::plugin_metadata::icon(SLACK_SVG)
}

/// Raw SVG markup for the `agena.team` plugin icon.
pub const TEAM_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/team.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.team`.
pub fn team() -> String {
    crate::plugin_metadata::icon(TEAM_SVG)
}

/// Raw SVG markup for the `agena.telegram` plugin icon.
pub const TELEGRAM_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/telegram.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.telegram`.
pub fn telegram() -> String {
    crate::plugin_metadata::icon(TELEGRAM_SVG)
}

/// Raw SVG markup for the `agena.web` plugin icon.
pub const WEB_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/web.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for `agena.web`.
pub fn web() -> String {
    crate::plugin_metadata::icon(WEB_SVG)
}

/// Raw SVG markup for the WhatsApp chat-channel plugin icon.
pub const WHATSAPP_SVG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/plugin-icons/whatsapp.svg"
));
/// Returns the `data:image/svg+xml;base64,...` icon URI for the WhatsApp channel plugin.
pub fn whatsapp() -> String {
    crate::plugin_metadata::icon(WHATSAPP_SVG)
}
