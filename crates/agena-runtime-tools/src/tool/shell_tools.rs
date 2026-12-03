use crate::part::ShellCommandInput;
use agena_plugin_host::{CommandBeforeInput, CommandBeforeOutcome};
use std::sync::{Arc, LazyLock};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use agena_domain::FilesystemEffects;
use agena_process::shell::ShellKind;
use agena_process::shell::ShellPreference;
use agena_process::shell::ShellSettings;
use agena_process::shell::SnapshotMode;
use agena_process::shell::snapshot;
use agena_process::shell::snapshot::ShellSnapshot;
use agena_tool::shell::ShellDialect;
use agena_tool::shell::ShellLaunchSpec;
pub(crate) use agena_tool::shell_analysis::{ExitInterpretation, analyze_command};

use super::{ToolError, ToolExecutor};

/// The command, directory and environment resolved after the launch hooks.
#[derive(Debug, Clone)]
pub struct PreparedShellCommand {
    pub(super) command: String,
    pub(super) cwd: ShellWorkingDirectory,
    pub(super) env: HashMap<String, String>,
    pub(super) launch: Option<ShellLaunchSpec>,
}

#[derive(Debug, Clone)]
pub(crate) struct ShellWorkingDirectory {
    path: PathBuf,
    directory: Arc<std::fs::File>,
}

impl ShellWorkingDirectory {
    fn resolve(workspace: &Path, path: &Path) -> Result<Self, ToolError> {
        let path = std::fs::canonicalize(workspace.join(path))?;
        let directory = Self::open(&path)?;
        Ok(Self {
            path,
            directory: Arc::new(directory),
        })
    }

    fn open(path: &Path) -> io::Result<std::fs::File> {
        crate::fs_broker::open_directory(path)?
            .map(cap_std::fs::Dir::into_std_file)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotADirectory, "shell cwd is not a directory")
            })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    // Launchers that must pass a pathname (including the native sandbox)
    // must fail if the authorized name has already been replaced.
    pub(crate) fn verify_path(&self) -> io::Result<()> {
        use crate::fs_broker::FileIdentity;
        let current = Self::open(&self.path)?;
        if FileIdentity::from_metadata(&current.metadata()?)
            != FileIdentity::from_metadata(&self.directory.metadata()?)
        {
            return Err(io::Error::other("shell cwd changed after preparation"));
        }
        Ok(())
    }

    pub(crate) fn bind(&self, command: &mut tokio::process::Command) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd as _;
            let directory = self.directory.clone();
            // SAFETY: The closure holds the already-open directory across
            // fork. fchdir is async-signal-safe and uses no pathname lookup.
            unsafe {
                command.pre_exec(move || {
                    if libc::fchdir(directory.as_raw_fd()) == 0 {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    }
                });
            }
        }
        #[cfg(not(unix))]
        command.current_dir(&self.path);
    }
}

/// Trusted shell configuration for this process tree; the environment is read
/// once and never re-read, matching the sandbox-policy surface.
static SHELL_SETTINGS: LazyLock<ShellSettings> = LazyLock::new(ShellSettings::from_env);
static SHELL_DETECTION: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

pub(crate) fn shell_settings() -> &'static ShellSettings {
    &SHELL_SETTINGS
}

/// Dialect whose flag shape a detected shell expects.
pub(crate) fn shell_dialect(kind: ShellKind) -> ShellDialect {
    match kind {
        ShellKind::Bash => ShellDialect::Bash,
        ShellKind::Zsh => ShellDialect::Zsh,
        ShellKind::Sh => ShellDialect::Sh,
        ShellKind::Powershell => ShellDialect::Powershell,
        ShellKind::Cmd => ShellDialect::Cmd,
    }
}

