use agena_domain::RawOutput;
use agena_plugin_contracts::normalize_tool_title;
use serde_json::{Map, Value};

use crate::invocation_title::{
    compact_result_text, format_bytes, format_count, normalize_result_status,
    normalized_tool_identity, title_value_text,
};
use crate::provider_tools;
use crate::result_data::{
    FileSearchResultFacts, ToolResultData, has_error_value, terminal_failure, value_as_i64,
    value_as_u64,
};
use crate::shell_analysis;

/// Extract the compact, redaction-safe result fact for an opaque result.
pub fn result_title_fragment(output: &RawOutput) -> String {
    ToolResultData::new(output).generic_result_fragment()
}

/// Extract the result fact for a named tool using its typed outcome when present.
pub fn result_title_fragment_for_tool(tool_name: &str, output: &RawOutput) -> String {
    ToolResultData::new(output)
        .result_fragment_for_identity(&normalized_tool_identity(tool_name), None)
}

pub(crate) fn tool_result_fragment_from_text(key: &str, text: &str) -> Option<String> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let specific = match key {
        "memory.get" if lower.starts_with("loaded ") => Some("loaded".to_owned()),
        "memory.write" if lower.starts_with("saved ") => Some("saved".to_owned()),
        "memory.delete" if lower.starts_with("deleted ") => Some("removed".to_owned()),
        "plan.clear" if lower.contains("cleared") => Some("cleared".to_owned()),
        _ => None,
    };
    specific.or_else(|| discovery_text_result_fragment(key, text))
}

fn discovery_text_result_fragment(key: &str, text: &str) -> Option<String> {
    let is_discovery = matches!(
        key,
        "tools.list"
            | "tools.search"
            | "tools.tags"
            | "tools.plugins.list"
            | "tools.plugins.search"
            | "tools.plugins.tags"
            | "tools.plugins_list"
            | "tools.plugins_search"
            | "tools.plugins_tags"
            | "tools_list"
            | "tools_search"
            | "tools_tags"
    );
    if !is_discovery {
        return None;
    }
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let returned_marker = line.to_ascii_lowercase().find("returned ")?;
    let numbers = line[returned_marker + "returned ".len()..]
        .split_whitespace()
        .take(3)
        .filter_map(|value| {
            value
                .trim_end_matches(|character: char| !character.is_ascii_digit())
                .parse::<usize>()
                .ok()
        })
        .collect::<Vec<_>>();
    if numbers.len() < 2 {
        return None;
    }
    let label = if key.contains("plugins") {
        if key.ends_with("tags") || key.ends_with("_tags") {
            "tags"
        } else {
            "plugins"
        }
    } else if key.ends_with("tags") || key.ends_with("_tags") {
        "tags"
    } else {
        "tools"
    };
    let mut fragment = format!("{}/{} {label}", numbers[0], numbers[1]);
    if line.to_ascii_lowercase().contains("more available")
        || text.to_ascii_lowercase().contains("more available")
    {
        fragment.push_str(" · more available");
    }
    Some(fragment)
}

