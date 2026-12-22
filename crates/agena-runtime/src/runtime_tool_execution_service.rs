//! Runtime boundary for tools invoked outside a session lifecycle.
//!
//! MCP server calls have no Agena session ID, so they cannot use the
//! session-authorized tool port. Concrete executor selection (the active
//! session executor or a bootstrap fallback) remains inside the runtime
//! composition adapter.

use std::path::PathBuf;

use agena_domain::{McpExposure, RawOutput, ToolInvocation, ViewBlock};
use agena_runtime_tools::tool::human_view::BuiltinHumanRenderer;
use agena_tool::ToolHumanRenderer;
use async_trait::async_trait;

/// Ephemeral human projection of a raw tool result. This value is produced on
/// demand and must never be written back to a session part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeToolHumanPresentation {
    pub title: String,
    pub summary: String,
    pub blocks: Vec<ViewBlock>,
}

/// Ephemeral model and human projections of the one durable raw result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeToolResultProjection {
    pub model: String,
    pub human: RuntimeToolHumanPresentation,
}

#[derive(Debug, Clone)]
/// Descriptor of a runtime tool.
pub struct RuntimeToolDescriptor {
    pub name: String,
    pub canonical_name: String,
    pub summary: Option<String>,
    pub before_help: Option<String>,
    pub help: Option<String>,
    pub after_help: Option<String>,
    pub tags: Vec<String>,
    pub input_schema: serde_json::Value,
    pub output_schema: Option<serde_json::Value>,
    /// Whether this tool is marked as interactive by either its declared
    /// tags or its discovery metadata. Non-interactive hosts, such as MCP
    /// clients, must not expose it.
    pub interactive: bool,
    /// True only when the tool's declared tags qualify it for Agena's
    /// read-only fast path (no shell, writes, mutation, or network access).
    pub read_only: bool,
    /// The tool may mutate state, write paths, or execute arbitrary shell
    /// commands. This is exposed to MCP clients as a safety hint and is also
    /// used by the MCP server's default-deny exposure policy.
    pub destructive: bool,
    /// The tool can reach network targets outside the local workspace.
    pub open_world: bool,
    /// Agent communication tools require a session and are unsuitable for the stateless
    /// ChatGPT connector surface.
    pub agent: bool,
    /// Stable full plugin id (for example, `agena.fs`).
    pub plugin_id: String,
    /// Effective stateless MCP server exposure declared by this tool or its
    /// owning plugin manifest.
    pub mcp_exposure: McpExposure,
}

/// Classification of errors returned by `RuntimeToolExecutionService`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeToolExecutionErrorKind {
    InvalidInput,
    NotFound,
    Denied,
    Unsupported,
    Failed,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("runtime tool execution failed: {message}")]
/// Error executing a runtime tool.
pub struct RuntimeToolExecutionError {
    message: String,
    kind: RuntimeToolExecutionErrorKind,
}

impl RuntimeToolExecutionError {
    /// Creates a generic `Failed` tool execution error with the given message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: RuntimeToolExecutionErrorKind::Failed,
        }
    }

    /// Creates a tool execution error with an explicit error kind and message.
    pub fn with_kind(kind: RuntimeToolExecutionErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
        }
    }

    /// Returns the structured error kind for this tool execution failure.
    pub fn kind(&self) -> RuntimeToolExecutionErrorKind {
        self.kind
    }

    /// Returns the human-readable error message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Creates a `Failed` tool execution error from an error's formatted source chain.
    pub fn from_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::new(agena_failure::diagnostic::format_error_chain(error))
    }
}

#[async_trait]
/// Service executing tools in the runtime.
pub trait RuntimeToolExecutionService: Send + Sync {
    async fn available_runtime_tools(&self) -> Vec<RuntimeToolDescriptor>;

    async fn execute_runtime_tool(
        &self,
        invocation: &ToolInvocation,
        call_id: i64,
    ) -> Result<crate::SessionToolExecutionOutcome, RuntimeToolExecutionError>;

    /// Select the host sandbox mode for a session-free call. Adapters without
    /// direct execution support must report that limitation explicitly.
    async fn execute_runtime_tool_with_sandbox(
        &self,
        invocation: &ToolInvocation,
        call_id: i64,
        sandbox_enabled: bool,
    ) -> Result<crate::SessionToolExecutionOutcome, RuntimeToolExecutionError> {
        if !sandbox_enabled {
            return Err(RuntimeToolExecutionError::new(
                "direct tool execution is unavailable",
            ));
        }
        self.execute_runtime_tool(invocation, call_id).await
    }

