use std::{
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use agena_domain::{ExternalAgent, ResolvedExternalAgent};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::AppError;

const MAX_ANTIGRAVITY_SETTINGS_BYTES: usize = 1024 * 1024;
const MAX_MODEL_LABEL_BYTES: usize = 4096;
const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 64 * 1024;

pub(super) const ANTIGRAVITY_HOST_AGENT_NAME: &str = "agena-host";

const ANTIGRAVITY_HOST_AGENT_DEFINITION: &str = "\
---
name: agena-host
description: Agena host session agent (routes file, shell, progress, scheduling, and user interaction tools through Agena MCP)
mainAgent: true
subagent: false
hidden: true
inheritMcp: true
tools:
  - search_web
  - generate_image
  - invoke_subagent
  - define_subagent
  - manage_subagents
  - send_message
  - finish
---
You are running inside the Agena host. Native file I/O (`read_file`, `write_file`, `edit_file`), shell execution (`run_command`), step tracking (`update_steps`), scheduling (`schedule`), and user prompting (`ask_question`) are intentionally disabled here. Always use the `agena` MCP server's tools (`fs.*`, `shell.*`, `plan.*`, `schedule.*`, `interaction.*`, etc.) via `mcp_agena_tools_call` / `mcp_agena_tools_help`. Never use `manage_task` for shell commands—use `agena.shell.*` instead.
";

pub(super) struct AntigravityHostAgent {
    dir: tempfile::TempDir,
}

impl AntigravityHostAgent {
    pub(super) fn dir(&self) -> &Path {
        self.dir.path()
    }
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        let trimmed = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .unwrap_or("");
        let key = trimmed.split_once('=').map_or(trimmed, |(key, _)| key);
        names.contains(&key)
    })
}

/// Materializes an isolated temporary Antigravity agent definition (`agena-host`)
/// that strips Antigravity's native file, shell, progress, scheduling, and user-prompt
/// tools while keeping subagents, web search, image generation, and Agena MCP tools.
///
/// Respects explicit user `--agent` overrides and leaves host `~/.gemini` and the
/// workspace untouched.
pub(super) fn prepare_antigravity_host_agent(
    spec: &ResolvedExternalAgent,
) -> Result<Option<AntigravityHostAgent>, AppError> {
    if spec.id != ExternalAgent::Antigravity
        || spec.args.first().map(String::as_str) != Some("acp")
        || has_flag(&spec.args, &["agent"])
    {
        return Ok(None);
    }
    let dir = tempfile::Builder::new()
        .prefix("agena-agy-agent-")
        .tempdir()
        .map_err(|error| {
            AppError::Internal(format!(
                "failed to create temporary Antigravity host agent directory: {error}"
            ))
        })?;
    let agent_dir = dir
        .path()
        .join(".agents")
        .join("agents")
        .join(ANTIGRAVITY_HOST_AGENT_NAME);
    std::fs::create_dir_all(&agent_dir).map_err(|error| {
        AppError::Internal(format!(
            "failed to create Antigravity host agent directory: {error}"
        ))
    })?;
    std::fs::write(agent_dir.join("agent.md"), ANTIGRAVITY_HOST_AGENT_DEFINITION).map_err(
        |error| {
            AppError::Internal(format!(
                "failed to write Antigravity host agent definition: {error}"
            ))
        },
    )?;
    Ok(Some(AntigravityHostAgent { dir }))
}

pub(super) fn native_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub(super) fn agent_home(spec: &ResolvedExternalAgent) -> Option<PathBuf> {
    let env_path = |name: &str| {
        spec.env
            .iter()
            .find(|(key, value)| {
                !value.is_empty()
                    && if cfg!(windows) {
                        key.eq_ignore_ascii_case(name)
                    } else {
                        key.as_str() == name
                    }
            })
            .map(|(_, value)| PathBuf::from(value))
            .filter(|path| path.is_absolute())
    };
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .or_else(native_home)
}

pub(super) fn antigravity_store() -> Result<PathBuf, AppError> {
    native_home()
        .map(|home| home.join(".gemini"))
        .ok_or_else(|| AppError::Config("Antigravity ACP requires a server home directory.".into()))
}

fn flag_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut found = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let trimmed = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .unwrap_or("");
        if let Some((key, value)) = trimmed.split_once('=') {
            if names.contains(&key) {
                found = Some(value);
            }
        } else if names.contains(&trimmed)
            && let Some(next) = args.get(index + 1)
        {
            found = Some(next.as_str());
            index += 1;
        }
        index += 1;
    }
    found.map(str::trim).filter(|value| !value.is_empty())
}

