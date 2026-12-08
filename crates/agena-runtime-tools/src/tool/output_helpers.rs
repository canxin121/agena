pub(crate) fn normalize_path_for_display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Resolve every existing component before a path is both authorized and used.
/// For a new output path, canonicalize the nearest existing parent and append
/// the missing suffix. This closes ordinary workspace-symlink escapes while
/// retaining support for creating new files.
pub(super) fn canonicalize_path_for_execution(path: &Path) -> PathBuf {
    crate::canonicalize_mutation_path(path)
}

/// Returns `true` when `value` exceeds either the `max_lines` or `max_bytes` model-output boundary.
pub fn model_output_exceeds_boundary(value: &str, max_lines: usize, max_bytes: usize) -> bool {
    value.len() > max_bytes || line_count(value) > max_lines
}

/// Counts the number of lines in `value` (treating a non-empty string without trailing newline as 1+ lines).
pub fn line_count(value: &str) -> usize {
    value.bytes().filter(|byte| *byte == b'\n').count() + usize::from(!value.is_empty())
}

/// Produces a bounded head-and-tail preview of `value` separated by `marker` within `max_lines` and `max_bytes`.
pub fn bounded_model_output_preview(
    value: &str,
    marker: &str,
    max_lines: usize,
    max_bytes: usize,
) -> String {
    let separator = "\n\n";
    let marker_overhead = marker
        .len()
        .saturating_add(separator.len().saturating_mul(2));
    let content_bytes = max_bytes.saturating_sub(marker_overhead);
    let content_lines = max_lines.saturating_sub(3);
    if content_bytes == 0 || content_lines == 0 {
        return agena_domain::text::truncate_utf8_prefix(marker, max_bytes)
            .text
            .to_owned();
    }

    let mut lines = value.lines();
    let head = lines
        .by_ref()
        .take(content_lines.div_ceil(2))
        .collect::<Vec<_>>();
    if head.is_empty() {
        return marker.to_string();
    }
    let tail = lines
        .rev()
        .take(content_lines - head.len())
        .collect::<Vec<_>>();
    let head_budget = if tail.is_empty() || tail == [""] {
        content_bytes
    } else {
        content_bytes.div_ceil(2)
    };
    let tail_budget = content_bytes.saturating_sub(head_budget);
    let head = join_preview_lines(head, head_budget, false);
    let tail = join_preview_lines(tail, tail_budget, true);
    if head.trim().is_empty() && tail.trim().is_empty() {
        return marker.to_string();
    }
    if tail.trim().is_empty() {
        return format!("{head}{separator}{marker}");
    }
    format!("{head}{separator}{marker}{separator}{tail}")
}

fn join_preview_lines(mut lines: Vec<&str>, mut remaining: usize, reverse: bool) -> String {
    use agena_domain::text::{truncate_utf8_prefix, truncate_utf8_suffix};
    let mut used = 0;
    for line in &mut lines {
        if used > 0 {
            let Some(available) = remaining.checked_sub(1) else {
                break;
            };
            remaining = available;
        }
        let slice = if reverse {
            truncate_utf8_suffix(line, remaining)
        } else {
            truncate_utf8_prefix(line, remaining)
        };
        *line = slice.text;
        used += 1;
        if slice.truncated {
            break;
        }
        remaining -= slice.retained_bytes;
    }
    lines.truncate(used);
    if reverse {
        lines.reverse();
    }
    lines.join("\n")
}

pub(super) fn access_kind_name(access: AccessKind) -> &'static str {
    match access {
        AccessKind::Read => "read",
        AccessKind::Write => "write",
    }
}

