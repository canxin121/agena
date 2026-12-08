use agena_domain::{RawOutput, ToolInvocation, ToolResultState};
use agena_plugin_contracts::{normalize_tool_summary, normalize_tool_title};

use crate::provider_tools;
use crate::result_data::{
    ToolResultData, embedded_result_json_offset, is_result_json_text, value_as_i64, value_as_u64,
};
use crate::result_fragments::{is_local_shell_identity, is_provider_tool_identity};
use crate::tool_title_locale;

/// Compose one compact tool headline from an action and a detail fragment
/// (for example `Execute command · cargo test` or
/// `Read README.md · 12 lines`). The first value is retained when the detail
/// is empty, and the result is always bounded by the title contract.
pub fn compose_tool_title(tool_name: impl AsRef<str>, summary: impl AsRef<str>) -> String {
    let tool_name = tool_name.as_ref().trim();
    let summary = summary.as_ref().trim();
    if summary.is_empty() || summary == tool_name {
        return normalize_tool_title(tool_name);
    }
    if tool_name.is_empty() {
        return normalize_tool_title(summary);
    }
    normalize_tool_title(format!("{tool_name} · {summary}"))
}

/// Render the title that is available as soon as a tool call is created.
///
/// This deliberately uses only the invocation name and input.  The title is
/// human-facing, so a namespace such as `agena.fs` is translated into an
/// action and the most useful safe input values become its subject:
/// `Read README.md`, `Search files · TODO`, or `Execute command · cargo test`.
pub fn initial_tool_title(invocation: &ToolInvocation) -> String {
    let input = serde_json::Value::from(invocation.input.clone());
    render_invocation_title(invocation.name.as_str(), &input)
}

/// Return whether a renderer supplied only one spelling of the invocation
/// identity (for example `shell.exec`, `agena.shell.exec`, or
/// `agena_shell_exec`) instead of a human action title.  Execution adapters
/// commonly use the raw name as their fallback; treating it as a custom title
/// would make the completed headline regress to `agena.shell.exec · passed`.
pub fn is_tool_identity_title(title: &str, invocation: &ToolInvocation) -> bool {
    let title = title.trim();
    !title.is_empty()
        && normalized_tool_identity(title) == normalized_tool_identity(invocation.name.as_str())
}

/// Render the final title after the tool has produced its raw result.
///
/// The full raw result remains available to the presentation blocks and the
/// detail sections.  The headline only keeps the smallest useful result fact
/// (for example `passed`, `36 matches`, or `1 file changed`) so it remains a
/// scan label rather than becoming a second output dump.
pub fn completed_tool_title(invocation: &ToolInvocation, output: &RawOutput) -> String {
    let data = ToolResultData::new(output);
    complete_title(
        initial_tool_title(invocation).as_str(),
        invocation_result_fragment(invocation, &data),
    )
}

fn invocation_result_fragment(invocation: &ToolInvocation, data: &ToolResultData<'_>) -> String {
    let command = invocation
        .input
        .get("command")
        .and_then(|value| value.as_text());
    data.result_fragment_for_identity(&normalized_tool_identity(&invocation.name), command)
}

fn terminal_state_fact(state: ToolResultState) -> Option<&'static str> {
    Some(match state {
        ToolResultState::Completed => "completed",
        ToolResultState::PolicyDenied => "permission denied",
        ToolResultState::UserDeclined => "declined",
        ToolResultState::CapabilityUnavailable | ToolResultState::ToolUnavailable => "unavailable",
        ToolResultState::Failed => "failed",
        ToolResultState::Cancelled => "cancelled",
        ToolResultState::Pending | ToolResultState::Running => return None,
    })
}

/// Render a lifecycle title when there is no result payload.
pub fn tool_title_for_state(invocation: &ToolInvocation, state: ToolResultState) -> String {
    let title = initial_tool_title(invocation);
    match terminal_state_fact(state) {
        Some(fact) => append_title_fact(&title, fact),
        None => title,
    }
}