pub(in super::super) fn antigravity_app_data_dir(spec: &ResolvedExternalAgent) -> Option<PathBuf> {
    let gemini_dir = flag_value(&spec.args, &["gemini-dir", "gemini_dir"])
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| agent_home(spec).map(|home| home.join(".gemini")))?;
    let app_data_dir = match flag_value(&spec.args, &["app-data-dir", "app_data_dir"]) {
        Some(value) => {
            let candidate = Path::new(value);
            if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                gemini_dir.join(candidate)
            }
        }
        None => gemini_dir.join("antigravity-cli"),
    };
    Some(app_data_dir)
}

pub(super) fn antigravity_cli_settings_path(spec: &ResolvedExternalAgent) -> Option<PathBuf> {
    let app_data_dir = antigravity_app_data_dir(spec)?;
    let settings_dir = match flag_value(&spec.args, &["cli_dir_name", "cli-dir-name"]) {
        Some(value) => {
            let candidate = Path::new(value);
            if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                app_data_dir.join(candidate)
            }
        }
        None => app_data_dir,
    };
    Some(settings_dir.join("settings.json"))
}

pub(super) async fn antigravity_cli_default_model(spec: &ResolvedExternalAgent) -> Option<String> {
    let path = antigravity_cli_settings_path(spec)?;
    let file = tokio::fs::File::open(&path).await.ok()?;
    let mut raw = Vec::new();
    file.take(MAX_ANTIGRAVITY_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .await
        .ok()?;
    if raw.len() > MAX_ANTIGRAVITY_SETTINGS_BYTES {
        tracing::debug!(
            path = %path.display(),
            "ignoring oversized Antigravity CLI settings.json"
        );
        return None;
    }
    let parsed: Value = match serde_json::from_slice(&raw) {
        Ok(value) => value,
        Err(error) => {
            tracing::debug!(
                path = %path.display(),
                %error,
                "ignoring unreadable Antigravity CLI settings.json"
            );
            return None;
        }
    };
    let model = parsed.get("model")?.as_str()?.trim();
    if model.is_empty()
        || model.len() > MAX_MODEL_LABEL_BYTES
        || model.chars().any(char::is_control)
    {
        return None;
    }
    Some(model.to_owned())
}

pub(super) fn apply_to_session(
    agent: &ExternalAgent,
    antigravity_version: Option<&str>,
    params: &mut Value,
) {
    match agent {
        ExternalAgent::ClaudeCode => {
            if params["mcpServers"]
                .as_array()
                .is_some_and(|servers| servers.iter().any(|server| server["name"] == "agena"))
            {
                // The injected server applies Agena's own approval rules.
                params["_meta"]["claudeCode"]["options"] = json!({
                    "allowedTools": ["mcp__agena__*"],
                });
            }
        }
        ExternalAgent::Antigravity => {
            if let Some(servers) = params.get_mut("mcpServers").and_then(Value::as_array_mut)
                && !servers.is_empty()
            {
                for server in servers {
                    server["_meta"]["antigravity"]["forceAllToolsEager"] = json!(true);
                }
                if super::protocol::antigravity_supports_eager_mcp_servers(antigravity_version) {
                    params["_meta"]["antigravity"]["eagerMcpServers"] = json!(["agena"]);
                }
            }
        }
        ExternalAgent::Custom(_) => {}
    }
}

/// The `agy` CLI rejects `yolo` and `auto_edit`, and sessions without native
/// `auto` / `autoReview` reject those modes as well. Map unsupported modes back
/// to `default` so Agena can enforce live permission policy without restart.
pub(super) fn antigravity_session_mode<'a>(mode_id: &'a str, available_modes: &[&str]) -> &'a str {
    match mode_id {
        "yolo" | "auto_edit" => "default",
        "auto" => {
            if available_modes.contains(&"auto") {
                "auto"
            } else {
                "default"
            }
        }
        "autoReview" | "auto_review" => {
            if available_modes.contains(&"autoReview") {
                "autoReview"
            } else if available_modes.contains(&"auto_review") {
                "auto_review"
            } else if available_modes.contains(&"auto") {
                "auto"
            } else {
                "default"
            }
        }
        other => other,
    }
}

/// Maps a saved Antigravity 1.3 model ID (which encoded thought level in the
/// model ID, e.g. `gemini-3.8-flash-high`) to the longest matching listed 1.4+
/// family (e.g. `gemini-3.8-flash`).
pub(super) fn legacy_antigravity_family<'a>(listed: &[&'a str], model: &str) -> Option<&'a str> {
    if listed.contains(&model) {
        return None;
    }
    listed
        .iter()
        .copied()
        .filter(|family| {
            !family.is_empty()
                && model.starts_with(family)
                && model.as_bytes().get(family.len()) == Some(&b'-')
        })
        .max_by_key(|family| family.len())
}