    /// Execute a session-free tool without sandbox isolation, resource guards,
    /// or permission policy/rule checks (used by the MCP server).
    async fn execute_runtime_tool_unrestricted(
        &self,
        _invocation: &ToolInvocation,
        _call_id: i64,
    ) -> Result<crate::SessionToolExecutionOutcome, RuntimeToolExecutionError> {
        Err(RuntimeToolExecutionError::new(
            "unrestricted tool execution is unavailable",
        ))
    }

    /// Execute a session-free tool with an explicit operator execution policy
    /// (such as the MCP server's dedicated permission configuration).
    async fn execute_runtime_tool_with_policy(
        &self,
        _invocation: &ToolInvocation,
        _call_id: i64,
        _policy: crate::session::OperatorExecutionPolicy,
    ) -> Result<crate::SessionToolExecutionOutcome, RuntimeToolExecutionError> {
        Err(RuntimeToolExecutionError::new(
            "policy-scoped operator tool execution is unavailable",
        ))
    }

    /// Execute a session-free tool with an explicit operator execution policy
    /// and preserve raw media attachments alongside the summary outcome.
    async fn execute_runtime_tool_with_policy_and_attachments(
        &self,
        invocation: &ToolInvocation,
        call_id: i64,
        policy: crate::session::OperatorExecutionPolicy,
    ) -> Result<crate::OperatorToolExecutionOutcome, RuntimeToolExecutionError> {
        let outcome = self
            .execute_runtime_tool_with_policy(invocation, call_id, policy)
            .await?;
        Ok(crate::OperatorToolExecutionOutcome {
            outcome,
            attachments: Vec::new(),
        })
    }

    /// Return the live plugin and tool catalog visible to `session_id`.
    async fn session_tool_catalog(
        &self,
        _session_id: i64,
    ) -> Result<serde_json::Value, RuntimeToolExecutionError> {
        Err(RuntimeToolExecutionError::with_kind(
            RuntimeToolExecutionErrorKind::Unsupported,
            "session tool catalog is unavailable",
        ))
    }

    /// Execute one tool in `session_id`'s workspace and permission scope.
    async fn invoke_session_cli_tool(
        &self,
        _session_id: i64,
        _tool: &str,
        _input: serde_json::Value,
    ) -> Result<agena_tool::ToolExecutionSummary, RuntimeToolExecutionError> {
        Err(RuntimeToolExecutionError::with_kind(
            RuntimeToolExecutionErrorKind::Unsupported,
            "session CLI tool execution is unavailable",
        ))
    }

    /// Render one invocation/result pair at the read boundary. Concrete
    /// runtimes delegate to the owning plugin/tool first. The default uses
    /// the same built-in renderer as the concrete executor, so lightweight
    /// runtime adapters do not regress to an opaque JSON card.
    async fn render_tool_result(
        &self,
        invocation: &ToolInvocation,
        output: &RawOutput,
    ) -> RuntimeToolResultProjection {
        let model = match output.payload.as_ref() {
            Some(payload)
                if payload.is_string()
                    || (payload.as_object().is_some_and(|object| object.len() == 1)
                        && payload
                            .get("text")
                            .is_some_and(serde_json::Value::is_string)) =>
            {
                output.text_content().to_owned()
            }
            Some(payload) => match serde_json::to_string(payload) {
                Ok(payload) => payload,
                Err(error) => {
                    tracing::error!(
                        tool = %invocation.name,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "serialize the default runtime tool result payload for model projection",
                            &error,
                        ),
                        "default runtime tool result projection fell back to its text representation"
                    );
                    if output.text_content().is_empty() {
                        "[tool result payload could not be serialized]".to_owned()
                    } else {
                        output.text_content().to_owned()
                    }
                }
            },
            None => output.text_content().to_owned(),
        };
        let mut renderer = BuiltinHumanRenderer::new(invocation.name.as_str());
        if let Some(command) = invocation
            .input
            .get("command")
            .and_then(|value| value.as_text())
            .filter(|command| !command.trim().is_empty())
        {
            renderer = renderer.with_command(command);
        }
        if let Some(cwd) = invocation
            .input
            .get("workdir")
            .or_else(|| invocation.input.get("cwd"))
            .and_then(|value| value.as_text())
            .filter(|cwd| !cwd.trim().is_empty())
        {
            renderer = renderer.with_cwd(cwd);
        }
        let context = agena_tool::RenderContext {
            workspace_root: PathBuf::new(),
            command: None,
        };
        let blocks = renderer
            .render_human(&context, output)
            .unwrap_or_else(|_| Vec::new());
        RuntimeToolResultProjection {
            human: RuntimeToolHumanPresentation {
                title: agena_tool::completed_tool_title(invocation, output),
                summary: BuiltinHumanRenderer::human_summary_for_tool(
                    invocation.name.as_str(),
                    output,
                ),
                blocks,
            },
            model,
        }
    }
}
