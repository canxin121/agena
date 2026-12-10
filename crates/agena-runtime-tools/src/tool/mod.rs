//! Builtin tool execution contracts and executors.

mod input_repair;
pub(crate) mod apply_patch;
/// Interactive user-question tool validation and answer/timeout execution builders.
pub mod ask_user;
pub(crate) mod bash;
pub(crate) mod cron;
/// JSON schema construction and metadata enrichment helpers for tool inputs.
pub mod definition;
mod discovery;
mod executor;
pub(crate) mod file_attachment;
pub(crate) mod glob;
pub(crate) mod grep;
/// Structured human-facing presentation builders for tool execution results.
pub mod human_view;
pub(crate) mod lsp;
pub(crate) mod orchestrator;
mod output_helpers;
mod output_streams;
/// Strongly typed input and output payload enums for built-in tools.
pub mod payload;
mod post_edit;
pub(crate) mod powershell;
pub(crate) mod read;
mod read_media;
/// Tool execution result wrappers combining structured payloads with human views.
pub mod result;
/// Direct built-in tool invocation routing and plugin-SDK output conversion.
pub mod router;
pub(crate) mod shell;
pub(crate) mod shell_tool;
pub(crate) mod shell_tools;
mod terminal_tool;
/// Tool registry, `ToolExecutor`, name resolution, and `ToolError` definitions.
pub mod tool_registry;
pub(crate) mod tool_search;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;

use crate::authorization::ExecutionPrincipal;
use crate::part::AskUserToolInput;
use agena_domain::AccessKind;
use agena_domain::FilesystemEffects;
use agena_domain::NetworkTarget;
use agena_domain::PermissionDecision;
use agena_domain::StructuredObject;
use agena_domain::ToolInvocation;
use agena_domain::ToolOutput;
use agena_plugin_host::{
    PluginHost, ToolAfterInput as PluginToolAfterInput, ToolBeforeInput as PluginToolBeforeInput,
    ToolDefinitionInput as PluginToolDefinitionInput, ToolFailureInput as PluginToolFailureInput,
    ToolInvokeInput as PluginToolInvokeInput,
    registry::RegisteredTool,
    sdk::{ShellEnvInput as PluginShellEnvInput, ToolStreamingMode as SdkToolStreamingMode},
};
use agena_tool::{PreparedToolInvocation, ShellError, ShellRequest, ToolPermissionCheck};

// Model-facing tool results are bounded in one place, at the session layer
// that builds a request's runs (`agena-runtime-session`'s
// `bound_model_tool_outputs`). A tool never declares its own output budget.
use self::output_helpers::*;
pub use self::tool_registry::*;

pub use crate::{MonitorError, MonitorRead, MonitorReadParams, MonitorService, MonitorStartParams};
pub use cron::CronListToolInput;
pub use output_helpers::{bounded_model_output_preview, line_count, model_output_exceeds_boundary};
pub use output_streams::ToolOutputStreams;
pub use payload::{ToolPayloadInput, ToolPayloadOutput};
pub use post_edit::POST_EDIT_VALIDATION;
pub use result::{ToolExecutionView, ToolInvocationExecution, ToolPayloadExecution};
pub use shell_tools::PreparedShellCommand;
pub use tool_registry::{ExecutionPermissionInspector, ExecutionTool, ToolError, ToolExecutor};