pub(crate) fn tool_result_fragment(
    key: &str,
    object: &Map<String, Value>,
    command: Option<&str>,
) -> Option<String> {
    // Shell payloads carry both a lifecycle status and the more useful exit
    // code/process facts. Prefer the latter so `shell.exec` ends as `passed`
    // or `failed · exit 1`, while list/logs/stop calls still report what they
    // actually returned.
    if is_local_shell_identity(key)
        && let Some(fragment) = shell_result_fragment(key, object, command)
    {
        return Some(fragment);
    }

    // A failure-like terminal state is authoritative. A successful
    // `status: completed` is intentionally deferred until after
    // tool-specific facts have been inspected: provider/web/MCP envelopes
    // commonly carry both `status: completed` and useful `results`,
    // `sources`, or `pending_calls`, and the latter makes a much better
    // headline. A bare `{status: completed}` still falls back to `completed`
    // at the end of this function.
    let terminal_status = object
        .get("status")
        .or_else(|| object.get("state"))
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_result_status);
    if let Some(status) = terminal_status.as_deref()
        && matches!(status, "running" | "queued")
    {
        return Some(status.to_owned());
    }
    match key {
        "report.findings" => {
            if let Some(fragment) = findings_result_fragment(object) {
                return Some(fragment);
            }
        }
        "session.environment" => {
            let branch = object
                .get("git_branch")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty());
            let sha = object
                .get("git_short_sha")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty());
            if let Some(branch) = branch {
                let mut fragment = match sha {
                    Some(sha) => format!("{branch} @ {sha}"),
                    None => branch.to_owned(),
                };
                if object.get("git_dirty").and_then(serde_json::Value::as_bool) == Some(true) {
                    fragment.push_str(" · dirty");
                }
                return Some(fragment);
            }
        }
        "session.model" => {
            if let Some(fragment) = model_result_fragment(object) {
                return Some(fragment);
            }
        }
        "session.tokens" => {
            if let Some(fragment) = token_result_fragment(object) {
                return Some(fragment);
            }
        }
        "session.rename" => {
            if object.contains_key("session") || object.contains_key("title") {
                return Some("renamed".to_owned());
            }
        }
        "session.get" => {
            if let Some(fragment) = session_result_fragment(object) {
                return Some(fragment);
            }
        }
        "interaction.ask" => {
            if let Some(fragment) = interaction_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "interaction.notify" => {
            if let Some(fragment) = interaction_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "lsp.servers"
        | "lsp.start"
        | "lsp.stop"
        | "lsp.definition"
        | "lsp.references"
        | "lsp.hover"
        | "lsp.diagnostics"
        | "lsp.implementation"
        | "lsp.symbols"
        | "lsp.diagnostics_many" => {
            if let Some(fragment) = lsp_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "cron.create" | "cron.list" | "cron.delete" | "cron.update" | "cron.pause"
        | "cron.resume" | "cron.history" => {
            if let Some(fragment) = cron_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "monitor.start" | "monitor.stop" | "monitor" => {
            if let Some(fragment) = monitor_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "web.search" | "web.crawl" | "web.query" | "web.fetch_many" => {
            if let Some(fragment) = web_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        value if is_provider_tool_identity(value) => {
            if let Some(fragment) = provider_result_fragment(value, object) {
                return Some(fragment);
            }
        }
        "mcp.resources.list"
        | "mcp.resources.templates.list"
        | "mcp.resources.read"
        | "mcp.prompts.list"
        | "mcp.prompts.get"
        | "mcp.tools.call"
        | "mcp.tools.search"
        | "mcp.connections.list"
        | "mcp.connections.get"
        | "mcp.connections.reconnect" => {
            if let Some(fragment) = mcp_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "memory.search" | "memory.get" | "memory.list" | "memory.write" | "memory.delete" => {
            if let Some(fragment) = memory_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "plan.get" | "plan.set" | "plan.edit" | "plan.phase" | "plan.review" | "plan.clear" => {
            if let Some(fragment) = plan_result_fragment(object) {
                return Some(fragment);
            }
        }
        "tools.list"
        | "tools.search"
        | "tools.tags"
        | "tools.plugins.list"
        | "tools.plugins.search"
        | "tools.plugins.tags"
        | "tools.plugins_list"
        | "tools.plugins_search"
        | "tools.plugins_tags"
        | "tools_list"
        | "tools_search"
        | "tools_tags" => {
            if let Some(fragment) = discovery_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "agent.spawn" | "agent.message" | "agent.wait" | "agent.followup" | "agent.cancel" => {
            return agent_result_fragment(key, object);
        }
        "settings.get" | "settings.list" | "settings.inspect" => {
            if let Some(fragment) = settings_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "snapshot.enter" => {
            let branch = object
                .get("branch")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty());
            let path = object
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty());
            if let Some(branch) = branch {
                return Some(format!("entered · {branch}"));
            }
            if path.is_some() {
                return Some("entered".to_owned());
            }
        }
        "snapshot.exit" => {
            if let Some(action) = object
                .get("action")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                return Some(normalize_tool_title(action.replace('_', " ")));
            }
            if object
                .get("path")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| !value.trim().is_empty())
            {
                return Some("exited".to_owned());
            }
        }
        "browser.open" | "browser.snapshot" | "browser.click" | "browser.type" | "browser.wait"
        | "browser.action" | "browser.upload" => {
            if let Some(fragment) = browser_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "browser.close" => {
            if let Some(closed) = object.get("closed").and_then(Value::as_bool) {
                return Some(if closed { "closed" } else { "not closed" }.to_owned());
            }
        }
        "browser.frames" => {
            if let Some(frames) = first_array(object, &["frames"]) {
                return Some(format_count(frames.len(), "frames"));
            }
        }
        "browser.inspect" => {
            if let Some(count) = object.get("match_count").and_then(value_as_u64) {
                return Some(format_count(count as usize, "matches"));
            }
        }
        "browser.shutdown" => {
            if let Some(sessions) = object
                .get("closed_sessions")
                .and_then(serde_json::Value::as_array)
            {
                return Some(format_count(sessions.len(), "pages closed"));
            }
            if let Some(closed) = object.get("closed").and_then(serde_json::Value::as_bool) {
                return Some(if closed { "closed" } else { "not running" }.to_owned());
            }
        }
        "fs.write" => {
            let kind = object.get("kind").and_then(serde_json::Value::as_str);
            let bytes = object.get("bytes").and_then(value_as_u64);
            return match (kind, bytes) {
                (Some(kind), Some(bytes)) => Some(format!(
                    "{} · {}",
                    normalize_result_status(kind).unwrap_or_else(|| normalize_tool_title(kind)),
                    format_bytes(bytes)
                )),
                (Some(kind), None) => {
                    normalize_result_status(kind).or_else(|| Some(normalize_tool_title(kind)))
                }
                _ => None,
            };
        }
        "fs.replace" => {
            if let Some(count) = object.get("replacements").and_then(value_as_u64) {
                return Some(format_count(count as usize, "replacements"));
            }
        }
        "fs.glob" => {
            if let Some(fragment) = FileSearchResultFacts::glob(object).result_fragment() {
                return Some(fragment);
            }
        }
        "fs.grep" => {
            if let Some(fragment) = FileSearchResultFacts::grep(object).result_fragment() {
                return Some(fragment);
            }
        }
        "fs.read" => {
            let count = object
                .get("loaded_paths")
                .and_then(serde_json::Value::as_array)
                .map(|paths| paths.len() as u64);
            let attachment = object
                .get("attachment")
                .and_then(serde_json::Value::as_object);
            if let Some(count) = count {
                let mut fragment = format_count(count as usize, "files loaded");
                if object.get("truncated").and_then(serde_json::Value::as_bool) == Some(true) {
                    fragment.push_str(" · truncated");
                }
                return Some(fragment);
            }
            if let Some(size) = attachment
                .and_then(|attachment| attachment.get("size_bytes"))
                .and_then(value_as_u64)
            {
                return Some(format!("loaded · {}", format_bytes(size)));
            }
        }
        "fs.document" => {
            if let Some(lines) = object.get("matching_lines").and_then(value_as_u64) {
                let boundary =
                    if object.get("truncated").and_then(serde_json::Value::as_bool) == Some(true) {
                        " · truncated"
                    } else {
                        ""
                    };
                return Some(format!("{lines} matching lines{boundary}"));
            }
        }
        "fs.read_many" => {
            if let Some(files) = object.get("files").and_then(serde_json::Value::as_array) {
                let errors = object
                    .get("error_count")
                    .and_then(value_as_u64)
                    .map_or_else(
                        || {
                            files
                                .iter()
                                .filter(|file| {
                                    file.get("error").is_some_and(has_error_value)
                                        || file["status"] == "error"
                                })
                                .count()
                        },
                        |errors| errors as usize,
                    );
                let read = object
                    .get("success_count")
                    .and_then(value_as_u64)
                    .map_or_else(
                        || {
                            files
                                .iter()
                                .filter(|file| {
                                    !file.get("error").is_some_and(has_error_value)
                                        && file.get("status").and_then(Value::as_str).is_none_or(
                                            |status| matches!(status, "read" | "ok" | "completed"),
                                        )
                                })
                                .count()
                        },
                        |read| read as usize,
                    );
                let mut count = format_count(read, "files read");
                if errors > 0 {
                    count.push_str(&format!(" · {}", format_count(errors, "errors")));
                }
                return Some(
                    if object.get("truncated").and_then(serde_json::Value::as_bool) == Some(true) {
                        format!("{count} · truncated")
                    } else {
                        count
                    },
                );
            }
        }
        "fs.stat" => {
            let kind = object.get("kind").and_then(serde_json::Value::as_str);
            let size = object.get("size").and_then(value_as_u64);
            if let Some(kind) = kind {
                return Some(match size {
                    Some(size) => {
                        format!("{} · {}", normalize_tool_title(kind), format_bytes(size))
                    }
                    None => normalize_tool_title(kind),
                });
            }
        }
        "chatgpt.image_generate"
        | "chatgpt.responses_image_generation"
        | "chatgpt.image_edit"
        | "gemini.image_generation"
        | "gemini.image_edit" => {
            if let Some(bytes) = object.get("size_bytes").and_then(value_as_u64) {
                return Some(format!("image · {}", format_bytes(bytes)));
            }
            if let Some(mime) = object.get("mime").and_then(serde_json::Value::as_str) {
                return Some(normalize_tool_title(mime));
            }
        }
        "web.fetch" | "web.read" | "web_fetch" | "claude.web_fetch" => {
            if let Some(status) = object.get("status").and_then(value_as_u64) {
                return Some(format!("HTTP {status}"));
            }
        }
        "settings.validate" => {
            if let Some(fragment) = settings_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "settings.set" | "settings.patch" | "settings.delete" => {
            if let Some(fragment) = settings_result_fragment(key, object) {
                return Some(fragment);
            }
        }
        "snapshot.status" | "repo.status" => {
            if let Some(changes) = object.get("changes").and_then(serde_json::Value::as_array) {
                let mut parts = vec![format_count(changes.len(), "files changed")];
                if object.get("dirty").and_then(serde_json::Value::as_bool) == Some(true) {
                    parts.push("dirty".to_owned());
                }
                return Some(parts.join(" · "));
            }
            if let Some(snapshots) = object
                .get("snapshots")
                .and_then(serde_json::Value::as_array)
            {
                return Some(format_count(snapshots.len(), "snapshots"));
            }
        }
        "browser.list" => {
            if let Some(sessions) = object.get("sessions").and_then(serde_json::Value::as_array) {
                return Some(format_count(sessions.len(), "pages"));
            }
        }
        "browser.screenshot" | "browser.download" => {
            if let Some(bytes) = object.get("size_bytes").and_then(value_as_u64) {
                return Some(format!("saved · {}", format_bytes(bytes)));
            }
        }
        _ => {}
    }

    if let Some(calls) = first_array(object, &["pending_calls", "pending_actions", "tool_calls"])
        && !calls.is_empty()
    {
        return Some(format_count(calls.len(), "pending calls"));
    }
    if object
        .get("continuation_required")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return Some("continuation required".to_owned());
    }
    if let Some(sources) = object.get("sources").and_then(serde_json::Value::as_array) {
        return Some(format_count(sources.len(), "sources"));
    }
    terminal_status
}

pub(crate) fn is_local_shell_identity(key: &str) -> bool {
    matches!(key, "shell" | "bash" | "local_shell")
        || (key.starts_with("shell.")
            && agena_domain::ToolPermissionConfig::canonical_shell_tool_name(key).is_some())
}

pub(crate) fn exit_code_fragment(code: i64) -> String {
    if code == 0 {
        "passed".to_owned()
    } else {
        format!("failed · exit {code}")
    }
}

fn shell_result_fragment(
    key: &str,
    object: &Map<String, Value>,
    command: Option<&str>,
) -> Option<String> {
    match key {
        "shell.list" => object
            .get("processes")
            .and_then(serde_json::Value::as_array)
            .map(|processes| format_count(processes.len(), "processes")),
        "shell.stop" => {
            if let Some(stopped) = object
                .get("stopped")
                .or_else(|| object.get("removed"))
                .and_then(serde_json::Value::as_bool)
            {
                return Some(if stopped {
                    "stopped".to_owned()
                } else {
                    "not found".to_owned()
                });
            }
            object
                .get("status")
                .or_else(|| object.get("state"))
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_result_status)
                .or_else(|| Some("stopped".to_owned()))
        }
        _ => {
            if let Some(status) = object
                .get("status")
                .or_else(|| object.get("state"))
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_result_status)
                && matches!(
                    status.as_str(),
                    "failed" | "cancelled" | "timed out" | "stopped"
                )
            {
                return Some(status);
            }
            let interpretation = object
                .get("exit_interpretation")
                .or_else(|| {
                    object
                        .get("metadata")
                        .and_then(|metadata| metadata.get("exit_interpretation"))
                })
                .and_then(Value::as_str);
            let code = object.get("exit_code").and_then(value_as_i64);
            let command = command.or_else(|| object.get("command").and_then(Value::as_str));
            let interpretation = interpretation.or_else(|| {
                let code = i32::try_from(code?).ok()?;
                let is_bash =
                    key == "bash" || object.get("shell").and_then(Value::as_str) == Some("bash");
                is_bash.then_some(())?;
                let analysis = shell_analysis::analyze_command(command?);
                Some(shell_analysis::interpret_exit_code(&analysis, code, false).label())
            });
            if let Some(outcome) = match interpretation {
                Some("no_matches") => Some("no matches"),
                Some("differences_found") => Some("differences found"),
                Some("success") => Some("passed"),
                _ => None,
            } {
                return Some(outcome.to_owned());
            }
            if let Some(exit_code) = code {
                return Some(if exit_code == 0 && interpretation == Some("error") {
                    "failed".to_owned()
                } else {
                    exit_code_fragment(exit_code)
                });
            }
            object
                .get("status")
                .or_else(|| object.get("state"))
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_result_status)
        }
    }
}

pub(crate) fn is_provider_tool_identity(key: &str) -> bool {
    key.starts_with("chatgpt.")
        || key.starts_with("claude.")
        || key.starts_with("gemini.")
        || key.starts_with("openai.")
}

fn provider_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let key = provider_tools::canonical_cloud_identity(key);
    let pending = first_array(object, &["pending_calls", "pending_actions", "tool_calls"])
        .filter(|calls| !calls.is_empty())
        .map(|calls| format_count(calls.len(), "pending calls"));
    if let Some(pending) = pending {
        return Some(pending);
    }
    if object
        .get("continuation_required")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return Some("continuation required".to_owned());
    }

    // Provider envelopes intentionally share one outer shape, but the useful
    // completion fact is tool-specific. Keep that fact compact here instead
    // of making every provider look like the same generic "response
    // received": file search should report files, maps should report places,
    // code execution should report its outcome, and a computer call should
    // report the action/page it reached.
    if let Some(fragment) = provider_operation_result_fragment(key, object) {
        return Some(fragment);
    }

    let sources = object
        .get("sources")
        .and_then(serde_json::Value::as_array)
        .filter(|sources| !sources.is_empty())
        .map(|sources| format_count(sources.len(), "sources"));
    if let Some(sources) = sources {
        return Some(sources);
    }

    // Provider payloads deliberately keep the full response in the raw text
    // channel and store only a bounded receipt/assistant-content envelope in
    // the structured payload. A stable fact is more useful in a collapsed row
    // than repeating the first sentence of an arbitrarily long answer.
    if object.get("pending").and_then(Value::as_bool) == Some(true) {
        return Some("pending".to_owned());
    }
    let response_received = object
        .get("response_id")
        .filter(|value| !value.is_null())
        .is_some()
        || object
            .get("assistant_content")
            .filter(|value| !value.is_null())
            .is_some()
        || object
            .get("response_receipt")
            .filter(|value| !value.is_null())
            .is_some()
        || ["response", "receipt_path"]
            .iter()
            .any(|key| object.get(*key).is_some_and(|value| !value.is_null()));
    if response_received {
        return Some(if key.contains("image") {
            "image response received".to_owned()
        } else {
            "response received".to_owned()
        });
    }
    None
}

