use std::time::Duration;

use agena_testkit::{ModelOptions, TestAgena, TestAgenaBuilder, UserSession};
use anyhow::Result;
use serde_json::json;

mod assistant;
mod assistant_ui;
mod bot;
mod bot_global;
mod bot_management;
mod bot_operator_ui;
mod bot_profiles;
mod bot_profiles_observation;
mod bot_profiles_ui;
mod bot_resilience;
mod channel_access;
mod cli;
mod clock;
mod control;
mod conversation;
#[cfg(unix)]
mod external_agent;
#[cfg(unix)]
mod external_agent_auth_work;
#[cfg(unix)]
mod external_agent_cancellation;
#[cfg(unix)]
mod external_agent_controls;
#[cfg(unix)]
mod external_agent_inputs;
#[cfg(unix)]
mod external_agent_lifecycle;
#[cfg(unix)]
mod external_agent_mcp;
#[cfg(unix)]
mod external_agent_providers;
#[cfg(unix)]
mod external_agent_startup;
#[cfg(unix)]
mod external_agent_transport;
mod fault_lifecycle;
mod git;
mod html_preview;
mod integrations;
mod interaction;
mod lifecycle;
mod live_delivery;
mod marketplace;
mod mcp_oauth;
mod native;
mod plugins;
mod provider_auth;
mod queue;
mod rewind;
mod session_restart;
mod session_routes;
mod settings;
mod telegram;
mod terminal;
mod tools;
mod usage;
mod workbench_fs;
mod working_directories;

fn fixture() -> TestAgenaBuilder {
    TestAgena::builder(env!("CARGO_BIN_EXE_agena"))
        .startup_timeout(Duration::from_secs(60))
        .case_timeout(Duration::from_secs(60))
        .shutdown_timeout(Duration::from_secs(15))
        // Scripted foreground scenarios do not consume background model calls.
        // Dedicated memory lifecycle tests exercise automatic maintenance.
        .configure_global(|config| {
            config["plugins"]["list"]["agena.memory"] = json!({
                "package": {"kind": "static"},
                "settings": {"maintenance": {"enabled": false}}
            });
        })
        .model_options(ModelOptions {
            default_timeout: Duration::from_secs(20),
            ..Default::default()
        })
}

async fn workspace_permission(user: &UserSession, write: &str) -> Result<()> {
    let config = match write {
        "deny" => json!({"path": {"workspace": "readonly"}}),
        "allow" => json!({"path": {"workspace": "readwrite"}}),
        "ask" => json!({
            "tools": {"names": {"fs.write": "ask", "agena.fs.write": "ask"}},
            "path": {"workspace": "readwrite"}
        }),
        other => anyhow::bail!("unsupported workspace write policy: {other}"),
    };
    user.client()
        .set_session_permission(user.id(), serde_json::from_value(config)?)
        .await?;
    Ok(())
}

async fn path_permission(user: &UserSession, path: &std::path::Path, write: &str) -> Result<()> {
    // Fixture files live in temp storage. Product <tmp>/** allow rules would
    // otherwise outrank the broad workspace mode. An exact rule exercises the
    // requested policy through the real evaluator.
    let key = path.to_string_lossy();
    let config = match write {
        "deny" => json!({
            "tools": {"names": {"fs.write": "allow", "agena.fs.write": "allow"}},
            "path": {"rules": {(key.as_ref()): "readonly"}}
        }),
        "allow" => json!({
            "tools": {"names": {"fs.write": "allow", "agena.fs.write": "allow"}},
            "path": {"rules": {(key.as_ref()): "readwrite"}}
        }),
        "ask" => json!({
            "tools": {"names": {"fs.write": "ask", "agena.fs.write": "ask"}},
            "path": {"rules": {(key.as_ref()): "readwrite"}}
        }),
        other => anyhow::bail!("unsupported path write policy: {other}"),
    };
    user.client()
        .set_session_permission(user.id(), serde_json::from_value(config)?)
        .await?;
    Ok(())
}
