use super::shell::ForegroundShellOutput;
use super::shell_tools::{
    ExitInterpretation, analyze_command, validate_declared_filesystem_effects,
};
use agena_tool::{
    ShellRequest,
    shell::{DEFAULT_SHELL_TIMEOUT_MS, shell_command_for_platform},
    shell_analysis::{CommandAnalysis, interpret_exit_code},
};

use crate::part::ShellCommandInput;
use agena_domain::{ProcessShell, ProcessStatus};
use agena_plugin_host::CommandAfterInput;

use super::{
    ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution, ToolPayloadOutput,
    ToolRuntimeContext,
};

pub(super) async fn execute_async(
    executor: &ToolExecutor,
    input: &ShellCommandInput,
    context: ToolRuntimeContext,
) -> Result<ToolPayloadExecution, ToolError> {
    if input.command.trim().is_empty() {
        return Err(ToolError::invalid_input(
            "bash command must not be empty".to_string(),
        ));
    }
    let analysis = analyze_command(input.command.as_str());
    let effects = input.filesystem_effects();
    validate_declared_filesystem_effects(executor, "bash", input.command.as_str(), &effects)?;
    let super::PreparedShellCommand {
        command: final_command,
        cwd: final_cwd,
        env,
        launch,
    } = match context.prepared_shell_command {
        Some(prepared) => prepared,
        None => {
            super::shell_tools::prepare_command_async(
                executor,
                input,
                (context.session_id, context.call_id),
                ProcessShell::Bash,
                "agena.shell.exec",
            )
            .await?
            .0
        }
    };
    let final_analysis = analyze_command(final_command.as_str());
    let command_rewritten = final_command != input.command;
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
        // The resolved launch owns the program and the login flag; callers that
        // never resolved a user shell keep the historical platform default.
        command: match launch.as_ref() {
            Some(spec) => spec.argv(final_command.as_str()),
            None => shell_command_for_platform(&final_command),
        },
        cwd: final_cwd.path().to_owned(),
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
        executor.execute_shell_command_with_live(&request, &final_cwd, context.output.clone()),
    )
    .await?;
    let (bridge_receipts, bridge_attachments, bridge_attachments_omitted) = bridge
        .map(crate::shell_tool_bridge::ActiveShellToolBridge::shutdown_and_collect)
        .unwrap_or_default();
    executor.ensure_not_cancelled()?;

    let run = &execution.output;
    let hook_input = CommandAfterInput {
        session_id: context.session_id,
        command: "sh".to_string(),
        args: vec!["-c".to_string(), final_command.clone()],
        cwd: request.cwd.clone(),
        exit_code: Some(run.exit_code),
        stdout: run.stdout.clone(),
        stderr: run.stderr.clone(),
        timed_out: run.timed_out,
    };
    let aggregated_for_display = match executor
        .plugin_manager()
        .dispatch_command_after(hook_input)
        .await
    {
        Ok(after) if after.stdout.is_empty() => after.stderr,
        Ok(after) if after.stderr.is_empty() => after.stdout,
        Ok(after) => format!("{}\n{}", after.stdout, after.stderr),
        Err(err) => {
            tracing::warn!(
                target: "agena_plugin_host::command_after",
                "shell.after hook failed (continuing): {err}"
            );
            run.aggregated_output.clone()
        }
    };
    let output_resource = context
        .output
        .as_ref()
        .map(super::ToolOutputStreams::reference);
    let mut rendered = render_execution(
        input,
        analysis,
        final_analysis,
        command_rewritten,
        final_command,
        &request,
        execution,
        aggregated_for_display,
        launch.as_ref(),
        output_resource,
    )?;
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