fn provider_operation_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let count = |keys: &[&str], label: &str| provider_count_fact(object, keys, label);

    match key {
        "chatgpt.file_search" | "gemini.file_search" => count(
            &[
                "file_results",
                "file_search_results",
                "files",
                "documents",
                "matches",
                "results",
            ],
            "files",
        )
        .or_else(|| {
            count(
                &[
                    "file_count",
                    "retrieved_count",
                    "match_count",
                    "result_count",
                ],
                "files",
            )
        })
        .or_else(|| count(&["sources"], "files")),
        "gemini.google_maps" => count(
            &[
                "places",
                "map_results",
                "locations",
                "results",
                "groundingChunks",
            ],
            "places",
        )
        .or_else(|| count(&["place_count", "result_count", "total"], "places"))
        .or_else(|| count(&["sources"], "places")),
        "gemini.url_context" | "claude.web_fetch" => {
            if let Some(status) =
                provider_find_value(object, &["status", "http_status", "status_code"])
                    .and_then(value_as_u64)
            {
                return Some(format!("HTTP {status}"));
            }
            count(
                &["fetched_urls", "loaded_urls", "pages", "documents", "urls"],
                "pages",
            )
            .or_else(|| count(&["fetched_count", "loaded_count", "page_count"], "pages"))
            .or_else(|| count(&["sources"], "pages"))
        }
        "chatgpt.code_interpreter" | "claude.code_execution" | "gemini.code_execution" => {
            provider_execution_result_fragment(object)
        }
        "claude.advisor" => Some(
            if provider_find_value(object, &["error", "errors"]).is_some_and(has_error_value) {
                "failed"
            } else {
                "response received"
            }
            .to_owned(),
        ),
        "chatgpt.shell" => provider_execution_result_fragment(object),
        "chatgpt.count_tokens" | "claude.count_tokens" | "gemini.count_tokens" => count(
            &["input_tokens", "total_tokens", "totalTokens", "inputTokens"],
            "tokens",
        ),
        "chatgpt.image_generate"
        | "chatgpt.responses_image_generation"
        | "chatgpt.image_edit"
        | "gemini.image_generation"
        | "gemini.image_edit" => count(&["images", "outputs", "image_count"], "images"),
        _ => None,
    }
}