/// Render a terminal title with lifecycle state taking precedence over partial
/// payload outcomes. Evidence such as an error exit code or attached image
/// remains useful on a failed call.
pub fn completed_tool_title_for_state(
    invocation: &ToolInvocation,
    state: ToolResultState,
    output: &RawOutput,
) -> String {
    let title = initial_tool_title(invocation);
    let Some(state_fact) = terminal_state_fact(state) else {
        return title;
    };
    if state == ToolResultState::Completed {
        let fragment = invocation_result_fragment(invocation, &ToolResultData::new(output));
        if !fragment.is_empty() {
            return complete_title(&title, fragment);
        }
    }
    if state == ToolResultState::Failed {
        let key = normalized_tool_identity(&invocation.name);
        if (is_local_shell_identity(&key) || key == "chatgpt.shell")
            && let Some(exit) = ToolResultData::new(output)
                .result_object()
                .and_then(|object| object.get("exit_code"))
                .and_then(value_as_i64)
            && exit != 0
        {
            return append_title_fact(&title, &format!("failed · exit {exit}"));
        }
        if !output.attachments.is_empty()
            && (invocation.name == "image_generation"
                || provider_tools::cloud_tool(&invocation.name)
                    .is_some_and(|tool| tool.name.contains("image")))
        {
            return append_title_fact(
                &title,
                &format!(
                    "{} · failed",
                    format_count(output.attachments.len(), "images")
                ),
            );
        }
    }
    append_title_fact(&title, state_fact)
}

/// Reserve room for the result when a long invocation subject consumes the
/// title width. Callers use this for semantic facts and terminal outcomes.
fn append_title_fact(title: &str, fact: &str) -> String {
    let composed = compose_tool_title(title, fact);
    if composed.ends_with(fact) {
        return composed;
    }
    let mut prefix = title.trim_end_matches('…').to_owned();
    while prefix.pop().is_some() {
        let candidate = format!("{}… · {fact}", prefix.trim_end());
        if normalize_tool_title(&candidate) == candidate {
            return candidate;
        }
    }
    normalize_tool_title(fact)
}

fn complete_title(action_title: &str, result: String) -> String {
    let action_title = normalize_tool_title(action_title);
    if action_title.is_empty() {
        return normalize_tool_title(result);
    }
    let result = missing_result_facts(action_title.as_str(), result.as_str());
    if result.is_empty() {
        return action_title;
    }
    append_title_fact(&action_title, &result)
}

fn missing_result_facts(title: &str, result: &str) -> String {
    let title = title.trim().to_ascii_lowercase();
    let result = result.trim();
    if result.is_empty() {
        return String::new();
    }
    let title_parts = title.split('·').map(str::trim).collect::<Vec<_>>();
    let missing = result
        .split('·')
        .map(str::trim)
        .filter(|result_part| {
            if tool_title_locale::is_semantic_fact(result_part) {
                return true;
            }
            let result_part_lower = result_part.to_ascii_lowercase();
            !title_parts.iter().any(|title_part| {
                *title_part == result_part_lower.as_str()
                    || (title_part.ends_with(result_part_lower.as_str())
                        && result_part_lower.chars().any(|character| {
                            matches!(character, '/' | '.' | ':' | '#' | '@')
                                || character.is_ascii_digit()
                        }))
                    || result_part_lower
                        .split_whitespace()
                        .next()
                        .is_some_and(|prefix| prefix.contains('/') && *title_part == prefix)
            })
        })
        .collect::<Vec<_>>();
    missing.join(" · ")
}

fn render_invocation_title(tool_name: &str, input: &serde_json::Value) -> String {
    let action = tool_action_label(tool_name);
    let subject = invocation_title_subject(tool_name, input);
    if subject.is_empty() {
        return normalize_tool_title(action);
    }
    let compound_action = action_is_noun_phrase_with_subject(&action);
    let subject = tool_title_locale::protect_subject(&subject, &action, compound_action);
    if compound_action {
        normalize_tool_title(format!("{action} {subject}"))
    } else {
        compose_tool_title(action, subject)
    }
}

pub(crate) fn action_is_noun_phrase_with_subject(action: &str) -> bool {
    matches!(
        action,
        "Read"
            | "Write"
            | "Create"
            | "Update"
            | "Delete"
            | "Open page"
            | "Fetch page"
            | "View image"
            | "Inspect file"
            | "Inspect symbol"
            | "Read memory"
            | "Save memory"
            | "Delete memory"
            | "Update settings"
            | "Reset settings"
            | "Edit text"
            | "Edit image"
            | "Rename session"
    )
}

