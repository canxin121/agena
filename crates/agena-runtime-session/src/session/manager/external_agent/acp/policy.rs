use std::path::{Path, PathBuf};

use agena_domain::{ExternalAgent, ResolvedExternalAgent};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::AppError;

const MAX_ANTIGRAVITY_SETTINGS_BYTES: usize = 1024 * 1024;
const MAX_MODEL_LABEL_BYTES: usize = 4096;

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

pub(super) fn antigravity_cli_settings_path(spec: &ResolvedExternalAgent) -> Option<PathBuf> {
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

pub(super) fn apply_to_session(agent: &ExternalAgent, params: &mut Value) {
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
                params["_meta"]["antigravity"]["eagerMcpServers"] = json!(["agena"]);
            }
        }
        ExternalAgent::Custom(_) => {}
    }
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
}