fn provider_execution_result_fragment(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    if provider_find_value(object, &["error", "errors"]).is_some_and(has_error_value) {
        return Some("failed".to_owned());
    }
    if let Some(exit_code) =
        provider_find_value(object, &["exit_code", "exitCode"]).and_then(value_as_i64)
    {
        return Some(exit_code_fragment(exit_code));
    }
    if let Some(outcome) = provider_find_value(object, &["outcome", "result_status"])
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_result_status)
    {
        return Some(if outcome == "completed" {
            "passed".to_owned()
        } else {
            outcome
        });
    }
    provider_find_value(object, &["outputs", "results", "output_count"]).and_then(|value| {
        value
            .as_array()
            .map(|values| format_count(values.len(), "outputs"))
            .or_else(|| value_as_u64(value).map(|count| format_count(count as usize, "outputs")))
    })
}

fn provider_count_fact(root: &Map<String, Value>, keys: &[&str], label: &str) -> Option<String> {
    let value = provider_find_value(root, keys)?;
    let count = value
        .as_array()
        .map(Vec::len)
        .or_else(|| value_as_u64(value).map(|value| value as usize))?;
    Some(format_count(count, label))
}

fn provider_find_value<'a>(object: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    fn visit<'a>(value: &'a Value, keys: &[&str], depth: usize) -> Option<&'a Value> {
        if depth > 6 {
            return None;
        }
        match value {
            Value::Object(object) => visit_object(object, keys, depth),
            Value::Array(values) => values
                .iter()
                .find_map(|child| visit(child, keys, depth + 1)),
            _ => None,
        }
    }
    fn visit_object<'a>(
        object: &'a Map<String, Value>,
        keys: &[&str],
        depth: usize,
    ) -> Option<&'a Value> {
        keys.iter()
            .find_map(|key| object.get(*key).filter(|value| !value.is_null()))
            .or_else(|| {
                object
                    .iter()
                    .filter(|(key, _)| !matches!(key.as_str(), "provider_raw" | "raw" | "trace"))
                    .find_map(|(_, child)| visit(child, keys, depth + 1))
            })
    }
    visit_object(object, keys, 0)
}