fn tool_action_label(tool_name: &str) -> String {
    let key = normalized_tool_identity(tool_name);
    if let Some(tool) = provider_tools::cloud_tool(&key) {
        return tool.title.to_owned();
    }
    match key.as_str() {
        "fs.read" | "read" => "Read".to_owned(),
        "fs.read_many" => "Read files".to_owned(),
        "fs.write" | "write" => "Write".to_owned(),
        "fs.apply_patch" | "apply_patch" => "Apply patch".to_owned(),
        "fs.glob" | "glob" => "Find files".to_owned(),
        "fs.grep" | "grep" => "Search files".to_owned(),
        "fs.replace" => "Replace text".to_owned(),
        "fs.stat" => "Inspect file".to_owned(),
        "fs.document" => "Read document".to_owned(),
        "shell" => "Run command".to_owned(),
        "shell.exec" => "Execute command".to_owned(),
        "shell.spawn" => "Spawn background command".to_owned(),
        "shell.watch" => "Watch command output".to_owned(),
        "shell.open" => "Open interactive terminal".to_owned(),
        "shell.read" => "Read terminal output".to_owned(),
        "shell.wait" => "Wait for process".to_owned(),
        "shell.list" => "List processes".to_owned(),
        "shell.stop" => "Stop process".to_owned(),
        "shell.write" => "Interact with terminal".to_owned(),
        "shell.resize" => "Resize terminal".to_owned(),
        "shell.signal" => "Signal terminal".to_owned(),
        "monitor.start" => "Start monitor".to_owned(),
        "monitor.stop" => "Stop monitor".to_owned(),
        "tools.search" | "tools_search" | "tool_search" => "Search tools".to_owned(),
        "tools.list" | "tools_list" => "List tools".to_owned(),
        "tools.help" | "tools_help" => "Read tool help".to_owned(),
        "tools.tags" | "tools_tags" => "List tool tags".to_owned(),
        "tools.call" | "tools_call" => "Call tool".to_owned(),
        "tools.plugins_list" | "tools.plugins.list" | "tools_plugins_list" | "plugins.list" => {
            "List plugins".to_owned()
        }
        "tools.plugins_search"
        | "tools.plugins.search"
        | "tools_plugins_search"
        | "plugins.search" => "Search plugins".to_owned(),
        "tools.plugins_tags" | "tools.plugins.tags" | "tools_plugins_tags" | "plugins.tags" => {
            "List plugin tags".to_owned()
        }
        "interaction.ask" | "ask_user" => "Ask user".to_owned(),
        "interaction.notify" => "Send notification".to_owned(),
        "web.fetch" | "web_fetch" => "Fetch page".to_owned(),
        "web.fetch_many" => "Read pages".to_owned(),
        "web.read" => "Continue reading page".to_owned(),
        "web.query" => "Search crawled pages".to_owned(),
        "web.search" | "web_search" | "chatgpt.web_search" | "claude.web_search"
        | "gemini.web_search" => "Search web".to_owned(),
        "claude.web_fetch" => "Fetch page".to_owned(),
        "gemini.google_search" => "Search web".to_owned(),
        "gemini.google_maps" => "Search maps".to_owned(),
        "gemini.url_context" => "Read web context".to_owned(),
        "chatgpt.code_interpreter" | "claude.code_execution" | "gemini.code_execution" => {
            "Run code".to_owned()
        }
        "bash" | "local_shell" => "Run process".to_owned(),
        "chatgpt.shell" => "Run hosted shell".to_owned(),
        "claude.advisor" => "Consult advisor".to_owned(),
        "chatgpt.file_search" | "gemini.file_search" => "Search files".to_owned(),
        "chatgpt.responses_image_generation" => "Generate image via OpenAI Responses".to_owned(),
        "image_generation" | "chatgpt.image_generate" | "gemini.image_generation" => {
            "Generate image".to_owned()
        }
        "chatgpt.image_edit" | "gemini.image_edit" => "Edit image".to_owned(),
        "snapshot.enter" | "enter_snapshot" => "Enter snapshot".to_owned(),
        "snapshot.exit" | "exit_snapshot" => "Exit snapshot".to_owned(),
        "lsp.definition" | "lsp_definition" => "Find definition".to_owned(),
        "lsp.references" | "lsp_references" => "Find references".to_owned(),
        "lsp.hover" | "lsp_hover" => "Inspect symbol".to_owned(),
        "lsp.diagnostics" | "lsp_diagnostics" => "Check diagnostics".to_owned(),
        "lsp.servers" => "List language servers".to_owned(),
        "lsp.start" | "lsp_start" => "Start language server".to_owned(),
        "lsp.stop" | "lsp_stop" => "Stop language servers".to_owned(),
        "lsp.implementation" | "lsp_implementation" => "Find implementations".to_owned(),
        "lsp.symbols" | "lsp_symbols" => "Find symbols".to_owned(),
        "lsp.diagnostics_many" | "lsp_diagnostics_many" => "Check file diagnostics".to_owned(),
        "mcp.tools.call" => "Call MCP tool".to_owned(),
        "mcp.tools.search" => "Search MCP tools".to_owned(),
        "mcp.tools" => "List MCP tools".to_owned(),
        "mcp.resources.read" => "Read MCP resource".to_owned(),
        "mcp.resources.list" => "List MCP resources".to_owned(),
        "mcp.resources.templates.list" => "List MCP resource templates".to_owned(),
        "mcp.resources" => "List MCP resources".to_owned(),
        "mcp.prompts.list" => "List MCP prompts".to_owned(),
        "mcp.prompts.get" => "Get MCP prompt".to_owned(),
        "mcp.prompts" => "List MCP prompts".to_owned(),
        "mcp.connections.list" => "List MCP connections".to_owned(),
        "mcp.connections.get" => "Inspect MCP connection".to_owned(),
        "mcp.connections.reconnect" => "Reconnect MCP connection".to_owned(),
        "memory.search" => "Search memory".to_owned(),
        "memory.get" => "Read memory".to_owned(),
        "memory.list" => "List memories".to_owned(),
        "memory.write" => "Save memory".to_owned(),
        "memory.delete" => "Delete memory".to_owned(),
        "settings.inspect" => "Inspect settings".to_owned(),
        "settings.set" => "Update settings".to_owned(),
        "settings.reset" => "Reset settings".to_owned(),
        "cron.create" | "cron_create" => "Create schedule".to_owned(),
        "cron.list" | "cron_list" => "List schedules".to_owned(),
        "cron.update" | "cron_update" => "Update schedule".to_owned(),
        "cron.delete" | "cron_delete" => "Delete schedule".to_owned(),
        "cron.pause" | "cron_pause" => "Pause schedule".to_owned(),
        "cron.resume" | "cron_resume" => "Resume schedule".to_owned(),
        "cron.history" | "cron_history" => "Show schedule history".to_owned(),
        "agent.spawn" => "Start agent".to_owned(),
        "agent.cancel" => "Cancel agent".to_owned(),
        "agent.followup" => "Continue agent".to_owned(),
        "agent.message" => "Message agent".to_owned(),
        "agent.wait" => "Wait for agents".to_owned(),
        "plan.update" => "Update plan".to_owned(),
        "plan.get" => "Inspect plan".to_owned(),
        "plan.clear" => "Clear plan".to_owned(),
        "plan.edit" => "Edit plan".to_owned(),
        "plan.phase" => "Update plan phase".to_owned(),
        "plan.review" => "Review plan".to_owned(),
        "plan.set" => "Set plan".to_owned(),
        "report.findings" => "Review findings".to_owned(),
        "session.environment" => "Inspect environment".to_owned(),
        "session.get" => "Inspect session".to_owned(),
        "session.model" => "Inspect model".to_owned(),
        "session.rename" => "Rename session".to_owned(),
        "session.tokens" => "Inspect token usage".to_owned(),
        "settings.get" => "Read setting".to_owned(),
        "settings.list" => "List settings".to_owned(),
        "settings.delete" => "Delete setting".to_owned(),
        "settings.patch" => "Patch settings".to_owned(),
        "settings.validate" => "Validate settings".to_owned(),
        "snapshot.status" => "Inspect snapshot".to_owned(),
        "repo.status" => "Inspect repository".to_owned(),
        "browser.open" => "Open page".to_owned(),
        "browser.click" => "Click element".to_owned(),
        "browser.type" => "Enter text".to_owned(),
        "browser.screenshot" => "Capture page".to_owned(),
        "browser.snapshot" => "Inspect page".to_owned(),
        "browser.wait" => "Wait for page".to_owned(),
        "browser.close" => "Close page".to_owned(),
        "browser.download" => "Download file".to_owned(),
        "browser.list" => "List pages".to_owned(),
        "browser.shutdown" => "Close browser".to_owned(),
        "browser.content" => "Read page content".to_owned(),
        "browser.evaluate" => "Evaluate JavaScript".to_owned(),
        "browser.frames" => "List page frames".to_owned(),
        "browser.inspect" => "Inspect element".to_owned(),
        "browser.diagnostics" => "Inspect browser diagnostics".to_owned(),
        "browser.upload" => "Select upload files".to_owned(),
        "web.crawl" => "Crawl site".to_owned(),
        _ => humanize_tool_leaf(&key),
    }
}

