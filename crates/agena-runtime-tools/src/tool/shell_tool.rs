//! Shared Shell launch and lifecycle adapter for foreground commands, background jobs and interactive terminals.

static SHELL_READ_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
static SHELL_LAUNCH_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

async fn worker_permit(
    executor: &ToolExecutor,
    workers: &'static tokio::sync::Semaphore,
) -> Result<tokio::sync::SemaphorePermit<'static>, ToolError> {
    executor.ensure_not_cancelled()?;
    let acquire = workers.acquire();
    let cancelled = async {
        match executor.cancellation_token() {
            Some(token) => token.cancelled().await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = cancelled => Err(ToolError::Cancelled),
        result = acquire => result.map_err(|_| ToolError::plugin("shell worker pool is unavailable".to_owned())),
    }
}

async fn launch_worker_permit(
    executor: &ToolExecutor,
) -> Result<tokio::sync::SemaphorePermit<'static>, ToolError> {
    worker_permit(executor, &SHELL_LAUNCH_WORKERS).await
}

use crate::part::{ShellToolInput, ShellWatchInput, ShellWatchPolicy};
use agena_domain::{ProcessEvent, ProcessShell, ProcessStatus, ProcessStream, ProcessSummary};

use super::shell_tools::{
    inherited_environment, prepare_posix_launch, resolve_workdir_in_folder, shell_settings,
    validate_declared_filesystem_effects,
};
use super::{
    PreparedShellCommand, ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution,
    ToolPayloadOutput, ToolRuntimeContext, bash, powershell,
};
use crate::{
    MonitorError, MonitorRead, MonitorService, MonitorStart, MonitorStartParams as StartParams,
    MonitorStopOutcome,
};
use agena_tool::shell::powershell_command_for_windows;

enum ManagedLaunch {
    Spawn,
    Watch(ShellWatchPolicy),
    Open(crate::part::ShellOpenInput),
}

impl ManagedLaunch {
    fn tool_name(&self) -> &'static str {
        match self {
            Self::Spawn => "agena.shell.spawn",
            Self::Watch(_) => "agena.shell.watch",
            Self::Open(_) => "agena.shell.open",
        }
    }
}