pub(super) fn shell_command_from_invocation(invocation: &ToolInvocation) -> Option<String> {
    if let Some(payload) = ToolPayloadInput::from_invocation(invocation) {
        let command = match payload {
            ToolPayloadInput::Shell(ref input) if input.launch_command().is_some() => input
                .launch_command()
                .map(|(_, command)| command.command.clone()),
            // Preserve bytes for denial checks and review. PermissionPolicy
            // deliberately does not apply shell prefix approvals to shell.write.
            ToolPayloadInput::Shell(crate::part::ShellToolInput::Write { input }) => {
                Some(input.chars)
            }
            _ => None,
        };
        if command.is_some() {
            return command;
        }
    }
    let value = invocation_input_value(invocation);
    value
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(str::to_string)
}

pub(super) fn invocation_name(invocation: &ToolInvocation) -> String {
    plugin_invocation_name(&PluginInvocation::from_tool_invocation(invocation))
}

pub(super) fn plugin_invocation_name(invocation: &PluginInvocation) -> String {
    invocation.tool_name.clone()
}

pub(super) fn resolved_plugin_invocation_input_value(
    _registered_tool: &RegisteredTool,
    invocation: &PluginInvocation,
) -> serde_json::Value {
    plugin_invocation_input_value(invocation)
}

pub(super) fn resolve_managed_project_path_alias(
    raw_path: &str,
    workspace_root: &Path,
) -> Option<PathBuf> {
    let normalized = raw_path.trim().replace('\\', "/");
    let prefix = "agena://workspace";
    let rest = normalized.strip_prefix(prefix)?;
    let rest = rest.trim_start_matches('/');
    let mut resolved = crate::project_state_dir(workspace_root);
    if !rest.is_empty() {
        resolved = resolved.join(rest);
    }
    Some(resolved)
}

pub(super) fn invocation_effective_tags(
    definition: &RegisteredTool,
    _invocation: &ToolInvocation,
) -> Vec<agena_plugin_host::sdk::ToolTag> {
    definition.effective_tags()
}

pub(super) fn apply_patch_execution_from_tool_output(
    output: &ToolOutput,
) -> Option<ApplyPatchExecution> {
    let fields = &output.payload;
    let operation_id = fields.get("operation_id")?.as_text()?;
    let mut payload = serde_json::json!({"operation_id": operation_id});
    for key in ["changes", "progress"] {
        if let Some(value) = fields.get(key) {
            payload[key] = value.into();
        }
    }
    let mut execution = ApplyPatchExecution::from_tool_payload(&payload)?;
    execution.diff = fields
        .get("diff")
        .and_then(|diff| diff.as_text())
        .unwrap_or_default()
        .to_owned();
    Some(execution)
}

pub(super) fn invocation_input_json(invocation: &ToolInvocation) -> Result<String, ToolError> {
    plugin_invocation_input_json(&PluginInvocation::from_tool_invocation(invocation))
}

pub(super) fn plugin_invocation_input_json(
    invocation: &PluginInvocation,
) -> Result<String, ToolError> {
    serde_json::to_string(&serde_json::Value::from(invocation.input.clone()))
        .map_err(|err| ToolError::invalid_input_error(&err))
}

pub(super) fn invocation_input_value(invocation: &ToolInvocation) -> serde_json::Value {
    plugin_invocation_input_value(&PluginInvocation::from_tool_invocation(invocation))
}

pub(super) fn plugin_invocation_input_value(invocation: &PluginInvocation) -> serde_json::Value {
    serde_json::Value::from(invocation.input.clone())
}

pub(super) fn parse_invocation_from_json(
    tool_name: &str,
    input_json: &str,
) -> Result<ToolInvocation, ToolError> {
    let value = if input_json.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(input_json).map_err(|err| ToolError::invalid_input_error(&err))?
    };
    let input = StructuredObject::try_from(value).map_err(ToolError::invalid_input)?;

    Ok(ToolInvocation {
        name: tool_name.to_string(),
        plugin_name: None,
        input,
    })
}

use super::{
    AccessKind, Path, PathBuf, RegisteredTool, StructuredObject, ToolError, ToolInvocation,
    ToolOutput, ToolPayloadInput,
};
use agena_domain::PluginInvocation;
use agena_tool::ApplyPatchExecution;
