//! # agena-runtime-tools
//!
//! Built-in tool execution and tool-facing runtime ports.
//!
//! This crate owns the tool-execution layer of the Agena runtime:
//!
//! - **Tool execution & orchestration** ([`tool`]): `ToolExecutor`, tool
//!   registry and name resolution, permission checks, hook dispatch, MCP
//!   forwarding, and built-in filesystem/search/LSP/shell/cron/ask-user tools.
//! - **Process monitoring & interactive terminals** (`MonitorRegistry`,
//!   `TerminalRegistry`): session-owned background shell jobs, watched output
//!   notifications, and PTY-backed interactive terminal screens.
//! - **OS sandboxing & shell bridge** ([`shell_sandbox`], [`sandbox_worker`],
//!   [`shell_tool_bridge`]): native filesystem/network process isolation and
//!   the in-shell `agena tool` CLI bridge.
//! - **Workspace paths, media & atomic I/O** ([`media_input`], [`cli_tools`],
//!   `atomic_file`, `project_paths`): atomic file edits with mutation locks,
//!   validated media ingestion, generated artifact paths, and CLI inventory.
//!
//! ## Architecture Position
//!
//! Tool-execution layer beneath session orchestration (see
//! [agena_docs](../agena_docs/index.html) for the full workspace map).
//!
//! - **Upstream (consumed by):**
//!   [agena_runtime_session](../agena_runtime_session/index.html),
//!   [agena_runtime](../agena_runtime/index.html), and CLI tool-bridge helpers
//!   in [agena_cli](../agena_cli/index.html).
//! - **Downstream (depends on):** [agena_tool](../agena_tool/index.html),
//!   [agena_runtime_contracts](../agena_runtime_contracts/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html),
//!   [agena_plugin_sdk](../agena_plugin_sdk/index.html),
//!   [agena_mcp_client](../agena_mcp_client/index.html),
//!   [agena_lsp](../agena_lsp/index.html),
//!   [agena_skills](../agena_skills/index.html),
//!   [agena_process](../agena_process/index.html), and
//!   [agena_storage](../agena_storage/index.html).
//! - **Boundary:** Executes built-in tools, sandboxed shells, PTY terminals,
//!   and background process monitors; does not own provider streams, session
//!   transcripts, or network transport servers.
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_runtime_tools::{
//!     ToolExecutionRequest, default_monitor_registry, managed_process_id,
//!     tool::compact_tool_call_name,
//! };
//!
//! let request = ToolExecutionRequest {
//!     tool_name: compact_tool_call_name("agena.fs.read"),
//!     input_json: r#"{"file_path":"README.md"}"#.to_owned(),
//! };
//! let proc_id = managed_process_id(1, 42);
//! let _monitors = default_monitor_registry();
//! println!("{} -> {}", request.tool_name, proc_id);
//! ```

pub use agena_runtime_contracts::ToolSessionContext;
pub use agena_runtime_contracts::{authorization, identity, part, permission, provider_state};

mod atomic_file;
/// Host CLI tool availability probing and cached inventory.
pub mod cli_tools;
mod file_diff;
mod fs_broker;

pub use file_diff::{FileDiffPreview, file_diff_preview};
pub use fs_broker::read_regular_file_nofollow;
/// Local and byte-backed media ingestion, validation, and attachment conversion.
pub mod media_input;
mod monitor;
mod process_output;
mod profile_skills;
mod project_instructions;
mod project_paths;
/// Sandboxed worker process entrypoint and bundled worker dispatch.
pub mod sandbox_worker;
/// OS-level filesystem and network sandboxing for child shell processes.
pub mod shell_sandbox;
/// In-shell `agena tool` CLI bridge protocol, server, and formatting helpers.
pub mod shell_tool_bridge;
mod terminal;
/// Built-in tool definitions, `ToolExecutor`, registry, routing, and human views.
pub mod tool;

pub use terminal::{
    TerminalOwner, TerminalRead, TerminalRegistry, TerminalStartParams, TerminalWaitHandle,
    TerminalWaitSnapshot, display_terminal_contents,
};

pub use atomic_file::{
    atomic_create_file, atomic_replace_file, atomic_replace_file_with_check, atomic_write_file,
    canonicalize_mutation_path, verify_file_contents, with_file_mutation_locks,
};
pub use monitor::{
    MonitorError, MonitorListener, MonitorRead, MonitorRegistry, MonitorService, MonitorStart,
    MonitorStopOutcome, MonitorWaitHandle, MonitorWaitSnapshot, ProcessReadOptions,
    ShellWakeReason, default_monitor_registry,
};
pub use monitor::{ReadParams as MonitorReadParams, StartParams as MonitorStartParams};

/// Deterministic external identity reserved before a session-owned process is
/// spawned. The session manager and tool adapters both derive this value, so
/// completion callbacks can resolve the durable aggregate even when a process
/// exits before the launch tool returns.
pub fn managed_process_id(session_id: i64, call_id: i64) -> String {
    format!("proc_{session_id}_{call_id}")
}

pub fn managed_process_id_scoped(session_id: i64, call_id: i64, acp_scope: bool) -> String {
    if acp_scope {
        format!("proc_acp_{session_id}_{call_id}")
    } else {
        managed_process_id(session_id, call_id)
    }
}
pub use project_paths::{
    MAX_GENERATED_IMAGE_BYTES, ManagedGeneratedImageArtifact, ManagedGeneratedImageError,
    agena_home_dir, generated_image_artifact_path, generated_media_extension,
    managed_attachment_root, managed_session_attachment_root, managed_session_upload_digest,
    parse_base64_image_data_url, persist_generated_image_artifact,
    persist_generated_image_artifact_scoped, project_state_dir,
};
#[derive(Debug, Clone, PartialEq, Eq)]
/// Request to execute a tool.
pub struct ToolExecutionRequest {
    pub tool_name: String,
    pub input_json: String,
}