/// Resolve the launch for a POSIX-family command and fold the interactive
/// startup snapshot into `env`.
///
/// `env` must still be the inherited environment when this is called: snapshot
/// values are inserted here so the plugin `shell.env` overrides applied
/// afterwards win, which is the documented precedence
/// (inherited < snapshot < plugin overrides).
pub(crate) async fn prepare_posix_launch(
    settings: &ShellSettings,
    env: &mut HashMap<String, String>,
) -> Result<ShellLaunchSpec, ToolError> {
    let owned_settings = settings.clone();
    let detected = SHELL_DETECTION
        .run(move || owned_settings.resolve(ShellPreference::Posix))
        .await
        .map_err(|error| {
            std::io::Error::other(format!("shell detection worker failed: {error}"))
        })?;
    let mut spec = ShellLaunchSpec {
        program: detected.path.to_string_lossy().to_string(),
        dialect: shell_dialect(detected.kind),
        login: settings.login(),
        preamble: String::new(),
        source: detected.source.as_str().to_string(),
        snapshot: SnapshotMode::Disabled.as_str().to_string(),
    };
    if !detected.kind.supports_snapshot() {
        spec.snapshot = "unsupported".to_string();
        return Ok(spec);
    }
    let mode = settings.snapshot();
    if mode == SnapshotMode::Disabled {
        return Ok(spec);
    }
    match snapshot::cache()
        .get_or_capture(detected.kind, &detected.path, env)
        .await
    {
        Ok(captured) => {
            let keys = apply_snapshot(env, &captured);
            spec.preamble = captured.replay_preamble();
            // The capture already ran the login startup, so the command itself
            // must not run it a second time.
            spec.login = false;
            spec.snapshot = format!("used(env={keys},dropped={})", captured.dropped_records);
            Ok(spec)
        }
        Err(error) => {
            if mode == SnapshotMode::Required {
                return Err(ToolError::invalid_input(format!(
                    "shell startup snapshot is required but failed: {}",
                    error.as_str()
                )));
            }
            spec.snapshot = format!("fallback: {}", error.as_str());
            Ok(spec)
        }
    }
}

/// Insert the snapshot's environment values; the snapshot's own filter already
/// dropped Agena control variables, linker variables, and startup injections.
fn apply_snapshot(env: &mut HashMap<String, String>, captured: &ShellSnapshot) -> usize {
    for (key, value) in &captured.env {
        env.insert(key.clone(), value.clone());
    }
    captured.env.len()
}

pub(crate) fn inherited_environment() -> HashMap<String, String> {
    std::env::vars().collect::<HashMap<_, _>>()
}

/// Shell working directory with the caller's base folder as the last resort.
///
/// A project session keeps requiring nothing special: its project root is the
/// default. A global (Bot) session has no root to run in, so it must name
/// either an absolute `workdir` or an absolute `folder`; omitted both stays an
/// explicit error instead of silently running somewhere meaningless.
pub(crate) fn resolve_workdir_in_folder(
    executor: &ToolExecutor,
    workdir: Option<&str>,
    folder: Option<&str>,
) -> Result<PathBuf, ToolError> {
    validate_workdir_in_folder(executor, workdir, folder)?;
    let cwd = match workdir {
        Some(value) => executor.resolve_target_path_in_folder(value, folder),
        None => executor.resolve_folder_base(folder),
    };
    Ok(cwd)
}

pub(super) fn validate_workdir_in_folder(
    executor: &ToolExecutor,
    workdir: Option<&str>,
    folder: Option<&str>,
) -> Result<(), ToolError> {
    let usable = |path: &str| !path.trim().is_empty() && std::path::Path::new(path).is_absolute();
    if executor.is_global() && !workdir.is_some_and(usable) && !folder.is_some_and(usable) {
        return Err(ToolError::invalid_input(
            "global shell execution requires an explicit absolute workdir or folder",
        ));
    }
    Ok(())
}

pub(crate) fn validate_declared_filesystem_effects(
    executor: &ToolExecutor,
    tool_name: &str,
    command: &str,
    effects: &FilesystemEffects,
) -> Result<(), ToolError> {
    if !executor.resource_guard_enabled() {
        return Ok(());
    }
    // Only require declarations when the command provably mutates or reads
    // explicit files (write/redirect, input redirect, curl file ops).
    // Interpreters and build tools (node, python, uv, cargo, ...) may run with
    // an explicit empty list: their executable paths are not file effects.
    if effects.is_empty()
        && let Some(reason) =
            agena_tool::shell_analysis::filesystem_effects_required_reason(command)
    {
        return Err(ToolError::invalid_input(format!(
            "{tool_name} must declare every accessed path in reads/writes because the command provably mutates or reads the filesystem: {reason}"
        )));
    }
    Ok(())
}