pub(crate) fn execute(
    executor: &ToolExecutor,
    input: &ShellToolInput,
    context: ToolRuntimeContext,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<ToolPayloadExecution, ToolError> {
    match input {
        ShellToolInput::Exec { .. }
        | ShellToolInput::Spawn { .. }
        | ShellToolInput::Open { .. }
        | ShellToolInput::Wait { .. } => Err(ToolError::plugin(
            "shell launches and waits must execute through the async shell path".to_string(),
        )),
        ShellToolInput::List {} => {
            let registry = process_registry(executor)?;
            let owner = super::terminal_tool::owner(executor, context.session_id)?;
            Ok(render_list(
                registry
                    .list()
                    .into_iter()
                    .filter(|summary| registry.is_owned(&summary.process_id, &owner))
                    .collect(),
            ))
        }
        ShellToolInput::Watch { input } => {
            let ShellWatchInput::Process {
                process_id,
                policy,
                since_seq,
            } = input.as_ref()
            else {
                return Err(ToolError::plugin(
                    "watched launches require the async launch path",
                ));
            };
            let registry = process_registry(executor)?;
            let owner = super::terminal_tool::owner(executor, context.session_id)?;
            if !registry.is_owned(process_id, &owner) {
                return Err(into_tool_error(MonitorError::NotFound(process_id.clone())));
            }
            let summary = registry
                .configure_watch(process_id, policy.clone(), *since_seq)
                .map_err(into_tool_error)?;
            Ok(render_watch_update(summary, policy.is_some()))
        }
        ShellToolInput::Read { input: read } => read_output(
            executor,
            input,
            context.session_id,
            &read.process_id,
            crate::ProcessReadOptions {
                since_seq: read.since_seq,
                event_offset: read.event_offset,
                max_output_bytes: read.max_output_bytes,
                limit: read.limit,
                wait_ms: read.wait_ms,
            },
            read.include_screen,
            cancel,
        ),
        ShellToolInput::Stop { process_id } => {
            let registry = process_registry(executor)?;
            let owner = super::terminal_tool::owner(executor, context.session_id)?;
            if !registry.is_owned(process_id, &owner) {
                return Err(into_tool_error(MonitorError::NotFound(process_id.clone())));
            }
            if registry
                .terminals()
                .is_some_and(|terminals| terminals.contains(process_id))
            {
                return super::terminal_tool::execute(executor, input, context.session_id, cancel);
            }
            let stopped = registry
                .stop(process_id.as_str())
                .map_err(into_tool_error)?;
            Ok(render_stop(stopped))
        }
        ShellToolInput::Write { .. }
        | ShellToolInput::Resize { .. }
        | ShellToolInput::Signal { .. } => {
            super::terminal_tool::execute(executor, input, context.session_id, cancel)
        }
    }
}

pub(crate) async fn execute_async(
    executor: &ToolExecutor,
    input: &ShellToolInput,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    match input {
        ShellToolInput::Exec {
            shell: ProcessShell::Bash,
            command,
        } => execute_foreground_bash_async(executor, command, context).await,
        ShellToolInput::Exec {
            shell: ProcessShell::Powershell,
            command,
        } => {
            let execution = powershell::execute_async(executor, command, context).await?;
            normalize_foreground_execution(execution, ProcessShell::Powershell, command)
        }
        ShellToolInput::Spawn { shell, command } => {
            execute_managed_launch_async(executor, *shell, command, ManagedLaunch::Spawn, context)
                .await
        }
        ShellToolInput::Watch { input }
            if matches!(input.as_ref(), ShellWatchInput::Launch { .. }) =>
        {
            let ShellWatchInput::Launch {
                shell,
                command,
                policy,
            } = input.as_ref()
            else {
                unreachable!()
            };
            execute_managed_launch_async(
                executor,
                *shell,
                command,
                ManagedLaunch::Watch(policy.clone()),
                context,
            )
            .await
        }
        ShellToolInput::Open { input } => {
            execute_managed_launch_async(
                executor,
                input.shell,
                &input.command,
                ManagedLaunch::Open(input.as_ref().clone()),
                context,
            )
            .await
        }
        ShellToolInput::Wait { input } => execute_wait_async(executor, input, context).await,
        _ => {
            let worker_executor = executor.clone();
            let input = input.clone();
            // Long reads must never occupy every slot needed to stop a process.
            // At most sixteen ordinary workers block; out-of-band controls use
            // the runtime's remaining blocking capacity and never wait on them.
            let urgent = matches!(
                &input,
                ShellToolInput::Stop { .. } | ShellToolInput::Signal { .. }
            ) || matches!(&input, ShellToolInput::Watch { input } if matches!(input.as_ref(), ShellWatchInput::Process { policy: None, .. }));
            let worker_permit = if urgent {
                None
            } else {
                Some(
                    worker_permit(
                        executor,
                        if matches!(input, ShellToolInput::Read { .. }) {
                            &SHELL_READ_WORKERS
                        } else {
                            &SHELL_LAUNCH_WORKERS
                        },
                    )
                    .await?,
                )
            };
            super::terminal_tool::blocking(executor, move |cancel| {
                let _worker_permit = worker_permit;
                execute(&worker_executor, &input, context, &cancel)
            })
            .await
        }
    }
}

async fn execute_foreground_bash_async(
    executor: &ToolExecutor,
    command: &crate::part::ShellCommandInput,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let execution = bash::execute_async(executor, command, context).await?;
    normalize_foreground_execution(execution, ProcessShell::Bash, command)
}

fn normalize_foreground_execution(
    execution: ToolPayloadExecution,
    shell: ProcessShell,
    command: &crate::part::ShellCommandInput,
) -> Result<ToolPayloadExecution, ToolError> {
    let super::ToolPayloadExecution {
        output,
        mut view,
        apply_patch: _,
    } = execution;

    let (status, description, exit_code, output_text, completion_reason, output_resource) =
        match output {
            ToolPayloadOutput::Shell {
                status,
                description,
                exit_code,
                output,
                completion_reason,
                output_resource,
                ..
            } => (
                status.unwrap_or(ProcessStatus::Exited),
                description,
                exit_code,
                output.unwrap_or_else(|| view.output_text.clone()),
                completion_reason,
                output_resource,
            ),
            other => {
                return Err(ToolError::invalid_input(format!(
                    "shell.exec expected command output, got {other:?}"
                )));
            }
        };
    view.set_title(command_title("Execute", command));
    view.metadata.insert("shell".to_string(), shell.to_string());
    view.metadata
        .insert("background".to_string(), "false".to_string());
    view.metadata
        .insert("status".to_string(), status.to_string());

    let output = ToolPayloadOutput::Shell {
        output_resource,
        terminal: None,
        dropped_bytes: 0,
        action: "exec".to_string(),
        shell: Some(shell),
        background: false,
        ready: false,
        process_id: None,
        status: Some(status),
        output: Some(output_text),
        description,
        events: Vec::new(),
        processes: Vec::new(),
        last_seq: 0,
        next_event_offset: 0,
        has_more: false,
        dropped_lines: 0,
        exit_code,
        completion_reason,
    };
    Ok(ToolPayloadExecution::new(output, view))
}

async fn execute_managed_launch_async(
    executor: &ToolExecutor,
    shell: ProcessShell,
    command: &crate::part::ShellCommandInput,
    mode: ManagedLaunch,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    let effects = command.filesystem_effects();
    let tool_name = mode.tool_name();
    validate_declared_filesystem_effects(executor, tool_name, command.command.as_str(), &effects)?;
    let cwd = resolve_workdir_in_folder(
        executor,
        command.workdir.as_deref(),
        command.folder.as_deref(),
    )?;
    let activity_kind = if matches!(&mode, ManagedLaunch::Open(_)) {
        agena_storage::kernel::BackgroundActivityKind::Terminal
    } else {
        agena_storage::kernel::BackgroundActivityKind::Process
    };
    let content_kind = if matches!(&mode, ManagedLaunch::Open(_)) {
        agena_domain::ContentKind::Terminal
    } else {
        agena_domain::ContentKind::Log
    };
    let activity_context = context.clone();
    let ToolRuntimeContext {
        session_id,
        call_id,
        prepared_shell_command,
        ..
    } = context;
    let reserved_process_id = session_id
        .zip(call_id)
        .map(|(session_id, call_id)| crate::managed_process_id(session_id, call_id));
    let prepared = match shell {
        ProcessShell::Bash => match prepared_shell_command {
            Some(prepared) => Some(prepared),
            None => match (session_id, call_id) {
                (Some(session_id), Some(call_id)) => {
                    bash::prepare_command_async(executor, command, session_id, call_id, tool_name)
                        .await?
                }
                _ => None,
            },
        },
        ProcessShell::Powershell => None,
    };
    let prepared_env = prepared.as_ref().map(|prepared| prepared.env.clone());
    let prepared_launch = prepared
        .as_ref()
        .and_then(|prepared| prepared.launch.clone());
    let (final_command, final_cwd) = finalize_background_command(shell, command, cwd, prepared)?;
    let (env, launch) = match prepared_env {
        Some(env) => (env, prepared_launch),
        None => {
            let mut env = inherited_environment();
            let launch = match shell {
                ProcessShell::Bash => Some(prepare_posix_launch(shell_settings(), &mut env).await?),
                ProcessShell::Powershell => None,
            };
            env.extend(
                executor
                    .shell_env_overrides_async(&final_cwd, session_id, call_id)
                    .await?,
            );
            (env, launch)
        }
    };

    let worker_executor = executor.clone();
    let worker_command = command.clone();
    let worker_permit = launch_worker_permit(executor).await?;
    let output = activity_context
        .begin_activity_output(
            activity_kind,
            activity_label(command, tool_name),
            content_kind,
        )
        .await?;
    let launch_output = output.clone();
    let result = super::terminal_tool::blocking(executor, move |cancel| {
        let _worker_permit = worker_permit;
        let process_owner = super::terminal_tool::owner(&worker_executor, session_id)?;
        if let ManagedLaunch::Open(terminal_input) = mode {
            return super::terminal_tool::start_prepared(
                &worker_executor,
                shell,
                &terminal_input,
                final_command,
                final_cwd,
                env,
                launch.as_ref(),
                reserved_process_id,
                process_owner,
                output,
                cancel,
            );
        }
        execute_spawn_prepared(
            &worker_executor,
            shell,
            &worker_command,
            match &mode {
                ManagedLaunch::Watch(policy) => Some(policy),
                _ => None,
            },
            PreparedShellCommand {
                command: final_command,
                cwd: final_cwd,
                env,
                launch,
            },
            SpawnDestination {
                reserved_process_id,
                owner: process_owner,
                output,
            },
            &cancel,
        )
    })
    .await;
    if let (Err(error), Some(output)) = (&result, launch_output) {
        let diagnostic = error.to_string();
        tokio::spawn(async move {
            output.fail_activity(diagnostic).await;
        });
    }
    result
}

struct SpawnDestination {
    reserved_process_id: Option<String>,
    owner: crate::TerminalOwner,
    output: Option<crate::tool::ToolOutputStreams>,
}

fn execute_spawn_prepared(
    executor: &ToolExecutor,
    shell: ProcessShell,
    command: &crate::part::ShellCommandInput,
    watch: Option<&ShellWatchPolicy>,
    prepared: PreparedShellCommand,
    destination: SpawnDestination,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<ToolPayloadExecution, ToolError> {
    let SpawnDestination {
        reserved_process_id,
        owner,
        output,
    } = destination;
    let PreparedShellCommand {
        command: final_command,
        cwd: final_cwd,
        mut env,
        launch,
    } = prepared;
    let argv = crate::shell_sandbox::protect(
        executor,
        match launch.as_ref() {
            Some(spec) => spec.argv(final_command.as_str()),
            None if shell == ProcessShell::Powershell => {
                powershell_command_for_windows(&final_command)
            }
            None => agena_tool::shell::shell_command_for_platform(&final_command),
        },
        &final_cwd,
        command,
        &mut env,
    )?;
    let registry = process_registry(executor)?;
    let started = registry
        .start_confirmed(
            StartParams {
                output,
                owner: Some(owner),
                argv: Some(argv),
                process_id: reserved_process_id,
                command: final_command,
                description: command.description.clone(),
                workdir: final_cwd,
                timeout_ms: command.timeout_ms,
                persistent: command.timeout_ms.is_none(),
                monitored: watch.is_some(),
                watch: watch.cloned(),
                include_pattern: None,
                success_pattern: None,
                failure_pattern: None,
                quiet_period_ms: None,
                max_buffered_lines: None,
                capture_stderr: true,
                env,
            },
            cancel,
        )
        .map_err(into_tool_error)?;
    let mut execution = render_spawn(started, shell, command, watch.is_some());
    if let Some(spec) = launch.as_ref() {
        for (key, value) in spec.metadata() {
            execution.view.metadata.insert(key, value);
        }
    }
    Ok(execution)
}

fn read_output(
    executor: &ToolExecutor,
    input: &ShellToolInput,
    session_id: Option<i64>,
    process_id: &str,
    options: crate::ProcessReadOptions,
    include_screen: bool,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<ToolPayloadExecution, ToolError> {
    let registry = process_registry(executor)?;
    let owner = super::terminal_tool::owner(executor, session_id)?;
    if !registry.is_owned(process_id, &owner) {
        return Err(into_tool_error(MonitorError::NotFound(process_id.into())));
    }
    if registry
        .terminals()
        .is_some_and(|terminals| terminals.contains(process_id))
    {
        return super::terminal_tool::execute(executor, input, session_id, cancel);
    }
    if include_screen {
        return Err(ToolError::invalid_input(
            "include_screen is available only for shell.open terminals",
        ));
    }
    let read = registry
        .read_output_cancellable(process_id, options, cancel)
        .map_err(into_tool_error)?;
    Ok(render_logs(read, input.action()))
}

async fn wait_for_session_user_input(tool: Option<&agena_storage::kernel::ToolHandle>) {
    match tool {
        Some(handle) => {
            if handle.wait_for_queued_user_input().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

async fn execute_wait_async(
    executor: &ToolExecutor,
    input: &crate::part::ShellWaitInput,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    executor.ensure_not_cancelled()?;
    let registry = process_registry(executor)?;
    let owner = super::terminal_tool::owner(executor, context.session_id)?;
    if !registry.is_owned(&input.process_id, &owner) {
        return Err(into_tool_error(MonitorError::NotFound(
            input.process_id.clone(),
        )));
    }
    let cancel = executor.cancellation_token();
    let cancelled = async {
        match cancel.as_ref() {
            Some(token) => token.cancelled().await,
            None => std::future::pending::<()>().await,
        }
    };
    let timeout = std::time::Duration::from_millis(input.timeout_ms);
    let started = std::time::Instant::now();

    if let Some(terminals) = registry.terminals()
        && terminals.contains(&input.process_id)
    {
        let mut handle = terminals
            .wait_handle(&input.process_id, &owner)
            .map_err(into_tool_error)?;
        let wake_reason = tokio::select! {
            biased;
            _ = cancelled => return Err(ToolError::Cancelled),
            _ = handle.wait_exited() => crate::ShellWakeReason::Exited,
            _ = wait_for_session_user_input(context.tool.as_ref()) => crate::ShellWakeReason::UserInput,
            _ = tokio::time::sleep(timeout) => crate::ShellWakeReason::Timeout,
        };
        executor.ensure_not_cancelled()?;
        let waited_ms = started.elapsed().as_millis() as u64;
        let snapshot = handle.collect_snapshot(
            wake_reason,
            input.max_output_bytes,
            input.include_screen,
            waited_ms,
        );
        return Ok(super::terminal_tool::render_wait(
            snapshot,
            input.include_screen,
        ));
    }

    if input.include_screen {
        return Err(ToolError::invalid_input(
            "include_screen is available only for shell.open terminals",
        ));
    }
    let mut handle = registry
        .wait_handle(&input.process_id)
        .map_err(into_tool_error)?;
    let wake_reason = tokio::select! {
        biased;
        _ = cancelled => return Err(ToolError::Cancelled),
        _ = handle.wait_exited() => crate::ShellWakeReason::Exited,
        _ = wait_for_session_user_input(context.tool.as_ref()) => crate::ShellWakeReason::UserInput,
        _ = tokio::time::sleep(timeout) => crate::ShellWakeReason::Timeout,
    };
    executor.ensure_not_cancelled()?;
    let waited_ms = started.elapsed().as_millis() as u64;
    let snapshot = handle.collect_snapshot(wake_reason, input.max_output_bytes, waited_ms);
    Ok(render_monitor_wait(snapshot))
}

fn render_monitor_wait(snapshot: crate::MonitorWaitSnapshot) -> ToolPayloadExecution {
    let read = snapshot.read;
    let process_id = read.monitor_id.clone();
    let status = read.status;
    let events = read.events;
    let mut body = format!(
        "Wait on background job {} resumed (wake_reason={}, status={}, waited_ms={}, elapsed_ms={}, idle_ms={}, last_seq={}{}{}).",
        process_id,
        snapshot.wake_reason.as_str(),
        status,
        snapshot.waited_ms,
        snapshot.elapsed_ms,
        snapshot.idle_ms,
        read.last_seq,
        read.exit_code
            .map(|code| format!(", exit={code}"))
            .unwrap_or_default(),
        read.completion_reason
            .as_ref()
            .map(|reason| format!(", reason={reason}"))
            .unwrap_or_default(),
    );
    if snapshot.omitted_events > 0 {
        body.push_str(&format!(
            "\n[showing the latest tail; {} earlier unread event(s) omitted from this preview — use shell.read(since_seq=...) or output_resource to inspect earlier logs]",
            snapshot.omitted_events
        ));
    }
    if !events.is_empty() {
        body.push('\n');
        body.push_str(&format_process_events(
            process_id.as_str(),
            status,
            events.as_slice(),
            read.last_seq,
            read.has_more,
            read.dropped_lines,
            read.exit_code,
            read.completion_reason.as_deref(),
        ));
    } else if status == ProcessStatus::Running {
        body.push_str("\nNo new output during this wait window.");
    }
    if let Some(resource) = &read.output_resource {
        body.push_str(&format!("\nOutput resource: {}", resource.resource_id));
    }
    match snapshot.wake_reason {
        crate::ShellWakeReason::Exited => {}
        crate::ShellWakeReason::UserInput => {
            body.push_str("\nWait interrupted by new user input; the background job is still running. Address the user first, then call shell.wait again or stop it with shell.stop.");
        }
        crate::ShellWakeReason::Timeout => {
            body.push_str("\nProcess is still running (wait timeout never stops it). Call shell.wait again for another check, shell.stop to terminate, or end your turn if only waiting remains so system_notification wakes you when it completes.");
        }
    }

    let summary = match snapshot.wake_reason {
        crate::ShellWakeReason::Exited => read
            .exit_code
            .map(|code| format!("{status} · exit {code}"))
            .unwrap_or_else(|| status.to_string()),
        crate::ShellWakeReason::Timeout => {
            format!("running · waited {}s", snapshot.waited_ms / 1000)
        }
        crate::ShellWakeReason::UserInput => "running · user input".to_string(),
    };
    let mut view = ToolExecutionView::simple("Wait for process", summary, body);
    view.metadata
        .insert("process_id".to_string(), process_id.clone());
    view.metadata
        .insert("status".to_string(), status.to_string());
    view.metadata.insert(
        "wake_reason".to_string(),
        snapshot.wake_reason.as_str().to_string(),
    );
    view.metadata
        .insert("waited_ms".to_string(), snapshot.waited_ms.to_string());
    view.metadata
        .insert("elapsed_ms".to_string(), snapshot.elapsed_ms.to_string());
    view.metadata
        .insert("idle_ms".to_string(), snapshot.idle_ms.to_string());
    view.metadata
        .insert("event_count".to_string(), events.len().to_string());
    view.metadata.insert(
        "omitted_events".to_string(),
        snapshot.omitted_events.to_string(),
    );
    view.metadata
        .insert("last_seq".to_string(), read.last_seq.to_string());
    view.metadata
        .insert("has_more".to_string(), read.has_more.to_string());
    view.metadata
        .insert("dropped_lines".to_string(), read.dropped_lines.to_string());
    if let Some(code) = read.exit_code {
        view.metadata
            .insert("exit_code".to_string(), code.to_string());
    }
    if let Some(reason) = read.completion_reason.as_ref() {
        view.metadata
            .insert("completion_reason".to_string(), reason.clone());
    }

    let output = ToolPayloadOutput::Shell {
        terminal: None,
        dropped_bytes: 0,
        action: "wait".to_string(),
        output_resource: read.output_resource.clone(),
        shell: None,
        background: true,
        ready: read.ready,
        process_id: Some(process_id),
        status: Some(status),
        output: None,
        description: None,
        events,
        processes: Vec::new(),
        last_seq: read.last_seq,
        next_event_offset: read.next_event_offset,
        has_more: read.has_more,
        dropped_lines: read.dropped_lines,
        exit_code: read.exit_code,
        completion_reason: read.completion_reason,
    };
    ToolPayloadExecution::new(output, view)
}

fn render_watch_update(summary: ProcessSummary, enabled: bool) -> ToolPayloadExecution {
    let mut view = ToolExecutionView::simple(
        "Configure process watch",
        if enabled {
            "Watch updated"
        } else {
            "Watch removed"
        },
        format!(
            "{}: process_id={}, status={}, ready={}. The existing process continues and its original completion notification remains active. Read output with shell.read; stop the process with shell.stop.",
            if enabled {
                "Replaced output watch"
            } else {
                "Removed output watch"
            },
            summary.process_id,
            summary.status,
            summary.ready
        ),
    );
    insert_summary_metadata(&mut view, &summary);
    let output = ToolPayloadOutput::Shell {
        action: if enabled {
            "watch_update"
        } else {
            "watch_remove"
        }
        .into(),
        output_resource: summary.output_resource.clone(),
        terminal: None,
        dropped_bytes: 0,
        shell: None,
        background: true,
        ready: summary.ready,
        process_id: Some(summary.process_id),
        status: Some(summary.status),
        output: None,
        description: None,
        events: Vec::new(),
        processes: Vec::new(),
        last_seq: 0,
        next_event_offset: 0,
        has_more: summary.last_seq > 0,
        dropped_lines: summary.dropped_lines,
        exit_code: summary.exit_code,
        completion_reason: summary.completion_reason,
    };
    ToolPayloadExecution::new(output, view)
}

fn finalize_background_command(
    shell: ProcessShell,
    command: &crate::part::ShellCommandInput,
    cwd: std::path::PathBuf,
    prepared: Option<PreparedShellCommand>,
) -> Result<(String, std::path::PathBuf), ToolError> {
    match shell {
        ProcessShell::Bash => Ok(prepared
            .map(|prepared| (prepared.command, prepared.cwd))
            .unwrap_or_else(|| (command.command.clone(), cwd))),
        ProcessShell::Powershell => {
            if !cfg!(windows) {
                return Err(ToolError::invalid_input(
                    "powershell tool is only available on Windows".to_string(),
                ));
            }
            Ok((command.command.clone(), cwd))
        }
    }
}

fn process_registry(executor: &ToolExecutor) -> Result<&dyn MonitorService, ToolError> {
    executor
        .monitor_registry()
        .map(|registry| registry.as_ref())
        .ok_or_else(|| {
            ToolError::invalid_input(
                "background process registry is not enabled in this runtime".to_string(),
            )
        })
}

fn into_tool_error(err: MonitorError) -> ToolError {
    match err {
        MonitorError::NotFound(_) | MonitorError::Invalid(_) => {
            ToolError::invalid_input_error(&err)
        }
        MonitorError::InvalidPattern(e) => ToolError::InvalidRegexPattern(e),
        MonitorError::RuntimeMissing => ToolError::invalid_input_error(&err),
    }
}

fn activity_label(command: &crate::part::ShellCommandInput, tool_name: &str) -> String {
    // Description is optional in the public shell contract. The durable
    // activity requires a nonempty label of at most 1024 UTF-8 bytes, even when
    // callers omit it or supply a longer description/command.
    let subject = [
        command.description.as_str(),
        command.command.as_str(),
        tool_name,
    ]
    .into_iter()
    .map(str::trim)
    .find(|value| !value.is_empty())
    .unwrap_or("shell");
    let mut end = subject.len().min(1024);
    while !subject.is_char_boundary(end) {
        end -= 1;
    }
    subject[..end].to_owned()
}

fn command_title(action: &str, command: &crate::part::ShellCommandInput) -> String {
    let subject = if command.description.trim().is_empty() {
        command.command.trim()
    } else {
        command.description.trim()
    };
    format!("{action} command · {subject}")
}

fn render_spawn(
    started: MonitorStart,
    shell: ProcessShell,
    command: &crate::part::ShellCommandInput,
    watched: bool,
) -> ToolPayloadExecution {
    let summary = started.summary;
    let action = if watched { "watch" } else { "spawn" };
    let title = command_title(if watched { "Watch" } else { "Spawn" }, command);
    let notifications = if watched {
        "Readiness notifies once without ending the process; include_pattern notifies once by default. No ordinary output is notified without an include_pattern. Completion is delivered once."
    } else {
        "You will receive one system_notification when it ends."
    };
    let body = format!(
        "Started background shell job {} (status={}). Continue other work now. {notifications} When only waiting remains, use shell.wait(process_id, timeout_ms) to wait for completion or periodic progress checks, or end your turn to let system_notification wake you on completion. Use shell.read for incremental diagnostics and shell.stop for cleanup.",
        summary.process_id, summary.status
    );
    let mut view = ToolExecutionView::simple(
        title,
        format!(
            "{} · {}",
            if watched { "Watching" } else { "Background" },
            summary.status
        ),
        body,
    );
    insert_summary_metadata(&mut view, &summary);
    view.metadata.insert("shell".to_string(), shell.to_string());
    view.metadata
        .insert("monitored".to_string(), watched.to_string());

    let output = ToolPayloadOutput::Shell {
        terminal: None,
        dropped_bytes: 0,
        action: action.to_string(),
        output_resource: summary.output_resource.clone(),
        shell: Some(shell),
        background: true,
        ready: summary.ready,
        process_id: Some(summary.process_id.clone()),
        status: Some(summary.status),
        output: None,
        description: None,
        events: Vec::new(),
        processes: Vec::new(),
        // A launch receipt has consumed no output. Returning the registry's
        // current cursor would make the first explicit replay skip startup logs.
        last_seq: 0,
        next_event_offset: 0,
        has_more: summary.last_seq > 0,
        dropped_lines: summary.dropped_lines,
        exit_code: summary.exit_code,
        completion_reason: summary.completion_reason.clone(),
    };
    ToolPayloadExecution::new(output, view)
}

fn render_list(processes: Vec<ProcessSummary>) -> ToolPayloadExecution {
    let body = if processes.is_empty() {
        "No shell jobs or interactive terminals registered in this session.".to_string()
    } else {
        let mut lines = vec![format!("{} shell job(s)/terminal(s):", processes.len())];
        for summary in &processes {
            lines.push(format!(
                "- {id} [{status}] kind={kind} buffered={buf} last_seq={seq} dropped={dropped}{exit}{reason} :: {command}",
                id = summary.process_id,
                status = summary.status,
                kind = if summary.tty { "terminal" } else if summary.monitored { "watch" } else { "background" },
                buf = summary.buffered_lines,
                seq = summary.last_seq,
                dropped = summary.dropped_lines,
                exit = summary
                    .exit_code
                    .map(|c| format!(" exit={c}"))
                    .unwrap_or_default(),
                reason = summary
                    .completion_reason
                    .as_ref()
                    .map(|reason| format!(" reason={reason}"))
                    .unwrap_or_default(),
                command = summary.command,
            ));
        }
        lines.join("\n")
    };

    let mut view = ToolExecutionView::simple(
        "List processes",
        format!("{} processes", processes.len()),
        body,
    );
    view.metadata
        .insert("count".to_string(), processes.len().to_string());

    let output = ToolPayloadOutput::Shell {
        terminal: None,
        dropped_bytes: 0,
        action: "list".to_string(),
        output_resource: None,
        shell: None,
        background: true,
        ready: false,
        process_id: None,
        status: None,
        output: None,
        description: None,
        events: Vec::new(),
        processes,
        last_seq: 0,
        next_event_offset: 0,
        has_more: false,
        dropped_lines: 0,
        exit_code: None,
        completion_reason: None,
    };
    ToolPayloadExecution::new(output, view)
}

fn render_logs(read: MonitorRead, action: &str) -> ToolPayloadExecution {
    // Slicing happens before consumption in the process registry. A partial
    // event carries its byte cursor, never silently advancing past unseen text.
    let process_id = read.monitor_id.clone();
    let status = read.status;
    let events = read.events;
    let mut body = format_process_events(
        process_id.as_str(),
        status,
        events.as_slice(),
        read.last_seq,
        read.has_more,
        read.dropped_lines,
        read.exit_code,
        read.completion_reason.as_deref(),
    );
    if let Some(resource) = &read.output_resource {
        body.push_str(&format!("\nOutput resource: {}", resource.resource_id));
    }
    if read.next_event_offset != 0 {
        body.push_str(&format!("\n[partial event: continue with since_seq={} and event_offset={} (next_event_offset); no remaining text was discarded]", read.last_seq, read.next_event_offset));
    }
    let log_summary = if read.has_more {
        format!("{} events · {} · more available", events.len(), status)
    } else {
        format!("{} events · {}", events.len(), status)
    };
    let mut view = ToolExecutionView::simple("Process logs", log_summary, body);
    view.metadata
        .insert("process_id".to_string(), process_id.clone());
    view.metadata
        .insert("status".to_string(), status.to_string());
    view.metadata
        .insert("event_count".to_string(), events.len().to_string());
    view.metadata
        .insert("last_seq".to_string(), read.last_seq.to_string());
    view.metadata
        .insert("has_more".to_string(), read.has_more.to_string());
    view.metadata
        .insert("dropped_lines".to_string(), read.dropped_lines.to_string());
    if let Some(code) = read.exit_code {
        view.metadata
            .insert("exit_code".to_string(), code.to_string());
    }
    if let Some(reason) = read.completion_reason.as_ref() {
        view.metadata
            .insert("completion_reason".to_string(), reason.clone());
    }

    let output = ToolPayloadOutput::Shell {
        terminal: None,
        dropped_bytes: 0,
        action: action.to_string(),
        output_resource: read.output_resource.clone(),
        shell: None,
        background: true,
        ready: read.ready,
        process_id: Some(process_id),
        status: Some(status),
        output: None,
        description: None,
        events,
        processes: Vec::new(),
        last_seq: read.last_seq,
        next_event_offset: read.next_event_offset,
        has_more: read.has_more,
        dropped_lines: read.dropped_lines,
        exit_code: read.exit_code,
        completion_reason: read.completion_reason,
    };
    ToolPayloadExecution::new(output, view)
}

fn render_stop(stop: MonitorStopOutcome) -> ToolPayloadExecution {
    let summary = stop.summary;
    let title = "Stop process";
    let body = format!(
        "Stopped managed process {} (status={}{}{}).",
        summary.process_id,
        summary.status,
        summary
            .exit_code
            .map(|code| format!(", exit={code}"))
            .unwrap_or_default(),
        summary
            .completion_reason
            .as_ref()
            .map(|reason| format!(", reason={reason}"))
            .unwrap_or_default(),
    );
    let stop_summary = summary
        .exit_code
        .map(|code| format!("{} · exit {code}", summary.status))
        .unwrap_or_else(|| summary.status.to_string());
    let mut view = ToolExecutionView::simple(title, stop_summary, body);
    insert_summary_metadata(&mut view, &summary);

    let output = ToolPayloadOutput::Shell {
        terminal: None,
        dropped_bytes: 0,
        action: "stop".to_string(),
        output_resource: summary.output_resource.clone(),
        shell: None,
        background: true,
        ready: summary.ready,
        process_id: Some(summary.process_id.clone()),
        status: Some(summary.status),
        output: None,
        description: None,
        events: Vec::new(),
        processes: vec![summary.clone()],
        last_seq: summary.last_seq,
        next_event_offset: 0,
        has_more: false,
        dropped_lines: summary.dropped_lines,
        exit_code: summary.exit_code,
        completion_reason: summary.completion_reason.clone(),
    };
    ToolPayloadExecution::new(output, view)
}

fn format_process_events(
    process_id: &str,
    status: ProcessStatus,
    events: &[ProcessEvent],
    last_seq: u64,
    has_more: bool,
    dropped_lines: u64,
    exit_code: Option<i32>,
    completion_reason: Option<&str>,
) -> String {
    if events.is_empty() {
        return format!(
            "No new log events for {} since seq {} (status={}, has_more={}{}).",
            process_id,
            last_seq,
            status,
            has_more,
            completion_reason
                .map(|reason| format!(", reason={reason}"))
                .unwrap_or_default()
        );
    }
    let mut lines = Vec::with_capacity(events.len() + 2);
    lines.push(format!(
        "{} log event(s), seq window ..{}, status={}, has_more={}, dropped={}{}{}:",
        events.len(),
        last_seq,
        status,
        has_more,
        dropped_lines,
        exit_code
            .map(|code| format!(", exit={code}"))
            .unwrap_or_default(),
        completion_reason
            .map(|reason| format!(", reason={reason}"))
            .unwrap_or_default(),
    ));
    for event in events {
        let stream = match event.stream {
            ProcessStream::Stdout => "out",
            ProcessStream::Stderr => "err",
        };
        lines.push(format!("#{:>5} {} {}", event.seq, stream, event.line));
    }
    if has_more {
        lines.push(
            "(more log events available — call logs again with the returned last_seq)".into(),
        );
    }
    lines.join("\n")
}

fn insert_summary_metadata(view: &mut ToolExecutionView, summary: &ProcessSummary) {
    view.metadata
        .insert("process_id".into(), summary.process_id.clone());
    view.metadata
        .insert("status".into(), summary.status.to_string());
    view.metadata
        .insert("background".into(), summary.background.to_string());
    view.metadata
        .insert("monitored".into(), summary.monitored.to_string());
    view.metadata
        .insert("started_at_ms".into(), summary.started_at_ms.to_string());
    if let Some(ended) = summary.ended_at_ms {
        view.metadata
            .insert("ended_at_ms".into(), ended.to_string());
    }
    view.metadata
        .insert("buffered_lines".into(), summary.buffered_lines.to_string());
    view.metadata
        .insert("last_seq".into(), summary.last_seq.to_string());
    view.metadata
        .insert("dropped_lines".into(), summary.dropped_lines.to_string());
    if let Some(code) = summary.exit_code {
        view.metadata.insert("exit_code".into(), code.to_string());
    }
    if let Some(reason) = summary.completion_reason.as_ref() {
        view.metadata
            .insert("completion_reason".into(), reason.clone());
    }
}

#[cfg(test)]
mod activity_label_tests {
    use super::activity_label;
    use crate::part::ShellLaunchInput;
    use serde_json::json;

    #[test]
    fn omitted_or_blank_description_uses_command_then_tool_name() {
        let mut input: ShellLaunchInput = serde_json::from_value(json!({
            "command": "  printf ready\n", "reads": [], "writes": [], "network": []
        }))
        .unwrap();
        assert!(input.command.description.is_empty());
        assert_eq!(
            activity_label(&input.command, "agena.shell.spawn"),
            "printf ready"
        );

        input.command.description = " \t\u{3000}\n".into();
        assert_eq!(
            activity_label(&input.command, "agena.shell.watch"),
            "printf ready"
        );
        input.command.command = "\r\n\t ".into();
        assert_eq!(
            activity_label(&input.command, "agena.shell.open"),
            "agena.shell.open"
        );

        input.command.description = "  build local fixture  ".into();
        assert_eq!(
            activity_label(&input.command, "agena.shell.spawn"),
            "build local fixture"
        );
    }

    #[test]
    fn labels_respect_storage_byte_limit_without_splitting_unicode() {
        let mut input: ShellLaunchInput = serde_json::from_value(json!({
            "command": "printf ready", "description": "界".repeat(400)
        }))
        .unwrap();
        let label = activity_label(&input.command, "agena.shell.spawn");
        assert_eq!(label, "界".repeat(341));
        assert_eq!(label.len(), 1023);

        input.command.description.clear();
        input.command.command = format!("{}🚀tail", "a".repeat(1021));
        assert_eq!(
            activity_label(&input.command, "agena.shell.spawn"),
            "a".repeat(1021)
        );

        input.command.description = "🚀".repeat(256);
        let exact = activity_label(&input.command, "agena.shell.spawn");
        assert_eq!(exact, input.command.description);
        assert_eq!(exact.len(), 1024);
        input.command.description.push('界');
        assert_eq!(activity_label(&input.command, "agena.shell.spawn"), exact);
    }
}
