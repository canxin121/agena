//! Session/operator backend for the `agena tool` shell bridge and standalone
//! session tool CLI endpoints.

use std::sync::Arc;

use agena_domain::{StructuredObject, ToolInvocation};
use agena_runtime_tools::shell_tool_bridge::{
    BridgeCallOutput, BridgeError, BridgePluginInfo, BridgeRequest, BridgeResponse,
    BridgeToolDetail, BridgeToolSummary, ShellToolBridgeBackend, shell_tool_bridge_can_invoke,
};
use agena_tool::tool_search::{ToolSearchDocument, search_tools};
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use super::*;

#[derive(Clone, Copy)]
enum BridgeScope {
    LiveSession { session_id: i64, call_id: i64 },
    ScopedSession { session_id: i64 },
    Operator { call_id: i64 },
}

struct SessionShellToolBridge {
    manager: SessionManager,
    scope: BridgeScope,
    executor: ToolExecutor,
}

impl SessionManager {
    pub(crate) fn live_shell_tool_bridge(
        &self,
        session_id: i64,
        call_id: i64,
        executor: ToolExecutor,
    ) -> Arc<dyn ShellToolBridgeBackend> {
        Arc::new(SessionShellToolBridge {
            manager: self.clone(),
            scope: BridgeScope::LiveSession {
                session_id,
                call_id,
            },
            executor,
        })
    }

    pub(crate) fn scoped_shell_tool_bridge(
        &self,
        session_id: i64,
        executor: ToolExecutor,
    ) -> Arc<dyn ShellToolBridgeBackend> {
        Arc::new(SessionShellToolBridge {
            manager: self.clone(),
            scope: BridgeScope::ScopedSession { session_id },
            executor,
        })
    }

    pub(crate) fn operator_shell_tool_bridge(
        &self,
        call_id: i64,
        executor: ToolExecutor,
    ) -> Arc<dyn ShellToolBridgeBackend> {
        Arc::new(SessionShellToolBridge {
            manager: self.clone(),
            scope: BridgeScope::Operator { call_id },
            executor,
        })
    }

    /// Return the live tool & plugin catalog visible to `session`.
    pub fn session_tool_catalog(
        &self,
        session: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<agena_tool_api::ToolApiCatalog, AppError>> {
        Box::pin(self.session_tool_catalog_boxed(session))
    }

    async fn session_tool_catalog_boxed(
        &self,
        session: i64,
    ) -> Result<agena_tool_api::ToolApiCatalog, AppError> {
        let key = session_id(session)?;
        let state = self.state_for_session(key).await?;
        let context = self.execution_context_value(key).await?;
        let executor = state.executor.for_session_context_async(&context).await;
        Ok(super::super::tool_api::catalog(&executor).await)
    }

    /// Execute one tool in `session`'s workspace and policy scope for CLI/API callers.
    pub fn invoke_session_cli_tool<'a>(
        &'a self,
        session: i64,
        tool_name: &'a str,
        input: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'a, Result<agena_tool::ToolExecutionSummary, AppError>>
    {
        Box::pin(self.invoke_session_cli_tool_boxed(session, tool_name, input))
    }

    async fn invoke_session_cli_tool_boxed(
        &self,
        session: i64,
        tool_name: &str,
        input: serde_json::Value,
    ) -> Result<agena_tool::ToolExecutionSummary, AppError> {
        let tool_name = tool_name.trim();
        if tool_name.is_empty() {
            return Err(tool_error(ToolError::invalid_input(
                "tool name is required",
            )));
        }
        let key = session_id(session)?;
        let state = self.state_for_session(key).await?;
        let context = self.execution_context_value(key).await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let available = executor.available_execution_tools_async().await;
        let resolved = resolve_available_tool(&available, tool_name)
            .map_err(|err| tool_error(ToolError::invalid_input(err.message)))?;
        let structured = StructuredObject::try_from(input).map_err(|err| {
            tool_error(ToolError::invalid_input(format!(
                "tool input must be a JSON object: {err}"
            )))
        })?;
        let invocation = ToolInvocation::new(resolved.canonical_name(), structured);
        let execution = self
            .execute_session_scoped_tool(session, invocation)
            .await?;
        Ok(execution.summary())
    }
}

impl ShellToolBridgeBackend for SessionShellToolBridge {
    fn handle<'a>(
        &'a self,
        request: BridgeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, BridgeResponse> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return BridgeResponse::Error(BridgeError::failed(
                    "tool_bridge.cancelled",
                    "The parent shell command was cancelled.",
                ));
            }
            match request {
                BridgeRequest::Plugins => self.handle_plugins().await,
                BridgeRequest::List {
                    plugin,
                    search,
                    limit,
                } => self.handle_list(plugin, search, limit).await,
                BridgeRequest::Help { tools } => self.handle_help(tools).await,
                BridgeRequest::Call { tool, input } => self.handle_call(tool, input).await,
            }
        })
    }
}