/// Normalize a tool identity for titles and human presentation.
///
/// This accepts historical display spellings and folds case. It must not be
/// used for registry lookup, execution dispatch, or permission decisions.
pub fn normalized_tool_identity(tool_name: &str) -> String {
    // Exact cloud identities retain underscores in the action portion of a
    // wire name; replacing every underscore would erase the cloud marker.
    let lowered = tool_name.trim().to_ascii_lowercase();
    if let Some(tool) = provider_tools::cloud_tool(&lowered) {
        return tool.name.to_owned();
    }

    let mut key = lowered.replace("__", ".").replace('/', ".");
    if let Some(action) = key.strip_prefix("agena_fs_") {
        return format!("fs.{action}");
    }
    if let Some(action) = key
        .strip_prefix("agena_lsp_")
        .or_else(|| key.strip_prefix("lsp_"))
    {
        return format!("lsp.{action}");
    }
    if let Some(action @ ("read" | "glob" | "grep" | "apply_patch")) =
        key.strip_prefix("fs_").or(Some(key.as_str()))
    {
        return format!("fs.{action}");
    }
    if let Some(action @ ("fetch" | "search")) = key.strip_prefix("web_") {
        return format!("web.{action}");
    }
    if let Some(stripped) = key.strip_prefix("agena.") {
        key = stripped.to_owned();
    } else if let Some(stripped) = key.strip_prefix("agena_") {
        key = stripped.replace('_', ".");
    }
    if let Some(operation) = key
        .strip_prefix("web.browser_")
        .or_else(|| key.strip_prefix("web.browser."))
        .or_else(|| key.strip_prefix("browser_"))
    {
        return format!("browser.{operation}");
    }
    key
}