fn findings_result_fragment(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let total = object
        .get("findings")
        .and_then(|value| value.as_array().map(|values| values.len() as u64))
        .or_else(|| object.get("finding_count").and_then(value_as_u64))
        .or_else(|| {
            object
                .get("counts")
                .and_then(serde_json::Value::as_object)
                .map(|counts| counts.values().filter_map(value_as_u64).sum::<u64>())
        });
    let total = total?;
    let mut parts = vec![format_count(total as usize, "findings")];
    if let Some(counts) = object.get("counts").and_then(serde_json::Value::as_object) {
        for severity in ["critical", "high", "medium", "low", "info"] {
            if let Some(count) = counts.get(severity).and_then(value_as_u64)
                && count > 0
            {
                parts.push(format_count(count as usize, severity));
            }
        }
    }
    Some(parts.join(" · "))
}

fn model_result_fragment(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let values = ["model_provider_id", "model_adapter_id", "model_id"]
        .iter()
        .filter_map(|key| {
            object
                .get(*key)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(ToOwned::to_owned)
        })
        .collect::<Vec<_>>();
    if !values.is_empty() {
        return Some(values.join("/"));
    }
    object
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn token_result_fragment(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let current = object.get("current_tokens").and_then(value_as_u64);
    let remaining = object.get("remaining_tokens").and_then(value_as_u64);
    match (current, remaining) {
        (Some(current), Some(remaining)) => Some(format!("{current} used · {remaining} remaining")),
        (Some(current), None) => Some(format!("{current} used")),
        (None, Some(remaining)) => Some(format!("{remaining} remaining")),
        (None, None) => None,
    }
}

fn session_result_fragment(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let session = object
        .get("session")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(object);
    let id = session
        .get("id")
        .or_else(|| session.get("session_id"))
        .and_then(title_value_text);
    let title = session
        .get("title")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(normalize_tool_title);
    match (id, title) {
        (Some(id), Some(title)) => Some(format!("#{id} · {title}")),
        (Some(id), None) => Some(format!("#{id}")),
        (None, Some(title)) => Some(title),
        (None, None) => None,
    }
}

fn agent_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let state = object
        .get("status")
        .or_else(|| object.get("state"))
        .or_else(|| object.get("reason"))
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_result_status);
    state.or_else(|| {
        Some(
            match key {
                "agent.spawn" => "started",
                "agent.message" => "message queued",
                "agent.wait" => "awakened",
                "agent.followup" => "follow-up accepted",
                "agent.cancel" => "cancelled",
                _ => return None,
            }
            .to_owned(),
        )
    })
}

fn settings_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let path = object
        .get("path")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(normalize_tool_title);
    match key {
        "settings.get" => {
            let source = object
                .get("source")
                .or_else(|| object.get("layer"))
                .and_then(serde_json::Value::as_str)
                .map(normalize_tool_title);
            // The path is already part of the call-time title. Only append
            // the resolved source here; repeating the path makes a completed
            // row look like `Read setting path · path · workspace`.
            let parts = source.or_else(|| path.map(|_| "read".to_owned()));
            if let Some(parts) = parts {
                return Some(parts);
            }
        }
        "settings.list" => {
            let count = object
                .get("items")
                .and_then(|value| value.as_array().map(|values| values.len() as u64))
                .or_else(|| object.get("count").and_then(value_as_u64));
            if let Some(count) = count {
                return Some(format_count(count as usize, "settings"));
            }
        }
        "settings.inspect" => {
            if path.is_some() {
                // The inspected path is part of the initial title. The
                // completion fact only needs to say that the inspection
                // succeeded.
                return Some("inspected".to_owned());
            }
        }
        "settings.set" | "settings.delete" | "settings.patch" => {
            let changed = object.get("changed").and_then(serde_json::Value::as_bool);
            let deleted = object.get("deleted").and_then(serde_json::Value::as_bool);
            let operation = if key == "settings.delete" && deleted == Some(true) {
                Some("removed".to_owned())
            } else {
                changed.map(|value| if value { "updated" } else { "unchanged" }.to_owned())
            };
            let dry_run = object.get("dry_run").and_then(serde_json::Value::as_bool) == Some(true);
            let reload = object
                .get("reload_required")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            let updated_paths = object
                .get("updated_paths")
                .and_then(|value| value.as_array().map(|values| values.len() as u64))
                .map(|value| format_count(value as usize, "settings updated"));
            let mut parts = Vec::new();
            if dry_run {
                parts.push("preview".to_owned());
            }
            if let Some(operation) = operation {
                parts.push(operation);
            }
            if let Some(updated_paths) = updated_paths {
                parts.push(updated_paths);
            }
            if reload {
                parts.push("reload required".to_owned());
            }
            if !parts.is_empty() {
                return Some(parts.join(" · "));
            }
        }
        "settings.validate" => {
            if let Some(valid) = object.get("valid").and_then(serde_json::Value::as_bool) {
                let result = if valid { "valid" } else { "invalid" };
                if let Some(warnings) = object.get("warnings").and_then(serde_json::Value::as_array)
                    && !warnings.is_empty()
                {
                    return Some(format!(
                        "{result} · {}",
                        format_count(warnings.len(), "warnings")
                    ));
                }
                return Some(result.to_owned());
            }
        }
        _ => {}
    }
    None
}

