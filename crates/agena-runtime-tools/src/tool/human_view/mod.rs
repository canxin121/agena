//! Built-in human renderer for tool results.
//!
//! Tool output is durable machine-readable data, but the transcript should
//! present the useful facts a person needs to make a decision. This renderer
//! is the shared fallback for bundled tools: structured results become
//! Markdown, tables, command cards, diffs, or search results instead of a
//! generic JSON dump. JSON remains the last-resort representation for an
//! opaque result that has no readable text projection.

use agena_domain::{RawOutput, ViewBlock};
use agena_tool::{RenderContext, RenderError, ToolHumanRenderer, ToolResultData};
use serde::Deserialize;
use serde_json::Value;

/// A renderer for one built-in tool result. `tool_name` follows the same
/// resolution rules as [`crate::tool::payload::ToolPayloadOutput::from_tool_output`]; `command` and
/// `cwd` let shell executions render a `$ command` card instead of a bare
/// output card.
#[derive(Debug, Clone)]
pub struct BuiltinHumanRenderer {
    pub tool_name: String,
    /// The shell command line from the invocation input, when known.
    pub command: Option<String>,
    /// The working directory from the invocation input, when known.
    pub cwd: Option<String>,
}

mod attachments;
mod builders;
mod facts;
mod fallback;
mod fs;
mod lsp;
mod mcp;
mod provider;
mod shell;
#[cfg(test)]
mod tests;
mod web_browser;
mod workflow;

impl BuiltinHumanRenderer {
    const GENERIC_MAX_DEPTH: usize = 2;
    const GENERIC_MAX_ROWS: usize = 100;
    const GENERIC_MAX_COLUMNS: usize = 10;
    const GENERIC_MAX_VALUE_CHARS: usize = 1_200;
    const HUMAN_TEXT_MAX_CHARS: usize = 12_000;
    const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
    const MAX_DOCUMENT_BLOCKS: usize = 64;

    /// Preparing content returns only a reference. Nothing is displayed until
    /// the normal answer contains the fenced embed.
    pub fn inline_reply_model(tool_name: &str, raw: &RawOutput) -> Option<String> {
        if agena_domain::is_inline_ui_prepare_tool(tool_name) {
            let prepared = raw.payload.as_ref()?.get("inline_ui_prepared")?;
            let prepared = agena_domain::PreparedInlineUi::deserialize(prepared).ok()?;
            prepared.validate().ok()?;
            return Some(serde_json::json!({
                "reference": prepared.reference, "embed": prepared.marker(),
                "revision": raw.payload.as_ref().and_then(|value|value.get("revision")).cloned().unwrap_or(serde_json::json!(1)),
                "phase": raw.payload.as_ref().and_then(|value|value.get("phase")).cloned().unwrap_or(serde_json::json!("complete")),
                "message": "Not displayed yet. Insert embed unchanged in the answer; update this same reference for new facts."
            }).to_string());
        }
        None
    }

    pub fn new(tool_name: impl Into<String>) -> Self {
        Self {
            tool_name: tool_name.into(),
            command: None,
            cwd: None,
        }
    }

    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    fn inline_ui_is_prepared(tool_name: &str, raw: &RawOutput) -> bool {
        agena_domain::is_inline_ui_prepare_tool(tool_name)
            && raw
                .payload
                .as_ref()
                .and_then(|payload| payload.get("inline_ui_prepared"))
                .is_some_and(|prepared| {
                    prepared
                        .get("reference")
                        .and_then(Value::as_str)
                        .and_then(agena_domain::inline_reference_tool_id)
                        .is_some()
                        && prepared.get("document").is_some_and(Value::is_object)
                })
    }