fn humanize_tool_leaf(key: &str) -> String {
    let leaf = key.rsplit('.').next().unwrap_or(key);
    let words = leaf
        .split(['_', '-'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    if words.is_empty() {
        return "Run tool".to_owned();
    }
    let mut title = words.join(" ");
    if let Some(first) = title.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    title
}

/// Select a compact, display-safe invocation subject using the same rules as
/// [`initial_tool_title`]. The source input is borrowed and remains unchanged;
/// clients keep the complete original input for details and copying.
pub fn invocation_title_subject(tool_name: &str, input: &serde_json::Value) -> String {
    let key = normalized_tool_identity(tool_name);
    if key == "image_generation" {
        // A hosted image prompt is a document-sized instruction, not a
        // compact subject. Its result description belongs beside the image;
        // the original prompt remains available in the input details.
        return String::new();
    }
    if key.ends_with("fs.apply_patch") {
        return patch_title_subject(input);
    }
    if key.ends_with("mcp.tools.call") {
        return mcp_call_title_subject(input);
    }
    if key.starts_with("lsp.") {
        return lsp_title_subject(input);
    }
    if is_provider_tool_identity(key.as_str()) {
        return provider_invocation_title_subject(key.as_str(), input);
    }
    let preferred: &[&str] = if key.ends_with("report.findings") {
        &["summary"]
    } else if ["shell.exec", "shell.spawn", "shell.watch", "shell.open"]
        .iter()
        .any(|name| key.ends_with(name))
    {
        &["command", "description"]
    } else if [
        "shell.read",
        "shell.wait",
        "shell.write",
        "shell.stop",
        "shell.signal",
        "shell.resize",
    ]
    .iter()
    .any(|name| key.ends_with(name))
    {
        &["process_id", "id"]
    } else if key.ends_with("monitor.start") {
        &["command", "description", "url"]
    } else if key.ends_with("monitor.stop") {
        &["monitor_id", "id"]
    } else if key.ends_with("fs.read") || key.ends_with("fs.write") {
        &["file_path", "path", "name"]
    } else if key.ends_with("fs.read_many") {
        &["paths", "path"]
    } else if key.ends_with("fs.replace") || key.ends_with("fs.stat") {
        &["file_path", "path", "name"]
    } else if key.ends_with("fs.grep") || key.ends_with("fs.glob") {
        &["pattern", "path", "include"]
    } else if key.ends_with("web.search")
        || key.ends_with("web.query")
        || key.ends_with("web_search")
    {
        &["query", "q", "prompt"]
    } else if key.ends_with("web.fetch")
        || key.ends_with("web.crawl")
        || key.ends_with("browser.open")
    {
        &["url", "preview_id", "start_url", "uri", "url_pattern"]
    } else if key.ends_with("browser.click") {
        &["selector", "ref", "session_id"]
    } else if key.ends_with("browser.type") {
        // Do not put arbitrary typed text (which may contain secrets) in a
        // collapsed title. The target element is enough to explain the
        // action; the full input remains available in the expanded input.
        &["selector", "ref", "element", "session_id"]
    } else if key.ends_with("browser.wait") {
        &["selector", "url", "condition", "session_id"]
    } else if key.ends_with("browser.screenshot") {
        &["session_id", "path"]
    } else if key.ends_with("browser.download") {
        &["url", "selector", "session_id"]
    } else if key.ends_with("browser.close") {
        &["session_id"]
    } else if key == "interaction.ask" || key == "ask_user" {
        &["questions", "title"]
    } else if key == "interaction.notify" {
        // The notification body belongs in the expanded presentation. It can
        // be a long Markdown document or contain data that should not be
        // repeated in a collapsed title; the notification title and severity
        // already identify the action sufficiently.
        &["title", "level"]
    } else if key.ends_with("snapshot.enter") {
        &["path", "name", "branch"]
    } else if key.ends_with("snapshot.exit") {
        &["path", "action"]
    } else if key.starts_with("browser.") {
        &["session_id", "selector", "url", "element", "ref", "path"]
    } else if key.starts_with("mcp.") {
        &["server", "uri", "name", "query", "cursor"]
    } else if key.ends_with("settings.set") || key.ends_with("settings.reset") {
        &["path", "key", "setting", "name"]
    } else if key.starts_with("settings.") {
        &["path", "key", "name"]
    } else if key.ends_with("agent.spawn") || key.ends_with("plan.update") {
        // An agent/plan prompt is an instruction payload, not a compact
        // operation target. It may contain secrets, a whole user request, or
        // an arbitrarily large document; keep it in the expanded input only.
        &["name", "title", "phase"]
    } else if key.starts_with("agent.") {
        &["target", "name", "timeout_ms"]
    } else if key.starts_with("plan.") {
        &["title", "step", "phase", "decision"]
    } else if key.starts_with("cron.") {
        &["job_id", "id", "name", "expression", "at", "prompt"]
    } else if key == "memory.search" {
        &["query"]
    } else if key.starts_with("memory.") {
        &["name", "path"]
    } else if key == "session.rename" {
        &["title"]
    } else if key.starts_with("session.") {
        &["title", "name", "session_id"]
    } else if key.starts_with("chatgpt.")
        || key.starts_with("claude.")
        || key.starts_with("gemini.")
        || key.starts_with("openai.")
    {
        &[
            "prompt",
            "query",
            "url",
            "command",
            "name",
            "tool",
            "model",
            "images",
            "server_label",
            "server_url",
            "connector_id",
            "mcp_server_name",
            "vector_store_ids",
            "file_search_store_names",
            "retrieval_types",
            "search_types",
            "operation",
            "action",
            "environment",
        ]
    } else {
        &[
            "command",
            "file_path",
            "path",
            "pattern",
            "query",
            "url",
            "prompt",
            "description",
            "title",
            "tool",
            "name",
            "key",
            "expression",
            "notebook_path",
            "process_id",
            "agent_id",
            "job_id",
            "monitor_id",
            "element",
            "text",
            "body",
            "cell",
        ]
    };

    let Some(object) = input.as_object() else {
        return String::new();
    };
    let values = title_values_for_object(object, preferred);
    if !values.is_empty() {
        return values.join(" · ");
    }
    for container in ["tool_options", "options", "request_options", "input"] {
        if let Some(nested) = object.get(container).and_then(serde_json::Value::as_object) {
            let values = title_values_for_object(nested, preferred);
            if !values.is_empty() {
                return values.join(" · ");
            }
        }
    }
    String::new()
}

fn provider_invocation_title_subject(key: &str, input: &serde_json::Value) -> String {
    let key = provider_tools::canonical_cloud_identity(key);
    let Some(object) = input.as_object() else {
        return String::new();
    };

    // Provider envelopes can contain many routing fields at once (model,
    // environment, connector, schema, and the actual operation target). A
    // title should name the operation's target, not the first two arbitrary
    // strings in that envelope.
    let preferred: &[&str] = if key.contains("web_search") || key.ends_with("google_search") {
        &["query", "prompt", "q"]
    } else if key.ends_with("google_maps")
        || key.ends_with("retrieval")
        || key.ends_with("file_search")
        || key.contains("tool_search")
    {
        &["query", "prompt"]
    } else if key.ends_with("web_fetch") || key.ends_with("url_context") {
        &["url", "uri"]
    } else if key.ends_with("code_interpreter") || key.ends_with("code_execution") {
        &["command", "code", "prompt", "description"]
    } else if key.ends_with("local_shell") || key.ends_with(".shell") || key.ends_with(".bash") {
        &["command", "description"]
    } else if key.ends_with("computer")
        || key.ends_with("computer_use_preview")
        || key.ends_with("computer_use")
    {
        &["target", "url", "selector", "ref", "action", "prompt"]
    } else if key.ends_with("mcp") || key.ends_with("mcp_server") || key.ends_with("mcp_toolset") {
        &["server_label", "mcp_server_name", "server_url", "prompt"]
    } else if key.ends_with("memory") {
        &["operation", "name", "path"]
    } else if key.ends_with("text_editor") || key.ends_with("str_replace_based_edit_tool") {
        &["path", "file_path", "operation"]
    } else if key.ends_with("apply_patch") {
        let patch = patch_title_subject(input);
        if !patch.is_empty() {
            return patch;
        }
        return title_values_for_object(object, &["path", "file_path", "target"])
            .into_iter()
            .next()
            .unwrap_or_default();
    } else if key.ends_with("image_generate")
        || key.ends_with("image_generation")
        || key.ends_with("image_edit")
    {
        &["prompt", "description", "path"]
    } else if key.ends_with("function")
        || key.ends_with("custom")
        || key.ends_with("namespace")
        || key.contains("programmatic_tool_calling")
    {
        &["prompt", "name", "tool", "function", "operation"]
    } else if key.ends_with("advisor") {
        &["prompt", "question", "topic"]
    } else {
        &[
            "prompt",
            "query",
            "url",
            "command",
            "name",
            "tool",
            "operation",
        ]
    };

    let values = title_values_for_object(object, preferred);
    if !values.is_empty() {
        return values.into_iter().take(2).collect::<Vec<_>>().join(" · ");
    }
    for container in ["tool_options", "options", "request_options", "input"] {
        if let Some(nested) = object.get(container).and_then(serde_json::Value::as_object) {
            let values = title_values_for_object(nested, preferred);
            if !values.is_empty() {
                return values.into_iter().take(2).collect::<Vec<_>>().join(" · ");
            }
        }
    }
    String::new()
}

fn mcp_call_title_subject(input: &serde_json::Value) -> String {
    let Some(object) = input.as_object() else {
        return String::new();
    };
    let server = object
        .get("server")
        .and_then(title_value_text)
        .unwrap_or_default();
    let tool = object
        .get("name")
        .or_else(|| object.get("tool"))
        .and_then(title_value_text)
        .unwrap_or_default();
    match (tool.is_empty(), server.is_empty()) {
        (false, false) => format!("{tool} @ {server}"),
        (false, true) => tool,
        (true, false) => server,
        (true, true) => String::new(),
    }
}

fn lsp_title_subject(input: &serde_json::Value) -> String {
    let Some(object) = input.as_object() else {
        return String::new();
    };
    let position = object
        .get("position")
        .and_then(serde_json::Value::as_object);
    let path = position
        .and_then(|position| position.get("file_path"))
        .or_else(|| object.get("file_path"))
        .and_then(title_value_text);
    let line = position
        .and_then(|position| position.get("line"))
        .or_else(|| object.get("line"))
        .and_then(value_as_u64);
    let character = position
        .and_then(|position| position.get("character"))
        .or_else(|| object.get("character"))
        .and_then(value_as_u64);
    let Some(path) = path else {
        return object
            .get("server")
            .and_then(title_value_text)
            .unwrap_or_default();
    };
    match (line, character) {
        (Some(line), Some(character)) => format!("{path}:{}:{}", line + 1, character + 1),
        (Some(line), None) => format!("{path}:{}", line + 1),
        _ => path,
    }
}

fn patch_title_subject(input: &serde_json::Value) -> String {
    let Some(patch) = input
        .as_object()
        .and_then(|object| object.get("patch"))
        .and_then(serde_json::Value::as_str)
    else {
        return String::new();
    };
    patch
        .lines()
        .filter_map(|line| {
            ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
                .iter()
                .find_map(|prefix| line.trim().strip_prefix(prefix))
        })
        .take(2)
        .map(|path| normalize_tool_title(path.trim()))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn title_values_for_object(
    object: &serde_json::Map<String, serde_json::Value>,
    preferred: &[&str],
) -> Vec<String> {
    preferred
        .iter()
        .filter_map(|key| {
            object
                .get(*key)
                .and_then(|value| title_value_text_for_key(key, value))
        })
        .filter(|value| !value.is_empty())
        .take(2)
        .collect::<Vec<_>>()
}

fn title_value_text_for_key(key: &str, value: &serde_json::Value) -> Option<String> {
    let key = key.to_ascii_lowercase();
    let normalized_key = key.replace('-', "_");
    let sensitive = [
        "password",
        "passcode",
        "secret",
        "authorization",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|marker| normalized_key == *marker || normalized_key.contains(&format!("_{marker}")))
        || normalized_key == "token"
        || normalized_key.ends_with("_token")
        || normalized_key.contains("api_key")
        || normalized_key.contains("apikey")
        || normalized_key.contains("private_key")
        || normalized_key.contains("client_secret");
    if sensitive {
        return None;
    }
    if let Some(value) = title_value_text(value) {
        return Some(value);
    }
    let values = value.as_array()?;
    if values.is_empty() {
        return None;
    }
    if key == "paths" || key == "images" {
        let first = values.first().and_then(title_value_text)?;
        return if values.len() == 1 {
            Some(first)
        } else {
            Some(format!("{first} +{}", values.len() - 1))
        };
    }
    Some(format_count(
        values.len(),
        if key == "questions" {
            "questions"
        } else {
            "items"
        },
    ))
}

pub(crate) fn title_value_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => {
            let value = value.trim();
            (!value.is_empty()).then(|| normalize_tool_title(value))
        }
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

pub(crate) fn format_count(count: usize, label: &str) -> String {
    let label = if count == 1 {
        singular_count_unit(label)
    } else {
        label
    };
    format!("{count} {label}")
}

pub(crate) fn singular_count_unit(label: &str) -> &str {
    match label {
        "files changed" => "file changed",
        "files loaded" => "file loaded",
        "files read" => "file read",
        "files scanned" => "file scanned",
        "settings updated" => "setting updated",
        "settings" => "setting",
        "replacements" => "replacement",
        "matches" => "match",
        "results" => "result",
        "items" => "item",
        "tools" => "tool",
        "findings" => "finding",
        "cells" => "cell",
        "chunks" => "chunk",
        "interactive elements" => "interactive element",
        "tokens" => "token",
        "resource templates" => "resource template",
        "servers" => "server",
        "instances stopped" => "instance stopped",
        "definitions" => "definition",
        "references" => "reference",
        "diagnostics" => "diagnostic",
        "resources" => "resource",
        "prompts" => "prompt",
        "messages" => "message",
        "content blocks" => "content block",
        "tasks" => "task",
        "files" => "file",
        "entries" => "entry",
        "schedules" => "schedule",
        "records" => "record",
        "runs" => "run",
        "documents" => "document",
        "locations" => "location",
        "processes" => "process",
        "snapshots" => "snapshot",
        "pages" => "page",
        "places" => "place",
        "actions" => "action",
        "outputs" => "output",
        "questions" => "question",
        "sources" => "source",
        "images" => "image",
        "pending calls" => "pending call",
        "warnings" => "warning",
        "events" => "event",
        "memories" => "memory",
        "outputs saved" => "output saved",
        "attachments" => "attachment",
        "lines" => "line",
        "paths" => "path",
        "packages" => "package",
        "steps" => "step",
        "sessions" => "session",
        "tools available" => "tool available",
        "output fields" => "output field",
        "matching files" => "matching file",
        "symbols" => "symbol",
        "implementations" => "implementation",
        "errors" => "error",
        "frames" => "frame",
        "connections" => "connection",
        "readable pages" => "readable page",
        _ => label,
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn normalize_result_status(status: &str) -> Option<String> {
    let status = compact_result_text(status)?.to_ascii_lowercase();
    Some(match status.as_str() {
        "ok" | "success" | "succeeded" | "complete" | "completed" | "done" => {
            "completed".to_owned()
        }
        "error" | "failed" | "failure" => "failed".to_owned(),
        "cancelled" | "canceled" => "cancelled".to_owned(),
        "pending" | "queued" => "queued".to_owned(),
        "running" | "in_progress" => "running".to_owned(),
        "timed_out" | "timeout" => "timed out".to_owned(),
        other => normalize_tool_title(other.replace('_', " ")),
    })
}

pub fn compact_result_text(value: &str) -> Option<String> {
    if is_result_json_text(value) {
        return None;
    }
    let value = value
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if value.is_empty() || embedded_result_json_offset(value).is_some() || value.contains("[\"") {
        return None;
    }
    Some(normalize_tool_summary(value))
}

/// Pick the single most informative string argument of a tool invocation to
/// use as a call-start title summary ("README.md", "cargo test", "filesystem").
/// Returns an empty string when the input carries no obvious subject so the
/// caller can fall back to the bare tool name.
pub fn invocation_call_summary(input: &serde_json::Value) -> String {
    const PREFERRED_KEYS: &[&str] = &[
        "tool",
        "command",
        "description",
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "title",
        "expression",
        "notebook_path",
        "process_id",
        "agent_id",
        "function",
        "model",
        "id",
        "name",
    ];
    for key in PREFERRED_KEYS {
        if let Some(value) = input.get(*key).and_then(serde_json::Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    // Provider-native envelopes nest the real target under `input`.
    if let Some(inner) = input.get("input").and_then(serde_json::Value::as_object)
        && let Some(value) = inner.get("tool").and_then(serde_json::Value::as_str)
    {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}