fn mcp_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let mut parts = Vec::new();
    match key {
        "mcp.resources.list" => {
            if let Some(resources) = object
                .get("resources")
                .and_then(serde_json::Value::as_array)
            {
                parts.push(format_count(resources.len(), "resources"));
            }
        }
        "mcp.resources.templates.list" => {
            if let Some(templates) = object
                .get("resource_templates")
                .and_then(serde_json::Value::as_array)
            {
                parts.push(format_count(templates.len(), "resource templates"));
            }
        }
        "mcp.resources.read" => {
            if let Some(contents) = object.get("contents").and_then(serde_json::Value::as_array) {
                parts.push(format_count(contents.len(), "content blocks"));
            }
        }
        "mcp.prompts.list" => {
            if let Some(prompts) = object.get("prompts").and_then(serde_json::Value::as_array) {
                parts.push(format_count(prompts.len(), "prompts"));
            }
        }
        "mcp.prompts.get" => {
            if let Some(messages) = object.get("messages").and_then(serde_json::Value::as_array) {
                parts.push(format_count(messages.len(), "messages"));
            }
        }
        "mcp.tools.call" => {
            if let Some(content) = object.get("content").and_then(serde_json::Value::as_array) {
                parts.push(format_count(content.len(), "content blocks"));
            }
            if object
                .get("structured_content")
                .is_some_and(|value| !value.is_null())
            {
                parts.push("structured result".to_owned());
            }
        }
        "mcp.tools.search" => {
            if let Some(results) = object.get("results").and_then(serde_json::Value::as_array) {
                parts.push(format_count(results.len(), "tools"));
            }
        }
        "mcp.connections.list" => {
            if let Some(connections) = object
                .get("connections")
                .and_then(serde_json::Value::as_array)
            {
                parts.push(format_count(connections.len(), "connections"));
                let connected = connections
                    .iter()
                    .filter(|item| item["state"] == "connected")
                    .count();
                parts.push(format!("{connected} connected"));
            }
        }
        "mcp.connections.get" | "mcp.connections.reconnect" => {
            if let Some(state) = object.get("state").and_then(serde_json::Value::as_str) {
                parts.push(normalize_tool_title(state));
            }
            if let Some(tool_count) = object.get("tool_count").and_then(value_as_u64) {
                parts.push(format_count(tool_count as usize, "tools"));
            }
        }
        _ => {}
    }
    append_cursor_fact(&mut parts, object);
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn memory_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    match key {
        "memory.search" => object
            .get("results")
            .or_else(|| object.get("matches"))
            .and_then(serde_json::Value::as_array)
            .map(|results| format_count(results.len(), "matches")),
        "memory.list" => object
            .get("memories")
            .and_then(serde_json::Value::as_array)
            .map(|memories| format_count(memories.len(), "records")),
        "memory.get" => object
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .map(|_| {
                if object.get("found").and_then(serde_json::Value::as_bool) == Some(false) {
                    "not found".to_owned()
                } else {
                    "loaded".to_owned()
                }
            }),
        "memory.write" => {
            let saved = object
                .get("saved")
                .or_else(|| object.get("written"))
                .or_else(|| object.get("created"))
                .and_then(serde_json::Value::as_bool);
            saved.map(|saved| {
                if saved {
                    "saved".to_owned()
                } else {
                    "not saved".to_owned()
                }
            })
        }
        "memory.delete" => object
            .get("removed")
            .or_else(|| object.get("deleted"))
            .and_then(serde_json::Value::as_bool)
            .map(|removed| {
                if removed {
                    "removed".to_owned()
                } else {
                    "not found".to_owned()
                }
            }),
        _ => None,
    }
}

fn interaction_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    match key {
        "interaction.ask" => {
            let timed_out =
                object.get("timed_out").and_then(serde_json::Value::as_bool) == Some(true);
            let answered = object
                .get("answers")
                .and_then(serde_json::Value::as_object)
                .map(|answers| {
                    answers
                        .values()
                        .filter(|value| match value {
                            serde_json::Value::Array(values) => !values.is_empty(),
                            serde_json::Value::String(value) => !value.trim().is_empty(),
                            serde_json::Value::Null => false,
                            _ => true,
                        })
                        .count()
                });
            let questions = object
                .get("questions")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len);
            let mut parts = Vec::new();
            if let Some(answered) = answered {
                parts.push(format_count(answered, "answered"));
            } else if let Some(questions) = questions {
                parts.push(format_count(questions, "questions"));
            }
            if timed_out {
                parts.push("timed out".to_owned());
            }
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
        "interaction.notify" => {
            let level = object
                .get("level")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(|value| normalize_tool_title(value.replace('_', " ")));
            let title = object
                .get("title")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(normalize_tool_title);
            let parts = level.into_iter().chain(title).collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
        _ => None,
    }
}

fn lsp_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    match key {
        "lsp.servers" => object
            .get("servers")
            .and_then(serde_json::Value::as_array)
            .map(|servers| format_count(servers.len(), "servers")),
        "lsp.start" => object
            .get("server")
            .and_then(title_value_text)
            .map(|server| format!("{server} running")),
        "lsp.stop" => object
            .get("stopped_instances")
            .and_then(value_as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .map(|count| format_count(count, "instances stopped")),
        "lsp.definition" => object
            .get("locations")
            .and_then(serde_json::Value::as_array)
            .map(|locations| format_count(locations.len(), "definitions")),
        "lsp.references" => object
            .get("locations")
            .and_then(serde_json::Value::as_array)
            .map(|locations| format_count(locations.len(), "references")),
        "lsp.implementation" => object
            .get("locations")
            .and_then(serde_json::Value::as_array)
            .map(|locations| format_count(locations.len(), "implementations")),
        "lsp.symbols" => object
            .get("symbols")
            .and_then(serde_json::Value::as_array)
            .map(|symbols| format_count(symbols.len(), "symbols")),
        "lsp.diagnostics_many" => object
            .get("files")
            .and_then(serde_json::Value::as_array)
            .map(|files| format_count(files.len(), "files")),
        "lsp.hover" => object
            .get("contents")
            .filter(|value| match value {
                serde_json::Value::String(value) => !value.trim().is_empty(),
                serde_json::Value::Null => false,
                _ => true,
            })
            .map(|_| "hover returned".to_owned())
            .or_else(|| Some("no hover information".to_owned())),
        "lsp.diagnostics" => {
            let state = object.get("state").and_then(Value::as_str);
            let count = object
                .get("total_diagnostics")
                .and_then(value_as_u64)
                .or_else(|| {
                    object
                        .get("entries")
                        .and_then(Value::as_array)
                        .map(|entries| entries.len() as u64)
                });
            if matches!(state, Some("unknown" | "unavailable")) && count.unwrap_or_default() == 0 {
                return Some("diagnostics unavailable".to_owned());
            }
            count.map(|count| format_count(count as usize, "diagnostics"))
        }
        _ => None,
    }
}

