use crate::part::ShellCommandInput;
use agena_domain::{ProcessShell, ProcessStatus};

use super::shell::ForegroundShellOutput;
use super::shell_tools::{prepare_command_async, validate_declared_filesystem_effects};
use super::{
    ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution, ToolPayloadOutput,
    ToolRuntimeContext,
};
use agena_tool::{
    ShellRequest,
    shell::{DEFAULT_SHELL_TIMEOUT_MS, powershell_command_for_windows},
};

pub(super) async fn execute_async(
    executor: &ToolExecutor,
    input: &ShellCommandInput,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    if !cfg!(windows) {
        return Err(ToolError::invalid_input(
            "powershell tool is only available on Windows".to_string(),
        ));
    }
    if input.command.trim().is_empty() {
        return Err(ToolError::invalid_input(
            "powershell command must not be empty".to_string(),
        ));
    }
    let effects = input.filesystem_effects();
    validate_declared_filesystem_effects(executor, "powershell", input.command.as_str(), &effects)?;
    let super::PreparedShellCommand {
        command, cwd, env, ..
    } = match context.prepared_shell_command {
        Some(prepared) => prepared,
        None => {
            prepare_command_async(
                executor,
                input,
                (context.session_id, context.call_id),
                ProcessShell::Powershell,
                "agena.shell.exec",
            )
            .await?
            .0
        }
    };
    let permission_key = context.session_id.zip(context.call_id);
    let bridge = match executor.shell_tool_bridge() {
        Some(backend) => Some(crate::shell_tool_bridge::ActiveShellToolBridge::start(
            backend,
            executor.cancellation_token().cloned(),
            permission_key,
        )?),
        None => None,
    };
    let mut request = ShellRequest {
        command: powershell_command_for_windows(&command),
        cwd: cwd.path().to_owned(),
        env,
        timeout_ms: Some(input.timeout_ms.unwrap_or(DEFAULT_SHELL_TIMEOUT_MS)),
    };
    if let Some(bridge) = &bridge {
        bridge.apply_env(&mut request.env);
    }
    (request.command, request.env) = crate::shell_sandbox::protect_with_overlay_async(
        executor,
        request.command,
        &request.cwd,
        input,
        request.env,
        bridge
            .as_ref()
            .map(crate::shell_tool_bridge::ActiveShellToolBridge::sandbox_overlay),
    )
    .await?;
    let _worker_permit = super::shell::acquire_worker_permit().await?;
    let execution = agena_async::permission_wait::scope(
        permission_key,
        executor.execute_shell_command_with_live(&request, &cwd, context.output.clone()),
    )
    .await?;
    let (bridge_receipts, bridge_attachments, bridge_attachments_omitted) = bridge
        .map(crate::shell_tool_bridge::ActiveShellToolBridge::shutdown_and_collect)
        .unwrap_or_default();
    executor.ensure_not_cancelled()?;
    let output_resource = context
        .output
        .as_ref()
        .map(super::ToolOutputStreams::reference);
    let mut rendered =
        render_execution(&request, execution, output_resource, input.max_output_bytes)?;
    if !bridge_receipts.is_empty()
        && let Ok(encoded) = serde_json::to_string(&bridge_receipts)
    {
        rendered
            .view
            .metadata
            .insert("tool_bridge_calls".to_owned(), encoded);
    }
    if bridge_attachments_omitted > 0 {
        rendered.view.metadata.insert(
            "tool_bridge_attachments_omitted".to_owned(),
            bridge_attachments_omitted.to_string(),
        );
    }
    rendered.view.attachments.extend(bridge_attachments);
    Ok(rendered)
}

fn render_execution(
    request: &ShellRequest,
    execution: ForegroundShellOutput,
    output_resource: Option<agena_domain::ContentRef>,
    max_output_bytes: Option<u32>,
) -> Result<ToolPayloadExecution, ToolError> {
    let run = &execution.output;
    let (mut trimmed_output, truncated) =
        execution.preview(&run.aggregated_output, max_output_bytes);
    if let Some(resource) = &output_resource {
        trimmed_output.push_str(&format!("\n\nOutput resource: {}", resource.resource_id));
    }

    let status_text = if run.timed_out {
        format!(
            "PowerShell command timed out after {} ms (exit_code={}).",
            request.timeout_ms.unwrap_or(DEFAULT_SHELL_TIMEOUT_MS),
            run.exit_code
        )
    } else {
        format!(
            "PowerShell command exited with code {} in {} ms.",
            run.exit_code,
            run.duration.as_millis()
        )
    };
    let display_output = if trimmed_output.trim().is_empty() {
        status_text.clone()
    } else {
        trimmed_output
    };

    let output = ToolPayloadOutput::Shell {
        output_resource,
        terminal: None,
        dropped_bytes: 0,
        action: "exec".to_string(),
        shell: Some(ProcessShell::Powershell),
        background: false,
        ready: false,
        process_id: None,
        status: Some(if run.timed_out {
            ProcessStatus::TimedOut
        } else {
            ProcessStatus::Exited
        }),
        output: Some(display_output.clone()),
        description: Some(status_text.clone()),
        events: Vec::new(),
        processes: Vec::new(),
        last_seq: 0,
        next_event_offset: 0,
        has_more: false,
        dropped_lines: 0,
        exit_code: Some(run.exit_code),
        completion_reason: Some(if run.timed_out { "timeout" } else { "exit" }.to_owned()),
    };
    let run_summary = if run.timed_out {
        format!("Timed out · {} ms", run.duration.as_millis())
    } else {
        format!("Exit {} · {} ms", run.exit_code, run.duration.as_millis())
    };
    let mut view = ToolExecutionView::simple("PowerShell", run_summary, display_output);
    execution.record_capture_metadata(&mut view);
    view.metadata
        .insert("exit_code".to_string(), run.exit_code.to_string());
    if let Some(cwd) = request
        .cwd
        .canonicalize()
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
    {
        view.metadata.insert("workdir".into(), cwd);
    }
    view.metadata
        .insert("timed_out".to_string(), run.timed_out.to_string());
    view.metadata.insert(
        "duration_ms".to_string(),
        run.duration.as_millis().to_string(),
    );
    view.metadata
        .insert("truncated".to_string(), truncated.to_string());
    view.metadata.insert("status".to_string(), status_text);
    Ok(ToolPayloadExecution::new(output, view))
}