    fn specific_tool_blocks(
        key: &str,
        raw: &RawOutput,
        data: &ToolResultData<'_>,
        command: Option<&str>,
        cwd: Option<&str>,
    ) -> Vec<ViewBlock> {
        let Some(object) = data.result_object().filter(|object| !object.is_empty()) else {
            return Vec::new();
        };
        match key {
            key if key.starts_with("fs.") => Self::specific_filesystem_blocks(key, object, raw),
            key if key.starts_with("shell.") || matches!(key, "shell" | "bash" | "local_shell") => {
                Self::shell_blocks(key, object, data.plain_text(), command, cwd)
            }
            key if key.starts_with("monitor.") || key == "monitor" => {
                Self::monitor_blocks(key, object, data.plain_text())
            }
            key if key.starts_with("lsp.") => Self::specific_lsp_blocks(key, object),
            key if key.starts_with("web.") => Self::specific_web_blocks(key, object),
            key if key.starts_with("browser.") => Self::specific_browser_blocks(key, object),
            key if key.starts_with("mcp.") => Self::specific_mcp_blocks(key, object, data),
            key if key.starts_with("chatgpt.")
                || key.starts_with("claude.")
                || key.starts_with("gemini.")
                || key.starts_with("openai.")
                || object.contains_key("response_receipt")
                || object.contains_key("continuation_required")
                || object.contains_key("pending_calls")
                || (object.contains_key("provider") && object.contains_key("tool")) =>
            {
                Self::specific_provider_blocks(key, object, data.plain_text())
            }
            key if key.starts_with("cron.") => Self::specific_cron_blocks(key, object),
            key if key.starts_with("interaction.") || key == "ask_user" => {
                Self::specific_interaction_blocks(key, object)
            }
            key if key.starts_with("session.") => Self::specific_session_blocks(key, object),
            key if key.starts_with("memory.") => Self::specific_memory_blocks(key, object),
            key if key.starts_with("plan.") => Self::specific_plan_blocks(key, object),
            key if key.starts_with("agent.") => Self::specific_agent_blocks(object),
            key if key.starts_with("settings.") => Self::specific_settings_blocks(key, object),
            "report.findings" => Self::specific_report_blocks(object),
            "repo.status" | "snapshot.status" | "snapshot.enter" | "snapshot.exit" => {
                Self::specific_repository_blocks(key, object)
            }
            "tool_search" => Self::tool_search_blocks(object),
            _ => Vec::new(),
        }
    }
}

impl ToolHumanRenderer for BuiltinHumanRenderer {
    fn render_human(
        &self,
        ctx: &RenderContext,
        raw: &RawOutput,
    ) -> Result<Vec<ViewBlock>, RenderError> {
        if Self::inline_ui_is_prepared(&self.tool_name, raw) {
            return Ok(vec![ViewBlock::Text {
                id: Some("inline-ui-prepared".into()),
                text: "Prepared rich content for a reference in the answer. No content is displayed by this tool call.".into(),
            }]);
        }
        let data = ToolResultData::new(raw);
        if let Some(blocks) = Self::project_external_agent(raw, &data) {
            return Ok(Self::compact_blocks(blocks));
        }
        let key = agena_tool::normalized_tool_identity(&self.tool_name);
        let mut blocks = Self::specific_tool_blocks(
            &key,
            raw,
            &data,
            self.command
                .as_deref()
                .filter(|command| !command.trim().is_empty())
                .or(ctx
                    .command
                    .as_deref()
                    .filter(|command| !command.trim().is_empty())),
            self.cwd.as_deref(),
        );
        if blocks.is_empty() {
            blocks = Self::specific_discovery_text_blocks(&key, data.plain_text());
            if blocks.is_empty() {
                blocks = Self::fallback(raw, &data);
            }
        } else {
            Self::append_unrendered_payload_text(&mut blocks, &key, &data);
        }
        if let Some(object) = data.result_object() {
            Self::append_post_edit_validation(&mut blocks, object);
        }
        Self::raw_attachment_blocks(&mut blocks, raw);
        Self::raw_flags(&mut blocks, raw, &data);
        if blocks.is_empty() && !raw.has_resources() {
            blocks.push(Self::empty_state_block(&key));
        }
        Ok(Self::compact_blocks(blocks))
    }
}
