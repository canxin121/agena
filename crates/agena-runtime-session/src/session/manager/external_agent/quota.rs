use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::AppError;
use agena_domain::{
    ExternalAgent, ExternalAgentQuota, ExternalAgentQuotaBucket, ExternalAgentQuotaGroup,
    ResolvedExternalAgent,
};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::acp;

const QUOTA_CACHE_TTL: Duration = Duration::from_secs(90);
const QUOTA_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_QUOTA_STDOUT_BYTES: usize = 256 * 1024;
const MAX_QUOTA_LOG_BYTES: u64 = 256 * 1024;
const MAX_TOKEN_FILE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct QuotaCacheKey {
    agent: String,
    program: String,
}

#[derive(Clone)]
struct CachedQuota {
    fetched_at_instant: Instant,
    quota: ExternalAgentQuota,
}

fn quota_cache() -> &'static Mutex<HashMap<QuotaCacheKey, CachedQuota>> {
    static CACHE: OnceLock<Mutex<HashMap<QuotaCacheKey, CachedQuota>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) async fn inspect_quota(
    spec: &ResolvedExternalAgent,
    refresh: bool,
    cancel: &CancellationToken,
) -> Result<ExternalAgentQuota, AppError> {
    if spec.id != ExternalAgent::Antigravity {
        return Ok(ExternalAgentQuota {
            supported: false,
            cached: false,
            fetched_at: None,
            account_email: None,
            description: None,
            groups: Vec::new(),
        });
    }

    let program = acp::resolved_program_path(spec);
    let key = QuotaCacheKey {
        agent: spec.id.id().to_owned(),
        program: program.to_string_lossy().into_owned(),
    };

    if !refresh
        && let Ok(guard) = quota_cache().lock()
        && let Some(entry) = guard.get(&key)
        && entry.fetched_at_instant.elapsed() < QUOTA_CACHE_TTL
    {
        let mut cached = entry.quota.clone();
        cached.cached = true;
        return Ok(cached);
    }

    let log_dir = tempfile::Builder::new()
        .prefix("agena-agy-quota-")
        .tempdir()
        .ok();
    let log_path = log_dir.as_ref().map(|dir| dir.path().join("usage.log"));

    let mut command = Command::new(&program);
    if let Some(ref path) = log_path {
        command.arg("--log-file").arg(path);
    }
    command
        .args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    acp::configure_command_env(&mut command, spec);
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");

    let child = command.spawn().map_err(|error| {
        AppError::Config(format!(
            "Unable to run `{}` to inspect Antigravity quota: {error}",
            spec.command
        ))
    })?;

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(AppError::Cancelled);
        }
        result = tokio::time::timeout(QUOTA_COMMAND_TIMEOUT, child.wait_with_output()) => {
            match result {
                Ok(Ok(output)) => output,
                Ok(Err(error)) => {
                    return Err(AppError::Internal(format!(
                        "Failed waiting for `agy usage --json`: {error}"
                    )));
                }
                Err(_) => {
                    return Err(AppError::Internal(
                        "Timed out waiting for `agy usage --json`.".into(),
                    ));
                }
            }
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        let message = if detail.is_empty() {
            format!("`agy usage --json` exited with status {}.", output.status)
        } else {
            format!(
                "`agy usage --json` failed: {}",
                detail.lines().last().unwrap_or(detail)
            )
        };
        return Err(AppError::Internal(message));
    }

    if output.stdout.len() > MAX_QUOTA_STDOUT_BYTES {
        return Err(AppError::Internal(
            "`agy usage --json` returned an unexpectedly large payload.".into(),
        ));
    }

    let account_email = match log_path.as_deref() {
        Some(path) => read_account_email_from_log(path).await,
        None => None,
    };
    drop(log_dir);
    let account_email = match account_email {
        Some(email) => Some(email),
        None => read_account_email_from_token_files(spec).await,
    };

    let fetched_at = Utc::now().to_rfc3339();
    let mut quota = parse_antigravity_usage_json(&output.stdout, fetched_at)?;
    quota.account_email = account_email;

    if let Ok(mut guard) = quota_cache().lock() {
        guard.insert(
            key,
            CachedQuota {
                fetched_at_instant: Instant::now(),
                quota: quota.clone(),
            },
        );
    }

    Ok(quota)
}

fn parse_antigravity_usage_json(
    stdout: &[u8],
    fetched_at: String,
) -> Result<ExternalAgentQuota, AppError> {
    let raw = String::from_utf8_lossy(stdout);
    let trimmed = raw.trim();
    let json_slice = trimmed
        .find('{')
        .map(|idx| &trimmed[idx..])
        .unwrap_or(trimmed);
    let parsed: Value = serde_json::from_str(json_slice).map_err(|error| {
        AppError::Internal(format!("Invalid JSON from `agy usage --json`: {error}"))
    })?;

    if let Some(status) = parsed["status"].as_str()
        && !status.eq_ignore_ascii_case("SUCCESS")
    {
        return Err(AppError::Internal(format!(
            "`agy usage --json` reported status `{status}`."
        )));
    }

    let data = &parsed["command"]["data"];
    if !data.is_object() {
        return Err(AppError::Internal(
            "`agy usage --json` response did not include command.data.".into(),
        ));
    }

    let description = non_empty_string(&data["description"]);
    let mut groups = Vec::new();
    for group in data["groups"].as_array().into_iter().flatten() {
        let Some(name) = non_empty_string(&group["name"]) else {
            continue;
        };
        let mut buckets = Vec::new();
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let Some(fraction) = bucket["remaining_fraction"]
                .as_f64()
                .filter(|v| v.is_finite())
            else {
                continue;
            };
            let clamped = fraction.clamp(0.0, 1.0);
            let window = non_empty_string(&bucket["window"]).unwrap_or_else(|| "unknown".into());
            let id = non_empty_string(&bucket["id"]).unwrap_or_else(|| format!("{name}-{window}"));
            let bucket_name = non_empty_string(&bucket["name"]).unwrap_or_else(|| window.clone());
            buckets.push(ExternalAgentQuotaBucket {
                id,
                name: bucket_name,
                description: non_empty_string(&bucket["description"]),
                window,
                remaining_fraction: clamped,
                reset_time: normalize_reset_time(non_empty_string(&bucket["reset_time"])),
            });
        }
        if !buckets.is_empty() {
            groups.push(ExternalAgentQuotaGroup {
                name,
                description: non_empty_string(&group["description"]),
                buckets,
            });
        }
    }

    Ok(ExternalAgentQuota {
        supported: true,
        cached: false,
        fetched_at: Some(fetched_at),
        account_email: None,
        description,
        groups,
    })
}