fn cron_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    match key {
        "cron.create" => {
            let mut parts = vec!["created".to_owned()];
            if let Some(next) = object
                .get("next_fire_at")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                parts.push(format!("next run {}", compact_result_timestamp(next)));
            }
            Some(parts.join(" · "))
        }
        "cron.list" => object
            .get("jobs")
            .and_then(serde_json::Value::as_array)
            .map(|jobs| format_count(jobs.len(), "schedules")),
        "cron.delete" => object
            .get("removed")
            .and_then(serde_json::Value::as_bool)
            .map(|removed| if removed { "removed" } else { "not found" }.to_owned()),
        "cron.update" | "cron.pause" | "cron.resume" => {
            let job = object
                .get("job")
                .and_then(serde_json::Value::as_object)
                .unwrap_or(object);
            let mut parts = Vec::new();
            if key == "cron.pause" {
                parts.push("paused".to_owned());
            } else if key == "cron.resume" {
                parts.push(
                    if job.get("completed").and_then(serde_json::Value::as_bool) == Some(true) {
                        "already completed".to_owned()
                    } else {
                        "resumed".to_owned()
                    },
                );
            } else {
                parts.push("updated".to_owned());
            }
            if let Some(next) = job
                .get("next_fire_at")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                parts.push(format!("next run {}", compact_result_timestamp(next)));
            }
            Some(parts.join(" · "))
        }
        "cron.history" => object
            .get("entries")
            .and_then(serde_json::Value::as_array)
            .map(|entries| format_count(entries.len(), "runs")),
        _ => None,
    }
}

fn compact_result_timestamp(value: &str) -> String {
    let value = value.trim();
    if value.is_ascii()
        && value.len() >= 16
        && value.as_bytes().get(10) == Some(&b'T')
        && value.as_bytes().get(13) == Some(&b':')
    {
        let mut compact = format!("{} {}", &value[..10], &value[11..16]);
        if value.ends_with('Z') {
            compact.push('Z');
        } else if value.as_bytes().get(19) == Some(&b'+') || value.as_bytes().get(19) == Some(&b'-')
        {
            compact.push_str(&value[19..value.len().min(25)]);
        }
        compact
    } else {
        normalize_tool_title(value)
    }
}

fn monitor_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let action = object
        .get("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| key.rsplit('.').next().unwrap_or("monitor"));
    let status = object
        .get("status")
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_result_status);
    match action.to_ascii_lowercase().as_str() {
        "start" => match status {
            Some(status) if status == "running" => Some(status),
            Some(status) if matches!(status.as_str(), "failed" | "cancelled" | "timed out") => {
                Some(status)
            }
            Some(status) => Some(format!("started · {status}")),
            None => Some("started".to_owned()),
        },
        "stop" => match status {
            Some(status) if matches!(status.as_str(), "failed" | "cancelled" | "timed out") => {
                Some(status)
            }
            _ => Some("stopped".to_owned()),
        },
        _ => status,
    }
}

fn web_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    match key {
        "web.search" | "web.query" => {
            let count = object
                .get("results")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len)?;
            let engine = object
                .get("engine")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(normalize_tool_title);
            let mut parts = vec![format_count(count, "results")];
            if let Some(engine) = engine {
                parts.push(engine);
            }
            Some(parts.join(" · "))
        }
        "web.fetch_many" => object
            .get("usable_count")
            .and_then(value_as_u64)
            .map(|count| format!("{count} readable pages")),
        "web.crawl" => {
            let mut parts = Vec::new();
            for (field, label) in [
                ("stored_count", "indexed"),
                ("cached_count", "cached"),
                ("failure_count", "failures"),
            ] {
                if let Some(value) = object.get(field).and_then(value_as_u64) {
                    parts.push(format!("{value} {label}"));
                }
            }
            if parts.is_empty() {
                object
                    .get("documents")
                    .and_then(serde_json::Value::as_array)
                    .map(|documents| format_count(documents.len(), "documents"))
            } else {
                Some(parts.join(" · "))
            }
        }
        _ => None,
    }
}

