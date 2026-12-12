//! Plugin source resolution.
//!
//! Every plugin reaches the host through `plugins.list.<id>`. Bundled plugins
//! are just one source that contributes ordinary static package entries before
//! user configuration is applied.

use std::collections::BTreeMap;
use std::sync::Arc;

use agena_plugin_host::{ConfiguredPlugin, StaticPluginRegistration, sdk::Plugin};

fn plugin_key(value: &str) -> agena_plugin_host::PluginKey {
    value.parse().expect("static plugin key")
}

fn static_entry(config: serde_json::Value) -> ConfiguredPlugin {
    ConfiguredPlugin::static_settings(config)
}

/// Returns the default `plugins.list` configuration entries for every bundled
/// plugin, keyed by canonical plugin ID.
///
/// Each entry starts with `null` settings so user configuration can layer
/// overrides or disable individual built-in plugins cleanly.
pub fn bundled_plugin_entries() -> BTreeMap<String, ConfiguredPlugin> {
    let mut entries = BTreeMap::from([
        (
            crate::tool::inline_ui_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::chatgpt_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::gemini_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::claude_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::commands_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::skills_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::lsp_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::cron_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::fs_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::settings_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::shell_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::session_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::provider_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::interaction_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::notifications_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::plan_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::agent_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::team_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::bot_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::telegram_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::companion_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::report_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::web_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::browser_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::plugins::provided::desktop::DESKTOP_PLUGIN_ID.into(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::memory_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
        (
            crate::tool::mcp_plugin_id().to_string(),
            static_entry(serde_json::Value::Null),
        ),
    ]);
    for platform in crate::tool::CHAT_PLATFORM_PLUGINS {
        entries.insert(
            platform.plugin_id().into(),
            static_entry(serde_json::Value::Null),
        );
    }
    entries
}

fn localized_static_plugin<P: Plugin>(
    key: agena_plugin_host::PluginKey,
    plugin: P,
) -> StaticPluginRegistration {
    StaticPluginRegistration::new_with_manifest_transform(
        key,
        plugin,
        agena_plugin_support::plugin_tool_docs::localize_bundled_plugin_manifest,
    )
}

/// Builds the complete set of localized `StaticPluginRegistration` instances
/// for all bundled plugins.
///
/// Conditional plugins such as `agena.mcp` are included only when their
/// required runtime dependency (`mcp_manager`) is provided. Browser and desktop
/// pools are wired directly into their respective plugin handles.
pub fn static_plugin_registrations(
    mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
    notification_source: Option<crate::tool::NotificationSource>,
    browser: crate::tool::BrowserSessionPool,
    desktop: crate::tool::DesktopWindowPool,
) -> Vec<StaticPluginRegistration> {
    let mut registrations = vec![
        localized_static_plugin(
            plugin_key(crate::tool::inline_ui_plugin_id()),
            crate::tool::new_inline_ui_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::chatgpt_plugin_id()),
            crate::tool::new_chatgpt_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::gemini_plugin_id()),
            crate::tool::new_gemini_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::claude_plugin_id()),
            crate::tool::new_claude_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::commands_plugin_id()),
            crate::tool::new_commands_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::skills_plugin_id()),
            crate::tool::new_skills_plugin_with_mcp(mcp_manager.clone()),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::lsp_plugin_id()),
            crate::tool::new_lsp_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::cron_plugin_id()),
            crate::tool::new_cron_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::fs_plugin_id()),
            crate::tool::new_fs_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::settings_plugin_id()),
            crate::tool::new_settings_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::shell_plugin_id()),
            crate::tool::new_shell_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::session_plugin_id()),
            crate::tool::new_session_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::provider_plugin_id()),
            crate::tool::new_provider_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::interaction_plugin_id()),
            crate::tool::new_interaction_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::notifications_plugin_id()),
            crate::tool::new_notifications_plugin_with_source(notification_source),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::plan_plugin_id()),
            crate::tool::new_plan_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::agent_plugin_id()),
            crate::tool::new_agent_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::team_plugin_id()),
            crate::tool::new_team_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::bot_plugin_id()),
            crate::tool::new_bot_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::telegram_plugin_id()),
            crate::tool::new_telegram_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::companion_plugin_id()),
            crate::tool::new_companion_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::report_plugin_id()),
            crate::tool::new_report_plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::web_plugin_id()),
            crate::tool::new_web_plugin_with_browser(browser.clone()),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::browser_plugin_id()),
            browser.plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::plugins::provided::desktop::DESKTOP_PLUGIN_ID),
            desktop.plugin(),
        ),
        localized_static_plugin(
            plugin_key(crate::tool::memory_plugin_id()),
            crate::tool::new_memory_plugin(),
        ),
    ];
    registrations.extend(
        crate::tool::CHAT_PLATFORM_PLUGINS
            .into_iter()
            .map(|platform| {
                localized_static_plugin(
                    plugin_key(platform.plugin_id()),
                    crate::tool::ChatChannel::new(platform),
                )
            }),
    );
    if let Some(manager) = mcp_manager {
        registrations.push(localized_static_plugin(
            plugin_key(crate::tool::mcp_plugin_id()),
            crate::tool::new_mcp_plugin(manager),
        ));
    }
    registrations
}