impl SessionShellToolBridge {
    async fn callable_tools(&self) -> Vec<(agena_runtime_tools::tool::ExecutionTool, String)> {
        let available = self.executor.available_execution_tools_async().await;
        let names = agena_runtime_tools::tool::execution_tool_names(&available);
        let mut items: Vec<_> = available
            .into_iter()
            .zip(names)
            .filter(|(tool, _)| shell_tool_bridge_can_invoke(tool))
            .collect();
        items.sort_by(|left, right| left.1.cmp(&right.1));
        items
    }

    async fn handle_plugins(&self) -> BridgeResponse {
        let items = self.callable_tools().await;
        let mut plugins = self
            .executor
            .plugin_manager()
            .plugins()
            .iter()
            .filter(|plugin| self.executor.plugin_is_enabled(&plugin.key()))
            .filter_map(|plugin| {
                let id = plugin.key().to_string();
                let tool_count = items
                    .iter()
                    .filter(|(tool, _)| tool.plugin_full_name() == id)
                    .count();
                (tool_count > 0).then(|| BridgePluginInfo {
                    id,
                    version: plugin.manifest.version.clone(),
                    summary: plugin.manifest.summary.clone().unwrap_or_default(),
                    help: plugin.manifest.help.clone().unwrap_or_default(),
                    tool_count,
                    tags: plugin
                        .manifest
                        .tags
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                })
            })
            .collect::<Vec<_>>();
        plugins.sort_by(|left, right| left.id.cmp(&right.id));
        BridgeResponse::Plugins { plugins }
    }

    async fn handle_list(
        &self,
        plugin_filter: Option<String>,
        search: Option<String>,
        limit: Option<usize>,
    ) -> BridgeResponse {
        let mut items = self.callable_tools().await;
        if let Some(plugin) = plugin_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            items.retain(|(tool, _)| {
                let full = tool.plugin_full_name();
                full == plugin || full.strip_prefix("agena.") == Some(plugin)
            });
        }