fn plan_result_fragment(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    if object.get("cleared").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some("cleared".to_owned());
    }
    let plan = object
        .get("plan")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(object);
    let mut parts = Vec::new();
    if let Some(phase) = plan
        .get("phase")
        .and_then(serde_json::Value::as_str)
        .filter(|phase| !phase.trim().is_empty())
    {
        parts.push(normalize_tool_title(phase.replace('_', " ")));
    }
    if let Some(steps) = plan.get("steps").and_then(serde_json::Value::as_array) {
        let completed = steps
            .iter()
            .filter(|step| {
                matches!(
                    step.get("status").and_then(serde_json::Value::as_str),
                    Some("completed" | "skipped")
                )
            })
            .count();
        parts.push(format!("{completed}/{} steps", steps.len()));
        let blocked = steps
            .iter()
            .filter(|step| {
                step.get("status").and_then(serde_json::Value::as_str) == Some("blocked")
            })
            .count();
        if blocked > 0 {
            parts.push(format_count(blocked, "blocked"));
        }
    }
    if let Some(decision) = object
        .get("decision")
        .and_then(serde_json::Value::as_str)
        .filter(|decision| !decision.trim().is_empty())
    {
        parts.push(normalize_tool_title(decision.replace('_', " ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn discovery_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let (count_key, label) = if key.contains("plugins") {
        if key.ends_with("tags") {
            ("tags", "tags")
        } else {
            ("plugins", "plugins")
        }
    } else if key.ends_with("tags") {
        ("tags", "tags")
    } else {
        ("tools", "tools")
    };
    if let Some(values) = object.get(count_key).and_then(serde_json::Value::as_array) {
        return Some(format_count(values.len(), label));
    }
    for key in ["returned", "returned_count", "count", "total_returned"] {
        if let Some(count) = object.get(key).and_then(value_as_u64) {
            return Some(format_count(count as usize, label));
        }
    }
    None
}

fn append_cursor_fact(
    parts: &mut Vec<String>,
    object: &serde_json::Map<String, serde_json::Value>,
) {
    if object
        .get("next_cursor")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cursor| !cursor.trim().is_empty())
    {
        parts.push("more available".to_owned());
    }
}

fn browser_result_fragment(
    key: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let result = object.get("result").and_then(serde_json::Value::as_object);
    let snapshot = object
        .get("snapshot")
        .and_then(serde_json::Value::as_object)
        .or_else(|| {
            result.and_then(|result| {
                result
                    .get("snapshot")
                    .and_then(serde_json::Value::as_object)
            })
        });
    let action = object
        .get("action")
        .or_else(|| result.and_then(|result| result.get("action")));
    if action.and_then(|action| action["status"].as_str()) == Some("outcome_unknown") {
        return Some("outcome unknown".to_owned());
    }
    if action
        .and_then(serde_json::Value::as_object)
        .and_then(|action| action.get("ok"))
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return Some("failed".to_owned());
    }
    let action_kind = action
        .and_then(|action| action.get("kind"))
        .and_then(serde_json::Value::as_str);
    if let Some(snapshot) = snapshot {
        let title = snapshot
            .get("title")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(normalize_tool_title);
        let elements = snapshot
            .get("elements")
            .and_then(|value| value.as_array().map(|values| values.len() as u64));
        let mut parts = Vec::new();
        match key {
            "browser.click" => parts.push("clicked".to_owned()),
            "browser.type" => parts.push("typed".to_owned()),
            "browser.wait" => parts.push("ready".to_owned()),
            "browser.action" => {
                parts.extend(action_kind.map(|kind| normalize_tool_title(kind.replace('_', " "))));
            }
            _ => {}
        }
        parts.extend(title);
        if !matches!(key, "browser.click" | "browser.type") {
            parts
                .extend(elements.map(|value| format_count(value as usize, "interactive elements")));
        }
        if !parts.is_empty() {
            return Some(parts.join(" · "));
        }
    }
    if object.get("elapsed_ms").and_then(value_as_u64).is_some() {
        return object
            .get("elapsed_ms")
            .and_then(value_as_u64)
            .map(|value| format!("waited {value} ms"));
    }
    if object.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
        || object
            .get("result")
            .and_then(serde_json::Value::as_object)
            .and_then(|result| result.get("ok"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    {
        return Some("completed".to_owned());
    }
    action_kind.map(|kind| normalize_tool_title(kind.replace('_', " ")))
}

fn first_array<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<&'a Vec<serde_json::Value>> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(serde_json::Value::as_array))
}

pub(crate) fn result_title_fragment_from_object(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    if let Some(failure) = terminal_failure(object) {
        return Some(failure.to_owned());
    }
    if let Some(exit_code) = object.get("exit_code").and_then(value_as_i64) {
        return Some(exit_code_fragment(exit_code));
    }

    // Grep returns both a numeric `matches` fact and a parallel `results`
    // array; the numeric fact is the more useful collapsed-row label.
    if let Some(count) = object.get("matches").and_then(value_as_u64) {
        return Some(format_count(count as usize, "matches"));
    }

    // Prefer explicitly named arrays before generic `count`/`total` fields.
    // Glob, for example, returns both `count` and `paths`; the latter tells us
    // that the count is a set of file matches rather than generic items.
    for (key, label) in [
        ("changes", "files changed"),
        ("loaded_paths", "files loaded"),
        ("files", "files"),
        ("paths", "matches"),
        ("matches", "matches"),
        ("findings", "findings"),
        ("tools", "tools"),
        ("servers", "servers"),
        ("snapshots", "snapshots"),
        ("resources", "resources"),
        ("resource_templates", "resource templates"),
        ("prompts", "prompts"),
        ("memories", "memories"),
        ("results", "results"),
        ("items", "results"),
        ("tasks", "tasks"),
        ("entries", "entries"),
        ("jobs", "schedules"),
        ("locations", "locations"),
        ("processes", "processes"),
        ("events", "events"),
        ("sources", "sources"),
        ("warnings", "warnings"),
    ] {
        if let Some(values) = object.get(key).and_then(serde_json::Value::as_array) {
            return Some(format_count(values.len(), label));
        }
    }

    for (key, label) in [
        ("count", "items"),
        ("total", "items"),
        ("tool_count", "tools"),
        ("finding_count", "findings"),
        ("result_count", "results"),
        ("changed_files", "files changed"),
        ("loaded_files", "files loaded"),
        ("file_count", "files"),
        ("source_count", "sources"),
        ("snapshot_count", "snapshots"),
        ("warning_count", "warnings"),
        ("event_count", "events"),
        ("memory_count", "memories"),
        ("total_tools", "tools"),
        ("returned_tools", "tools"),
        ("scanned_files", "files scanned"),
    ] {
        if let Some(count) = object.get(key).and_then(value_as_u64) {
            return Some(format_count(count as usize, label));
        }
    }

    if let Some(status) = object
        .get("status")
        .or_else(|| object.get("state"))
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_result_status)
    {
        return Some(status);
    }

    for key in ["summary", "message", "result", "title", "description"] {
        if let Some(value) = object.get(key).and_then(serde_json::Value::as_str)
            && let Some(value) = compact_result_text(value)
        {
            return Some(value);
        }
    }

    for key in ["created", "updated", "deleted", "removed", "saved"] {
        if object.get(key).and_then(serde_json::Value::as_bool) == Some(true) {
            return Some(match key {
                "created" => "created".to_owned(),
                "updated" => "updated".to_owned(),
                "deleted" | "removed" => "removed".to_owned(),
                "saved" => "saved".to_owned(),
                _ => unreachable!(),
            });
        }
    }

    // Provider and MCP envelopes commonly put the useful compact fact below
    // result, structured_content, or data. Inspect only these bounded
    // semantic containers; arbitrary recursive payload walking would make a
    // title depend on incidental nested JSON.
    for key in [
        "result",
        "structured_content",
        "data",
        "response",
        "plan",
        "task",
        "snapshot",
        "browser",
    ] {
        if let Some(nested) = object.get(key).and_then(serde_json::Value::as_object)
            && let Some(fragment) = result_title_fragment_from_object(nested)
        {
            return Some(fragment);
        }
    }
    None
}
