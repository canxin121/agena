//! # agena-tool
//!
//! Provider-independent tool contracts.
//!
//! Concrete executors, built-in tools, plugin hosts, and permission policy
//! implementations belong in adapter/runtime crates rather than this crate.
//!
//! ## What lives here
//!
//! - **Tool descriptors** — normalization helpers ([`normalize_tool_title`],
//!   [`normalize_tool_summary`], [`compose_tool_title`]) and
//!   [`invocation_call_summary`].
//! - **Execution contracts** — [`PreparedToolInvocation`],
//!   [`ToolPermissionCheck`], and [`ToolExecutionSummary`].
//! - **Shell** — [`shell`] provides [`ShellRequest`] / [`ShellOutput`] and
//!   [`ShellError`]; [`shell_analysis`] analyzes command shapes.
//! - **Search** — [`tool_search`] matches tools against a query.
//! - **Value types** — [`ReadMode`],
//!   [`ToolAvailability`], patch operations, and cron summaries.

use std::collections::BTreeMap;
use std::time::Duration;

pub mod cli_catalog;
pub mod file_io;
mod invocation_title;
pub mod path_filter;
pub mod provider_tools;
mod result_data;
mod result_fragments;
pub mod shell;
pub mod shell_analysis;
pub mod tool_activity;
pub mod tool_search;
pub mod tool_title_locale;

#[cfg(test)]
mod title_tests;

use agena_domain::{PermissionAction, PermissionDecision, ToolInvocation};
pub use agena_plugin_contracts::{
    TOOL_SUMMARY_MAX_DISPLAY_WIDTH, TOOL_TITLE_MAX_DISPLAY_WIDTH, normalize_tool_summary,
    normalize_tool_title,
};
#[allow(unused_imports)]
use invocation_title::{action_is_noun_phrase_with_subject, singular_count_unit};
pub use invocation_title::{
    compact_result_text, completed_tool_title, completed_tool_title_for_state, compose_tool_title,
    initial_tool_title, invocation_call_summary, invocation_title_subject, is_tool_identity_title,
    normalized_tool_identity, tool_title_for_state,
};
pub use result_data::{
    FileSearchResultFacts, ToolResultData, embedded_result_json_offset, is_result_json_text,
    parse_result_json,
};
#[allow(unused_imports)]
use result_data::{has_error_value, terminal_failure};
pub use result_fragments::{result_title_fragment, result_title_fragment_for_tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub use tool_activity::{
    RenderContext, RenderError, ToolActivityEvent, ToolActivityResult, ToolHumanRenderer,
};
pub use tool_title_locale::localize_tool_title;

/// Rendering strategy for the built-in read tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    Text,
    Attachment,
    #[default]
    Auto,
}

/// One file-level change produced by the apply-patch tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedFileChange {
    pub path: String,
    pub kind: PatchOpKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_path: Option<String>,
}

/// Result metadata emitted after an apply-patch operation.
/// Completed changes are recovered through Git, not a generated inverse patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyPatchExecution {
    pub operation_id: String,
    pub files: Vec<AppliedFileChange>,
    pub diff: String,
    pub progress: Vec<String>,
}

impl ApplyPatchExecution {
    /// Decode the stable generic tool payload emitted by `fs.apply_patch`.
    ///
    /// Operator transports carry [`ToolExecutionSummary`] rather than
    /// executor-private result types. Keeping this projection here gives
    /// every client the same interpretation of the public payload.
    pub fn from_tool_payload(payload: &serde_json::Value) -> Option<Self> {
        let operation_id = payload.get("operation_id")?.as_str()?.to_owned();
        let changes: Vec<agena_domain::FileChangeRecord> = serde_json::from_value(
            payload
                .get("changes")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )
        .ok()?;
        let diff = payload
            .get("diff")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let progress = serde_json::from_value(
            payload
                .get("progress")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )
        .ok()?;
        Some(Self {
            operation_id,
            files: changes
                .into_iter()
                .map(|change| AppliedFileChange {
                    path: change.path,
                    kind: match change.kind {
                        agena_domain::FileChangeKind::Added => PatchOpKind::Add,
                        agena_domain::FileChangeKind::Updated => PatchOpKind::Update,
                        agena_domain::FileChangeKind::Deleted => PatchOpKind::Delete,
                        agena_domain::FileChangeKind::Moved => PatchOpKind::Move,
                    },
                    from_path: change.from_path,
                })
                .collect(),
            diff,
            progress,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Kind of a patch operation.
pub enum PatchOpKind {
    Add,
    Update,
    Delete,
    Move,
}

/// Presentation-neutral availability result for one builtin tool.
#[derive(Debug, Clone)]
pub struct ToolAvailability {
    pub tool_name: String,
    pub enabled: bool,
    pub reason: String,
}

/// Runtime-neutral summary of one completed tool execution.
///
/// Concrete executors may attach core transcript parts or file attachments;
/// those remain outside this contract. This value carries only the stable
/// textual presentation and metadata that a runtime/application boundary can
/// forward without depending on message or UI types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolExecutionSummary {
    pub title: String,
    pub summary: String,
    pub output_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ToolAttachmentSummary>,
}

/// Attachment metadata that can cross the executor/runtime boundary without
/// carrying the plugin SDK's concrete attachment source type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAttachmentSummary {
    pub kind: String,
    pub mime: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hint: Option<String>,
}

/// Stable model-facing summary for one scheduled cron job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CronJobSummary {
    pub id: String,
    pub kind: String,
    pub expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub at: Option<String>,
    pub prompt: String,
    pub next_fire_at: Option<String>,
    pub last_fired_at: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub misfire_policy: String,
    #[serde(default)]
    pub retry_max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_failure: Option<agena_failure::UserProblem>,
}

/// Stable history entry emitted by `cron.history`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CronRunSummary {
    pub job_id: String,
    pub triggered_at: String,
    pub finished_at: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<agena_failure::UserProblem>,
}

/// A permission decision attached to one tool access action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPermissionCheck {
    pub action: PermissionAction,
    pub decision: PermissionDecision,
}

/// Invocation after tool lookup/presentation has prepared it for execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedToolInvocation {
    pub invocation: ToolInvocation,
    pub title_override: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

/// Shell invocation after path/working-directory preparation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedShellCommand {
    pub command: String,
    pub cwd: std::path::PathBuf,
    /// Fully resolved environment after `shell.env` and `command.before`
    /// hooks. Carrying it with the prepared command prevents execution from
    /// re-entering synchronous plugin hooks on a blocking worker.
    pub env: std::collections::HashMap<String, String>,
    /// Resolved shell launch for `command`. `None` keeps the historical
    /// platform-default wrap for callers that never resolved a user shell.
    pub launch: Option<crate::shell::ShellLaunchSpec>,
}

#[derive(Debug, Clone)]
/// Request to execute a shell command.
pub struct ShellRequest {
    pub command: Vec<String>,
    pub cwd: std::path::PathBuf,
    pub env: std::collections::HashMap<String, String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
/// Output of a shell command execution.
pub struct ShellOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub aggregated_output: String,
    pub duration: Duration,
    pub timed_out: bool,
}

#[derive(Debug, thiserror::Error)]
/// Error from shell command execution.
pub enum ShellError {
    #[error("command cancelled")]
    Cancelled,
    #[error("invalid shell request: {0}")]
    InvalidRequest(String),
    #[error("failed to spawn child process: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("failed to wait for child process: {0}")]
    Wait(#[source] std::io::Error),
}