fn non_empty_string(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// An untouched Antigravity quota window reports the Unix epoch (`<= 0`).
/// Drop it so callers treat the window as not yet started rather than expired.
fn normalize_reset_time(reset_time: Option<String>) -> Option<String> {
    let value = reset_time?;
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&value)
        && parsed.timestamp_millis() <= 0
    {
        return None;
    }
    Some(value)
}

fn parse_account_email_from_log(log_text: &str) -> Option<String> {
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    let regex = EMAIL_RE.get_or_init(|| {
        Regex::new(r"server_oauth\.go:\d+\] applyAuthResult: email=([^,\s@]+@[^,\s@]+),")
            .expect("valid oauth log regex")
    });
    regex
        .captures(log_text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().trim().to_owned())
        .filter(|email| !email.is_empty())
}

async fn read_account_email_from_log(path: &Path) -> Option<String> {
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut raw = Vec::new();
    file.take(MAX_QUOTA_LOG_BYTES)
        .read_to_end(&mut raw)
        .await
        .ok()?;
    parse_account_email_from_log(&String::from_utf8_lossy(&raw))
}

async fn read_account_email_from_token_files(spec: &ResolvedExternalAgent) -> Option<String> {
    let app_data_dir = acp::antigravity_app_data_dir(spec)?;
    let unified_marker = app_data_dir.join("antigravity-oauth-token-unified-session");
    let candidates = if tokio::fs::try_exists(&unified_marker)
        .await
        .unwrap_or(false)
    {
        ["antigravity-oauth-token-unified", "antigravity-oauth-token"]
    } else {
        ["antigravity-oauth-token", "antigravity-oauth-token-unified"]
    };
    for name in candidates {
        let path = app_data_dir.join(name);
        let Ok(file) = tokio::fs::File::open(&path).await else {
            continue;
        };
        let mut raw = Vec::new();
        if file
            .take(MAX_TOKEN_FILE_BYTES)
            .read_to_end(&mut raw)
            .await
            .is_err()
        {
            continue;
        }
        if let Ok(parsed) = serde_json::from_slice::<Value>(&raw)
            && let Some(email) = non_empty_string(&parsed["id_token_email"])
        {
            return Some(email);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_antigravity_usage_json_payload() {
        let payload = br#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "description": "Within each group, models share a weekly limit and a 5-hour limit.",
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini Neon, Gemini Carbon",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "description": "Refreshes in 6 days.",
                                    "window": "weekly",
                                    "remaining_fraction": 0.925,
                                    "reset_time": "2026-12-26T23:12:29Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": 1.25,
                                    "reset_time": "2026-12-20T22:14:33Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "id": "3p-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": -0.1
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let quota =
            parse_antigravity_usage_json(payload, "2026-12-20T18:00:00Z".into()).expect("parse");
        assert!(quota.supported);
        assert!(!quota.cached);
        assert_eq!(quota.fetched_at.as_deref(), Some("2026-12-20T18:00:00Z"));
        assert_eq!(quota.groups.len(), 2);
        assert_eq!(quota.groups[0].name, "Gemini Models");
        assert_eq!(quota.groups[0].buckets.len(), 2);
        assert!((quota.groups[0].buckets[0].remaining_fraction - 0.925).abs() < 1e-9);
        assert_eq!(quota.groups[0].buckets[1].remaining_fraction, 1.0);
        assert_eq!(quota.groups[1].buckets[0].remaining_fraction, 0.0);
        assert_eq!(quota.groups[1].buckets[0].reset_time, None);
    }

    #[test]
    fn rejects_non_success_or_malformed_usage_payload() {
        let err = parse_antigravity_usage_json(
            br#"{"status": "ERROR", "command": {"data": {}}}"#,
            "2026-12-20T18:00:00Z".into(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ERROR"));

        let err2 =
            parse_antigravity_usage_json(b"not json", "2026-12-20T18:00:00Z".into()).unwrap_err();
        assert!(err2.to_string().contains("Invalid JSON"));
    }

    #[test]
    fn normalizes_epoch_reset_time_and_extracts_oauth_email() {
        let payload = br#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "id": "gemini-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": 1.0,
                                    "reset_time": "1970-01-01T00:00:00Z"
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;
        let quota =
            parse_antigravity_usage_json(payload, "2026-12-20T18:00:00Z".into()).expect("parse");
        assert_eq!(quota.groups[0].buckets[0].reset_time, None);

        let log = "I1220 18:00:00.123456 12345 server_oauth.go:412] applyAuthResult: email=dev@example.com, authMethod=oauth-personal";
        assert_eq!(
            parse_account_email_from_log(log).as_deref(),
            Some("dev@example.com")
        );
        assert_eq!(parse_account_email_from_log("no auth line"), None);
    }
}
