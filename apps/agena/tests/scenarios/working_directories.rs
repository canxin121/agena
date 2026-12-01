//! Real HTTP + tool execution scenarios for per-session additional working directories.
use std::time::Duration;

use agena_testkit::{ModelFeedbackKind, TestResult, UserSession};
use anyhow::{Context, ensure};
use reqwest::Method;
use serde_json::{Value, json};

use super::fixture;

async fn allow_fs_tools(user: &UserSession) -> TestResult {
    user.client()
        .set_session_permission(
            user.id(),
            serde_json::from_value(json!({
                "tools": {"default": "allow"},
                "path": {
                    "workspace": "readwrite",
                    "external": "deny"
                }
            }))?,
        )
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_working_directories_enforce_access_modes_updates_removal_and_isolation()
-> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(120))
        .configure_global(|config| {
            config["sandbox"] = json!(false);
        })
        .run(|case| async move {
            let http = case.http().await;
            let extra_dir = case.paths().root.join("extra-work-dir");
            tokio::fs::create_dir_all(&extra_dir).await?;
            let seeded_file = extra_dir.join("notes.txt");
            let write_target = extra_dir.join("created.txt");
            tokio::fs::write(&seeded_file, "working-directory-secret-read").await?;

            let owner = case.user().new_session().await?;
            let other = case.user().new_session().await?;
            allow_fs_tools(&owner).await?;
            allow_fs_tools(&other).await?;

            // Before registration, external paths are denied for both sessions.
            owner
                .call_tool("fs.read", json!({"file_path": seeded_file}))
                .await?
                .assert_failed()?;
            other
                .call_tool("fs.read", json!({"file_path": seeded_file}))
                .await?
                .assert_failed()?;

            // Register extra_dir as readonly on owner session.
            let registered: Value = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{}/working-directories", owner.id()),
                    &json!({"path": extra_dir, "access": "readonly"}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(registered["added"], true);
            assert_eq!(registered["access"], "readonly");

            let listed: Value = http
                .get(&format!(
                    "/api/v1/sessions/{}/working-directories",
                    owner.id()
                ))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(listed.as_array().context("dir list")?.len(), 1);

            let detailed: Value = http
                .get(&format!(
                    "/api/v1/sessions/{}/working-directories?detailed=true",
                    owner.id()
                ))
                .await?
                .require_success()?
                .json()?;
            let detail_entries = detailed["entries"].as_array().context("detailed entries")?;
            assert_eq!(detail_entries.len(), 1);
            assert_eq!(detail_entries[0]["access"], "readonly");

            // Owner can read, cannot write; other session remains isolated.
            let read_ok = owner
                .call_tool("fs.read", json!({"file_path": seeded_file}))
                .await?;
            read_ok.assert_succeeded()?;
            read_ok.assert_text_contains("working-directory-secret-read")?;

            owner
                .call_tool(
                    "fs.write",
                    json!({"path": write_target, "content": "blocked-under-readonly"}),
                )
                .await?
                .assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            ensure!(
                !write_target.exists(),
                "readonly working dir must block write"
            );

            other
                .call_tool("fs.read", json!({"file_path": seeded_file}))
                .await?
                .assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;

            // Upgrade owner's registration to readwrite; write now succeeds.
            let upgraded: Value = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{}/working-directories", owner.id()),
                    &json!({"path": extra_dir, "access": "readwrite"}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(upgraded["updated"], true);
            assert_eq!(upgraded["access"], "readwrite");

            owner
                .call_tool(
                    "fs.write",
                    json!({"path": write_target, "content": "written-under-readwrite"}),
                )
                .await?
                .assert_succeeded()?;
            assert_eq!(
                tokio::fs::read_to_string(&write_target).await?,
                "written-under-readwrite"
            );

            // Remove the working directory; reads immediately revert to denied.
            let removed: Value = http
                .send_json(
                    Method::DELETE,
                    &format!("/api/v1/sessions/{}/working-directories", owner.id()),
                    &json!({"path": extra_dir}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(removed["removed"], true);
            assert!(
                removed["directories"]
                    .as_array()
                    .context("remaining dirs")?
                    .is_empty()
            );

            owner
                .call_tool("fs.read", json!({"file_path": seeded_file}))
                .await?
                .assert_failed()?;
            Ok(())
        })
        .await
}