pub(super) async fn prepare_command_async(
    executor: &ToolExecutor,
    input: &ShellCommandInput,
    ids: (Option<i64>, Option<i64>),
    shell: agena_domain::ProcessShell,
    tool_name: &str,
) -> Result<(PreparedShellCommand, bool), ToolError> {
    if shell == agena_domain::ProcessShell::Powershell && !cfg!(windows) {
        return Err(ToolError::invalid_input(
            "powershell tool is only available on Windows",
        ));
    }
    let (session_id, call_id) = ids;
    let workdir = input.workdir.clone();
    let folder = input.folder.clone();
    let cwd = executor
        .run_permission_preflight(move |executor| {
            resolve_workdir_in_folder(&executor, workdir.as_deref(), folder.as_deref())
        })
        .await?;
    let mut env = super::shell::sanitize_env(&inherited_environment());
    let launch = match shell {
        agena_domain::ProcessShell::Bash => {
            Some(prepare_posix_launch(shell_settings(), &mut env).await?)
        }
        agena_domain::ProcessShell::Powershell => None,
    };
    env.extend(
        executor
            .shell_env_overrides_async(&cwd, session_id, call_id)
            .await?,
    );
    let (program, args) = match shell {
        agena_domain::ProcessShell::Bash => (
            "sh".to_owned(),
            vec!["-c".to_owned(), input.command.clone()],
        ),
        agena_domain::ProcessShell::Powershell => {
            let mut argv =
                agena_tool::shell::powershell_command_for_windows(&input.command).into_iter();
            (argv.next().expect("powershell executable"), argv.collect())
        }
    };
    let hook_input = CommandBeforeInput {
        session_id,
        call_id,
        workspace_root: (!executor.is_global())
            .then(|| executor.workspace_root().to_string_lossy().into_owned()),
        command: program.clone(),
        args: args.clone(),
        cwd: cwd.clone(),
        env: super::shell::sanitize_env(&env).into_iter().collect(),
    };
    match executor
        .plugin_manager()
        .dispatch_command_before(hook_input)
        .await
    {
        Ok(CommandBeforeOutcome::Continue(updated)) => {
            if executor.is_global() && !updated.cwd.is_absolute() {
                return Err(ToolError::invalid_input(
                    "global shell execution requires an explicit absolute workdir",
                ));
            }
            let script_index = args.len() - 1;
            let command = if updated.command == program
                && updated.args.get(..script_index) == Some(&args[..script_index])
            {
                updated
                    .args
                    .get(script_index)
                    .cloned()
                    .unwrap_or_else(|| input.command.clone())
            } else {
                input.command.clone()
            };
            let hook_cwd = updated.cwd;
            let cwd = executor
                .run_permission_preflight(move |executor| {
                    ShellWorkingDirectory::resolve(executor.workspace_root(), &hook_cwd)
                })
                .await?;
            let changed = command != input.command
                || input.workdir.as_deref().map(Path::new) != Some(cwd.path());
            Ok((
                PreparedShellCommand {
                    command,
                    cwd,
                    env: super::shell::sanitize_env(&updated.env.into_iter().collect()),
                    launch,
                },
                changed,
            ))
        }
        Ok(CommandBeforeOutcome::Abort(reason)) => {
            let action = agena_domain::PermissionAction::Tool {
                tool_name: tool_name.to_string(),
                qualifier: Some(input.command.clone()),
            };
            Err(ToolError::PolicyDenied(Box::new(
                agena_domain::PolicyDeniedResult {
                    action: action.clone(),
                    related_actions: vec![action.clone()],
                    denied_actions: vec![action],
                    reason: format!("command aborted by plugin: {reason}"),
                    explanation: "a trusted command-before policy hook denied execution"
                        .to_string(),
                    source: Some("command_before_hook".to_string()),
                    scope: None,
                    operator: None,
                    authority: agena_domain::PermissionAuthorityKind::PluginPolicy,
                    rule_id: None,
                    rule_revision_ms: None,
                    trace: vec![agena_domain::DecisionTraceStep {
                        source_kind: agena_domain::PolicySourceKind::PluginAdvice,
                        summary: format!("command-before hook denied execution: {reason}"),
                        source: Some("command_before_hook".to_string()),
                        scope: None,
                        operator: None,
                    }],
                },
            )))
        }
        Err(error) => {
            executor.ensure_not_cancelled()?;
            tracing::warn!(%error, tool = tool_name, "required command-before policy hook failed");
            Err(ToolError::CapabilityUnavailable(Box::new(
                agena_domain::CapabilityUnavailableResult {
                    capability: "command_before_policy".into(),
                    tool_name: Some(tool_name.to_owned()),
                    reason: "the command-before policy hook could not complete".into(),
                    source: agena_domain::CapabilitySourceKind::RuntimeConfiguration,
                    retryable: true,
                },
            )))
        }
    }
}