        if let Some(query) = search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let docs: Vec<_> = items
                .iter()
                .map(|(tool, name)| {
                    ToolSearchDocument::new(
                        name.clone(),
                        tool.summary_text().unwrap_or_default().to_owned(),
                        tool.effective_tags()
                            .iter()
                            .map(ToString::to_string)
                            .collect(),
                        Some(tool.plugin_full_name()),
                    )
                })
                .collect();
            let max_hits = limit.unwrap_or(20);
            let ranked = search_tools(&docs, query, max_hits + 1);
            let truncated = ranked.len() > max_hits;
            let mut by_name: std::collections::HashMap<_, _> = items
                .into_iter()
                .map(|(tool, name)| (name.clone(), (tool, name)))
                .collect();
            let tools = ranked
                .into_iter()
                .take(max_hits)
                .filter_map(|hit| by_name.remove(&hit.name))
                .map(|(tool, name)| to_summary(&tool, name))
                .collect();
            return BridgeResponse::Tools { tools, truncated };
        }

        let total = items.len();
        let truncated = limit.is_some_and(|max| total > max);
        if let Some(max) = limit {
            items.truncate(max);
        }
        let tools = items
            .into_iter()
            .map(|(tool, name)| to_summary(&tool, name))
            .collect();
        BridgeResponse::Tools { tools, truncated }
    }

    async fn handle_help(&self, requested: Vec<String>) -> BridgeResponse {
        if requested.is_empty() {
            return BridgeResponse::Error(BridgeError::invalid_input(
                "tool_bridge.invalid_help",
                "Specify at least one tool name.",
            ));
        }
        let available = self.executor.available_execution_tools_async().await;
        let names = agena_runtime_tools::tool::execution_tool_names(&available);
        let mut details = Vec::with_capacity(requested.len());
        for query in requested {
            let resolved = match resolve_available_tool_with_names(&available, &names, &query) {
                Ok(found) => found,
                Err(error) => return BridgeResponse::Error(error),
            };
            if !shell_tool_bridge_can_invoke(resolved.0) {
                return BridgeResponse::Error(BridgeError::unsupported(
                    "tool_bridge.unsupported_tool",
                    format!(
                        "Tool `{}` cannot be invoked from `agena tool` inside a shell command; call it directly.",
                        resolved.1
                    ),
                ));
            }
            let tool = resolved.0;
            let help = [
                tool.before_help_text(),
                tool.help_text(),
                tool.after_help_text(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n\n");
            details.push(BridgeToolDetail {
                name: resolved.1,
                canonical_name: tool.canonical_name(),
                plugin_id: tool.plugin_full_name(),
                summary: tool.summary_text().unwrap_or_default().to_owned(),
                help,
                tags: tool
                    .effective_tags()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                input_schema: tool.input_schema(),
                output_schema: {
                    let schema = tool.output_schema();
                    (!schema.is_null()).then_some(schema)
                },
            });
        }
        BridgeResponse::Help { tools: details }
    }

    async fn handle_call(&self, tool_name: String, input: serde_json::Value) -> BridgeResponse {
        let tool_name = tool_name.trim();
        if tool_name.is_empty() {
            return BridgeResponse::Error(BridgeError::invalid_input(
                "tool_bridge.invalid_call",
                "Tool name must not be empty.",
            ));
        }
        let available = self.executor.available_execution_tools_async().await;
        let names = agena_runtime_tools::tool::execution_tool_names(&available);
        let (resolved, advertised_name) =
            match resolve_available_tool_with_names(&available, &names, tool_name) {
                Ok(found) => found,
                Err(error) => return BridgeResponse::Error(error),
            };
        if !shell_tool_bridge_can_invoke(resolved) {
            return BridgeResponse::Error(BridgeError::unsupported(
                "tool_bridge.unsupported_tool",
                format!(
                    "Tool `{advertised_name}` cannot be invoked from `agena tool` inside a shell command; call it directly."
                ),
            ));
        }
        let structured = match StructuredObject::try_from(input) {
            Ok(object) => object,
            Err(error) => {
                return BridgeResponse::Error(BridgeError::invalid_input(
                    "tool_bridge.invalid_input",
                    format!("Tool input must be a JSON object: {error}"),
                ));
            }
        };
        let invocation = ToolInvocation::new(resolved.canonical_name(), structured);
        let result = match self.scope {
            BridgeScope::LiveSession {
                session_id,
                call_id,
            } => {
                self.manager
                    .execute_host_invoked_tool(session_id, call_id, invocation)
                    .await
            }
            BridgeScope::ScopedSession { session_id } => {
                self.manager
                    .execute_session_scoped_tool(session_id, invocation)
                    .await
            }
            BridgeScope::Operator { call_id } => self
                .manager
                .execute_operator_invocation(call_id, &invocation)
                .await
                .map_err(tool_error),
        };
        match result {
            Ok(execution) => {
                let truncated = execution.output.truncated;
                let attachments = execution.view.attachments.clone();
                let summary = execution.summary();
                BridgeResponse::CallResult(BridgeCallOutput {
                    payload: summary.payload,
                    text: summary.output_text,
                    truncated,
                    attachment_count: attachments.len(),
                    attachments,
                })
            }
            Err(error) => BridgeResponse::Error(app_error_to_bridge_error(error)),
        }
    }
}

fn to_summary(tool: &agena_runtime_tools::tool::ExecutionTool, name: String) -> BridgeToolSummary {
    BridgeToolSummary {
        name,
        canonical_name: tool.canonical_name(),
        plugin_id: tool.plugin_full_name(),
        summary: tool.summary_text().unwrap_or_default().to_owned(),
        tags: tool
            .effective_tags()
            .iter()
            .map(ToString::to_string)
            .collect(),
    }
}

fn resolve_available_tool<'a>(
    available: &'a [agena_runtime_tools::tool::ExecutionTool],
    query: &str,
) -> Result<&'a agena_runtime_tools::tool::ExecutionTool, BridgeError> {
    let names = agena_runtime_tools::tool::execution_tool_names(available);
    resolve_available_tool_with_names(available, &names, query).map(|(tool, _)| tool)
}