/// Checks whether an Antigravity native root session transcript on disk already
/// reached a terminal completed state after `started_at`, so the prompt
/// inactivity watchdog does not falsely report `prompt_inactive`.
pub(super) fn antigravity_native_session_settled(
    app_data_dir: &Path,
    session_id: &str,
    started_at: SystemTime,
) -> bool {
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains("..")
    {
        return false;
    }
    let transcript = app_data_dir
        .join("brain")
        .join(session_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let Ok(meta) = std::fs::metadata(&transcript) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    if modified < started_at {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(&transcript) else {
        return false;
    };
    let len = meta.len();
    let start = len.saturating_sub(MAX_TRANSCRIPT_TAIL_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return false;
    }
    let mut raw_bytes = Vec::new();
    if file.read_to_end(&mut raw_bytes).is_err() {
        return false;
    }
    let raw = String::from_utf8_lossy(&raw_bytes);
    let tail = if start > 0 {
        raw.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        raw.as_ref()
    };
    let Some(last_line) = tail.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let Ok(entry) = serde_json::from_str::<Value>(last_line) else {
        return false;
    };
    if let Some(entry_time) = parse_entry_timestamp(&entry)
        && entry_time < started_at
    {
        return false;
    }
    if matches!(
        entry["type"].as_str(),
        Some("TURN_COMPLETED" | "TURN_COMPLETE" | "SESSION_IDLE")
    ) {
        return true;
    }
    if entry["state"].as_str().is_some_and(|state| {
        state.eq_ignore_ascii_case("idle")
            || state.eq_ignore_ascii_case("completed")
            || state.eq_ignore_ascii_case("done")
    }) {
        return true;
    }
    if entry["type"].as_str() == Some("PLANNER_RESPONSE") {
        let has_response = entry["response"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty());
        let has_tool_calls = entry["toolCalls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty());
        return has_response && !has_tool_calls;
    }
    false
}

fn parse_entry_timestamp(entry: &Value) -> Option<SystemTime> {
    let candidates = [
        entry.get("timestamp"),
        entry.get("completedAt"),
        entry.get("updatedAt"),
        entry.get("createdAt"),
        entry.get("ts"),
        entry.pointer("/metadata/completedAt"),
        entry.pointer("/metadata/updatedAt"),
        entry.pointer("/metadata/createdAt"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(secs) = candidate.as_u64() {
            let duration = if secs > 10_000_000_000 {
                Duration::from_millis(secs)
            } else {
                Duration::from_secs(secs)
            };
            return Some(SystemTime::UNIX_EPOCH + duration);
        }
        if let Some(text) = candidate.as_str()
            && let Some(parsed) = parse_rfc3339_utc(text.trim())
        {
            return Some(parsed);
        }
    }
    None
}

fn parse_rfc3339_utc(input: &str) -> Option<SystemTime> {
    // Expects YYYY-MM-DD[T| ]HH:MM:SS[.frac](Z|+HH:MM|-HH:MM)
    let bytes = input.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let sep = bytes[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let year: i64 = input.get(0..4)?.parse().ok()?;
    let month: u32 = input.get(5..7)?.parse().ok()?;
    let day: u32 = input.get(8..10)?.parse().ok()?;
    let hour: u32 = input.get(11..13)?.parse().ok()?;
    let minute: u32 = input.get(14..16)?.parse().ok()?;
    let second: u32 = input.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = input.get(19..)?;
    let mut nanos: u32 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let frac = &after_dot[..digits_len.min(9)];
        let mut scale = 100_000_000u32;
        for b in frac.bytes() {
            nanos += u32::from(b - b'0') * scale;
            scale /= 10;
        }
        rest = &after_dot[digits_len..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1i64 } else { -1i64 };
        if rest.as_bytes()[3] != b':' {
            return None;
        }
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    let unix_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(offset_secs)?;
    if unix_secs < 0 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::new(unix_secs as u64, nanos))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn antigravity_spec(args: &[&str], env: BTreeMap<String, String>) -> ResolvedExternalAgent {
        ResolvedExternalAgent {
            id: ExternalAgent::Antigravity,
            name: "Antigravity".into(),
            builtin: true,
            command: "agy".into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env,
            client_tools: false,
            writable_paths: Vec::new(),
        }
    }

    #[test]
    fn antigravity_cli_settings_path_uses_default_and_flag_overrides() {
        let home = std::env::temp_dir().join("agena-antigravity-home");
        let env = BTreeMap::from([("HOME".into(), home.to_string_lossy().into_owned())]);

        let default_spec = antigravity_spec(&["acp", "--process-per-session"], env.clone());
        assert_eq!(
            antigravity_cli_settings_path(&default_spec),
            Some(
                home.join(".gemini")
                    .join("antigravity-cli")
                    .join("settings.json")
            )
        );

        let relative_gemini = antigravity_spec(
            &[
                "acp",
                "--gemini-dir",
                ".gemini",
                "--app-data-dir=custom-cli",
                "--cli_dir_name",
                "sub",
            ],
            env.clone(),
        );
        assert_eq!(
            antigravity_cli_settings_path(&relative_gemini),
            Some(
                home.join(".gemini")
                    .join("custom-cli")
                    .join("sub")
                    .join("settings.json")
            )
        );

        let custom_gemini = std::env::temp_dir().join("agena-custom-gemini");
        let absolute_gemini = antigravity_spec(
            &[
                "acp",
                &format!("--gemini_dir={}", custom_gemini.display()),
                "--app_data_dir",
                "profile",
            ],
            env,
        );
        assert_eq!(
            antigravity_cli_settings_path(&absolute_gemini),
            Some(custom_gemini.join("profile").join("settings.json"))
        );
    }

    #[tokio::test]
    async fn antigravity_cli_default_model_reads_configured_label_and_ignores_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".gemini").join("antigravity-cli");
        std::fs::create_dir_all(&settings_dir).unwrap();
        let env = BTreeMap::from([("HOME".into(), dir.path().to_string_lossy().into_owned())]);
        let spec = antigravity_spec(&["acp"], env);

        assert_eq!(antigravity_cli_default_model(&spec).await, None);

        std::fs::write(
            settings_dir.join("settings.json"),
            r#"{"model": "  Gemini 4 Neon (XHigh)  "}"#,
        )
        .unwrap();
        assert_eq!(
            antigravity_cli_default_model(&spec).await.as_deref(),
            Some("Gemini 4 Neon (XHigh)")
        );

        std::fs::write(settings_dir.join("settings.json"), r#"{"model": ""}"#).unwrap();
        assert_eq!(antigravity_cli_default_model(&spec).await, None);

        std::fs::write(settings_dir.join("settings.json"), "{invalid json").unwrap();
        assert_eq!(antigravity_cli_default_model(&spec).await, None);
    }

    #[test]
    fn antigravity_session_mode_sanitizes_unsupported_modes() {
        assert_eq!(
            antigravity_session_mode("yolo", &["default", "auto"]),
            "default"
        );
        assert_eq!(
            antigravity_session_mode("auto_edit", &["default", "auto"]),
            "default"
        );
        assert_eq!(
            antigravity_session_mode("auto", &["default", "auto"]),
            "auto"
        );
        assert_eq!(antigravity_session_mode("auto", &["default"]), "default");
        assert_eq!(
            antigravity_session_mode("autoReview", &["default", "autoReview"]),
            "autoReview"
        );
        assert_eq!(
            antigravity_session_mode("autoReview", &["default", "auto"]),
            "auto"
        );
        assert_eq!(
            antigravity_session_mode("autoReview", &["default"]),
            "default"
        );
        assert_eq!(
            antigravity_session_mode("plan", &["default", "plan"]),
            "plan"
        );
    }

    #[test]
    fn legacy_antigravity_family_matches_longest_hyphenated_prefix() {
        let listed = ["gemini-3.8", "gemini-3.8-flash", "claude-sonnet-4"];
        assert_eq!(
            legacy_antigravity_family(&listed, "gemini-3.8-flash-high"),
            Some("gemini-3.8-flash")
        );
        assert_eq!(legacy_antigravity_family(&listed, "gemini-3.8-flash"), None);
        assert_eq!(legacy_antigravity_family(&listed, "gemini-3.82"), None);
        assert_eq!(
            legacy_antigravity_family(&listed, "claude-sonnet-4-thinking"),
            Some("claude-sonnet-4")
        );
    }

    #[test]
    fn antigravity_native_session_settled_detects_terminal_transcript_entries() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir
            .path()
            .join("brain")
            .join("sess-1")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let started_at = SystemTime::now() - Duration::from_secs(5);

        std::fs::write(
            &transcript,
            "{\"type\":\"PLANNER_RESPONSE\",\"response\":\"working\",\"toolCalls\":[{\"id\":\"1\"}]}\n",
        )
        .unwrap();
        assert!(!antigravity_native_session_settled(
            dir.path(),
            "sess-1",
            started_at
        ));

        std::fs::write(
            &transcript,
            "{\"type\":\"PLANNER_RESPONSE\",\"response\":\"All done!\"}\n",
        )
        .unwrap();
        assert!(antigravity_native_session_settled(
            dir.path(),
            "sess-1",
            started_at
        ));

        std::fs::write(&transcript, "{\"type\":\"TURN_COMPLETED\"}\n").unwrap();
        assert!(antigravity_native_session_settled(
            dir.path(),
            "sess-1",
            started_at
        ));

        assert!(!antigravity_native_session_settled(
            dir.path(),
            "../sess-1",
            started_at
        ));
    }

    #[test]
    fn antigravity_native_session_settled_handles_utf8_tail_and_rejects_stale_turns() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir
            .path()
            .join("brain")
            .join("sess-utf8")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");

        // Build a >64 KiB file whose 64 KiB tail boundary lands mid-UTF-8 character.
        let mut content = String::new();
        let line = "{\"type\":\"USER_MESSAGE\",\"text\":\"你好世界🚀你好世界🚀你好世界🚀\"}\n";
        while content.len() < (MAX_TRANSCRIPT_TAIL_BYTES as usize) + 128 {
            content.push_str(line);
        }
        // Append a terminal entry with a fresh timestamp.
        let now_secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        content.push_str(&format!(
            "{{\"type\":\"TURN_COMPLETED\",\"timestamp\":{now_secs}}}\n"
        ));
        std::fs::write(&transcript, &content).unwrap();

        let started_at = SystemTime::now() - Duration::from_secs(5);
        assert!(antigravity_native_session_settled(
            dir.path(),
            "sess-utf8",
            started_at
        ));

        // Strict mtime check: even 200ms before started_at is rejected (no 1s grace).
        let future_started_at = SystemTime::now() + Duration::from_millis(200);
        assert!(!antigravity_native_session_settled(
            dir.path(),
            "sess-utf8",
            future_started_at
        ));

        // Stale entry timestamp predating started_at is rejected even if file mtime is fresh.
        std::fs::write(
            &transcript,
            "{\"type\":\"TURN_COMPLETED\",\"timestamp\":\"2020-01-01T00:00:00Z\"}\n",
        )
        .unwrap();
        assert!(!antigravity_native_session_settled(
            dir.path(),
            "sess-utf8",
            started_at
        ));
    }

    #[test]
    fn prepare_antigravity_host_agent_writes_filtered_agent_and_respects_overrides() {
        let default_spec = antigravity_spec(&["acp", "--process-per-session"], BTreeMap::new());
        let prepared = prepare_antigravity_host_agent(&default_spec)
            .unwrap()
            .expect("default Antigravity ACP spec should create host agent");
        let agent_file = prepared
            .dir()
            .join(".agents")
            .join("agents")
            .join(ANTIGRAVITY_HOST_AGENT_NAME)
            .join("agent.md");
        let content = std::fs::read_to_string(&agent_file).unwrap();
        assert!(content.contains("name: agena-host"));
        assert!(content.contains("inheritMcp: true"));
        for kept in [
            "search_web",
            "generate_image",
            "invoke_subagent",
            "define_subagent",
            "manage_subagents",
            "send_message",
            "finish",
        ] {
            assert!(
                content.contains(&format!("- {kept}")),
                "expected kept tool {kept} in agent.md"
            );
        }
        for blocked in [
            "read_file",
            "write_file",
            "edit_file",
            "run_command",
            "manage_task",
            "update_steps",
            "schedule",
            "ask_question",
        ] {
            assert!(
                !content.contains(&format!("- {blocked}")),
                "blocked tool {blocked} must not appear in agent.md tools list"
            );
        }

        let explicit_agent = antigravity_spec(
            &["acp", "--process-per-session", "--agent", "custom"],
            BTreeMap::new(),
        );
        assert!(
            prepare_antigravity_host_agent(&explicit_agent)
                .unwrap()
                .is_none()
        );

        let explicit_agent_eq = antigravity_spec(&["acp", "--agent=custom"], BTreeMap::new());
        assert!(
            prepare_antigravity_host_agent(&explicit_agent_eq)
                .unwrap()
                .is_none()
        );

        let non_acp = antigravity_spec(&["chat"], BTreeMap::new());
        assert!(prepare_antigravity_host_agent(&non_acp).unwrap().is_none());

        let mut claude_spec = antigravity_spec(&["acp"], BTreeMap::new());
        claude_spec.id = ExternalAgent::ClaudeCode;
        assert!(
            prepare_antigravity_host_agent(&claude_spec)
                .unwrap()
                .is_none()
        );
    }
}