pub(super) fn validate_terminal_effect_paths(
    reads: &[String],
    writes: &[String],
) -> Result<(), ToolError> {
    if reads
        .iter()
        .chain(writes)
        .any(|path| !std::path::Path::new(path).is_absolute())
    {
        return Err(ToolError::invalid_input(
            "shell.write effects must be absolute because a terminal can change its working directory",
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::authorization::ExecutionPrincipal;
    use crate::permission::{PermissionPolicy, ToolPermissionPolicy};
    use agena_plugin_host::registry::RegisteredTool;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn final_hook_cwd_is_bound_through_permission_check_and_shell_launch() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let allowed = root.join("allowed");
        let blocked = root.join("blocked");
        let alias = root.join("hook-alias");
        std::fs::create_dir(&allowed).unwrap();
        std::fs::create_dir(&blocked).unwrap();
        symlink(&allowed, &alias).unwrap();
        let cwd = ShellWorkingDirectory::resolve(&root, Path::new("hook-alias")).unwrap();
        assert_eq!(cwd.path(), allowed);
        std::fs::remove_file(&alias).unwrap();
        symlink(&blocked, &alias).unwrap();

        let executor = ToolExecutor::new(
            &root,
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        )
        .with_execution_settings(false, true)
        .with_permission_config(
            &serde_json::from_value(json!({
                "path": {"workspace":"readonly", "rules":{"<workspace>/blocked":"deny"}}
            }))
            .unwrap(),
        );
        let registered = RegisteredTool::new(
            "agena.shell".parse().unwrap(),
            agena_plugin_host::sdk::ToolDefinition {
                name: "exec".into(),
                contract: Default::default(),
                docs: Default::default(),
                runtime: Default::default(),
                tags: vec![],
                applies_to: Default::default(),
                mcp_exposure: None,
            },
        )
        .unwrap();
        let command = "pwd -P";
        let input_value = json!({"command":command, "description":"Show working directory", "workdir":cwd.path()});
        let invocation = agena_domain::ToolInvocation::new(
            "shell.exec",
            input_value.clone().try_into().unwrap(),
        );
        let mut checks = Vec::new();
        executor
            .collect_builtin_effect_checks(&mut checks, &registered, &invocation, Some(&cwd))
            .unwrap();
        assert_eq!(checks.len(), 1);
        assert!(
            matches!(&checks[0].action, agena_domain::PermissionAction::PathAccess { target_path, .. }
            if Path::new(target_path) == allowed)
        );
        assert_eq!(checks[0].decision, agena_domain::PermissionDecision::Allow);

        // Even reusing the authorized pathname after preflight must not
        // change the directory object that the foreground child enters.
        let renamed = root.join("renamed");
        std::fs::rename(&allowed, &renamed).unwrap();
        symlink(&blocked, &allowed).unwrap();
        let prepared = PreparedShellCommand {
            command: command.into(),
            cwd,
            env: HashMap::new(),
            launch: Some(ShellLaunchSpec {
                program: "/bin/sh".into(),
                dialect: ShellDialect::Sh,
                login: false,
                preamble: String::new(),
                source: String::new(),
                snapshot: String::new(),
            }),
        };
        let result = super::super::bash::execute_async(
            &executor,
            &serde_json::from_value(input_value).unwrap(),
            super::super::ToolRuntimeContext {
                prepared_shell_command: Some(prepared),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(Path::new(result.view.output_text.trim()), renamed);
    }
}