fn resolve_available_tool_with_names<'a>(
    available: &'a [agena_runtime_tools::tool::ExecutionTool],
    names: &[String],
    query: &str,
) -> Result<(&'a agena_runtime_tools::tool::ExecutionTool, String), BridgeError> {
    let trimmed = query.trim();
    if let Some((tool, name)) = available
        .iter()
        .zip(names)
        .find(|(tool, name)| name.as_str() == trimmed || tool.canonical_name() == trimmed)
    {
        return Ok((tool, name.clone()));
    }
    let mut matches: Vec<_> = available
        .iter()
        .zip(names)
        .filter(|(tool, _)| agena_runtime_tools::tool::registered_tool_matches_name(tool, trimmed))
        .collect();
    matches.sort_by_key(|(tool, _)| tool.canonical_name());
    match matches.as_slice() {
        [] => Err(BridgeError::invalid_input(
            "tool.not_found",
            format!("Tool `{trimmed}` is not available in this session."),
        )),
        [(tool, name)] => Ok((tool, (*name).clone())),
        _ => {
            let choices = matches
                .iter()
                .map(|(tool, _)| format!("`{}`", tool.canonical_name()))
                .collect::<Vec<_>>()
                .join(", ");
            Err(BridgeError::invalid_input(
                "tool.ambiguous",
                format!("Tool `{trimmed}` is ambiguous; use one of {choices}."),
            ))
        }
    }
}

fn app_error_to_bridge_error(error: AppError) -> BridgeError {
    match error {
        AppError::PolicyDenied(denial) => {
            BridgeError::denied("permission.policy_denied", denial.reason)
        }
        AppError::UserDeclined(decline) => BridgeError::denied(
            "permission.user_declined",
            decline
                .reason
                .unwrap_or_else(|| "Permission request was declined by the user.".to_owned()),
        ),
        AppError::CapabilityUnavailable(unavailable) => {
            BridgeError::unsupported("tool.capability_unavailable", unavailable.reason)
        }
        AppError::ToolUnavailable(unavailable) => {
            BridgeError::invalid_input("tool.unavailable", unavailable.reason)
        }
        AppError::Cancelled => {
            BridgeError::failed("tool.cancelled", "The tool invocation was cancelled.")
        }
        AppError::Tool(tool_err) => {
            let plugin_err = (*tool_err).into_plugin_error();
            let code = plugin_err.failure.code.as_str().to_owned();
            let message = if plugin_err.failure.user.fallback.trim().is_empty() {
                plugin_err.to_string()
            } else {
                plugin_err.failure.user.fallback.clone()
            };
            match plugin_err.kind {
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
                | agena_plugin_host::sdk::PluginErrorKind::UserDeclined => {
                    BridgeError::denied(code, message)
                }
                agena_plugin_host::sdk::PluginErrorKind::CapabilityUnavailable => {
                    BridgeError::unsupported(code, message)
                }
                agena_plugin_host::sdk::PluginErrorKind::InvalidParams
                | agena_plugin_host::sdk::PluginErrorKind::ToolUnavailable => {
                    BridgeError::invalid_input(code, message)
                }
                _ => BridgeError::failed(code, message),
            }
        }
        other => BridgeError::failed("tool_bridge.execution_failed", other.to_string()),
    }
}