#[allow(clippy::too_many_arguments)]
fn render_execution(
    input: &ShellCommandInput,
    analysis: CommandAnalysis,
    final_analysis: CommandAnalysis,
    command_rewritten: bool,
    final_command: String,
    request: &ShellRequest,
    execution: ForegroundShellOutput,
    aggregated_for_display: String,
    launch: Option<&agena_tool::shell::ShellLaunchSpec>,
    output_resource: Option<agena_domain::ContentRef>,
) -> Result<ToolPayloadExecution, ToolError> {
    let (mut trimmed_output, truncated) =
        execution.preview(&aggregated_for_display, input.max_output_bytes);
    let run = &execution.output;
    if let Some(resource) = &output_resource {
        trimmed_output.push_str(&format!("\n\nOutput resource: {}", resource.resource_id));
    }
    let exit_interpretation = interpret_exit_code(&analysis, run.exit_code, run.timed_out);

    let status_text = if run.timed_out {
        format!(
            "Command timed out after {} ms (exit_code={}).",
            request.timeout_ms.unwrap_or(DEFAULT_SHELL_TIMEOUT_MS),
            run.exit_code
        )
    } else if matches!(exit_interpretation, ExitInterpretation::NoMatches) {
        format!(
            "Command completed with no matches (exit_code={}) in {} ms.",
            run.exit_code,
            run.duration.as_millis()
        )
    } else if matches!(exit_interpretation, ExitInterpretation::DifferencesFound) {
        format!(
            "Command completed and found differences (exit_code={}) in {} ms.",
            run.exit_code,
            run.duration.as_millis()
        )
    } else {
        format!(
            "Command exited with code {} in {} ms.",
            run.exit_code,
            run.duration.as_millis()
        )
    };
    let display_output = if trimmed_output.trim().is_empty() {
        status_text.clone()
    } else {
        trimmed_output.clone()
    };

    let output = ToolPayloadOutput::Shell {
        output_resource,
        terminal: None,
        dropped_bytes: 0,
        action: "exec".to_string(),
        shell: Some(ProcessShell::Bash),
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

    let title = if input.description.trim().is_empty() {
        format!("Bash {}", input.command)
    } else {
        format!("Bash {}", input.description)
    };

    let run_summary = if run.timed_out {
        format!("Timed out · {} ms", run.duration.as_millis())
    } else {
        format!("Exit {} · {} ms", run.exit_code, run.duration.as_millis())
    };
    let mut view = ToolExecutionView::simple(title, run_summary, display_output);
    execution.record_capture_metadata(&mut view);
    if let Some(spec) = launch {
        for (key, value) in spec.metadata() {
            view.metadata.insert(key, value);
        }
    }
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
    view.metadata.insert(
        "duration_ms".to_string(),
        run.duration.as_millis().to_string(),
    );
    view.metadata
        .insert("timed_out".to_string(), run.timed_out.to_string());
    view.metadata
        .insert("truncated".to_string(), truncated.to_string());
    view.metadata.insert(
        "command_classification".to_string(),
        analysis.classification.label().to_string(),
    );
    view.metadata.insert(
        "final_command_classification".to_string(),
        final_analysis.classification.label().to_string(),
    );
    view.metadata.insert(
        "command_rewritten".to_string(),
        command_rewritten.to_string(),
    );
    view.metadata.insert(
        "exit_interpretation".to_string(),
        exit_interpretation.label().to_string(),
    );
    if let Some(primary_command) = analysis.primary_command.as_deref() {
        view.metadata
            .insert("primary_command".to_string(), primary_command.to_string());
    }
    if let Some(primary_command) = final_analysis.primary_command.as_deref() {
        view.metadata.insert(
            "final_primary_command".to_string(),
            primary_command.to_string(),
        );
    }
    if command_rewritten {
        view.metadata
            .insert("final_command".to_string(), final_command.clone());
    }
    if run.timed_out {
        view.metadata.insert(
            "timeout_ms".to_string(),
            request
                .timeout_ms
                .unwrap_or(DEFAULT_SHELL_TIMEOUT_MS)
                .to_string(),
        );
    }

    Ok(ToolPayloadExecution::new(output, view))
}
