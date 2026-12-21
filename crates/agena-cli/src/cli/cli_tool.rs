//! Standalone `agena tool` CLI implementation talking to the long-lived server.
//!
//! When invoked inside a `shell.exec` command with `AGENA_TOOL_SOCKET` and
//! `AGENA_TOOL_TOKEN` set, `apps/agena/src/main.rs` intercepts `agena tool`
//! earlier through `agena_runtime_tools::shell_tool_bridge::try_run_cli` so it
//! works inside MXC sandboxes without touching configuration or storage.
//!
//! This module handles direct terminal invocations (with optional `--session`
//! or `--workspace`) using the exact same flags and output formatters.

use std::collections::{BTreeMap, HashMap};

use agena_application::dto::OperatorToolResource;
use agena_runtime_tools::shell_tool_bridge::{
    BridgeCallOutput, BridgePluginInfo, BridgeToolDetail, BridgeToolSummary, CallParseResult,
    ResolvedCall, parse_call_invocation, print_call_output, print_call_usage, print_plugins,
    print_tool_help, print_tools,
};
use agena_tool::tool_search::{ToolSearchDocument, search_tools};
use agena_tool_api::ToolApiCatalog;

use super::{
    AgenaCli, AppError, ToolCommand, ToolHelpArgs, ToolListArgs, ToolPluginsArgs, ToolSubcommand,
    cli_server,
};
use cli_server::ServerSessionClient;

struct LoadedCatalog {
    plugins: Vec<BridgePluginInfo>,
    tools: Vec<BridgeToolDetail>,
}

impl LoadedCatalog {
    fn from_session_catalog(catalog: ToolApiCatalog) -> Self {
        let mut plugins: Vec<BridgePluginInfo> = catalog
            .plugins
            .into_iter()
            .filter(|plugin| plugin.tool_count > 0)
            .map(|plugin| BridgePluginInfo {
                id: plugin.id,
                version: plugin.version,
                summary: plugin.summary,
                help: plugin.help,
                tool_count: plugin.tool_count,
                tags: plugin.tags,
            })
            .collect();
        plugins.sort_by(|left, right| left.id.cmp(&right.id));

        let mut tools: Vec<BridgeToolDetail> = catalog
            .tools
            .into_iter()
            .map(|tool| BridgeToolDetail {
                name: tool.name,
                canonical_name: tool.canonical_name,
                plugin_id: tool.plugin_id,
                summary: tool.summary,
                help: tool.help,
                tags: tool.tags,
                input_schema: tool.input_schema,
                output_schema: (!tool.output_schema.is_null()).then_some(tool.output_schema),
            })
            .collect();
        tools.sort_by(|left, right| left.name.cmp(&right.name));

        Self { plugins, tools }
    }

    fn from_operator_tools(
        raw_tools: Vec<OperatorToolResource>,
        plugin_statuses: Vec<agena_api::resource::PluginListItem>,
    ) -> Self {
        let mut tools: Vec<BridgeToolDetail> = raw_tools
            .into_iter()
            .map(|tool| {
                let canonical = tool
                    .canonical_name
                    .clone()
                    .unwrap_or_else(|| tool.name.clone());
                let help = [tool.before_help, tool.help, tool.after_help]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("\n\n");
                BridgeToolDetail {
                    name: tool.name,
                    canonical_name: canonical,
                    plugin_id: tool.plugin_id,
                    summary: tool.summary.unwrap_or_default(),
                    help,
                    tags: tool.tags,
                    input_schema: tool.input_schema,
                    output_schema: tool.output_schema,
                }
            })
            .collect();
        tools.sort_by(|left, right| left.name.cmp(&right.name));

        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for tool in &tools {
            *counts.entry(tool.plugin_id.clone()).or_default() += 1;
        }
        let status_by_id: HashMap<String, agena_api::resource::PluginListItem> = plugin_statuses
            .into_iter()
            .map(|item| (item.status.plugin_id.to_string(), item))
            .collect();
        let plugins: Vec<BridgePluginInfo> = counts
            .into_iter()
            .map(|(id, tool_count)| {
                let status = status_by_id.get(&id);
                BridgePluginInfo {
                    version: status.and_then(|s| s.version.clone()).unwrap_or_default(),
                    summary: status.and_then(|s| s.summary.clone()).unwrap_or_default(),
                    help: status.and_then(|s| s.help.clone()).unwrap_or_default(),
                    tags: status
                        .map(|s| s.tags.iter().map(ToString::to_string).collect())
                        .unwrap_or_default(),
                    id,
                    tool_count,
                }
            })
            .collect();

        Self { plugins, tools }
    }

    fn resolve_tool(&self, query: &str) -> Result<&BridgeToolDetail, AppError> {
        let trimmed = query.trim();
        if let Some(exact) = self
            .tools
            .iter()
            .find(|tool| tool.name == trimmed || tool.canonical_name == trimmed)
        {
            return Ok(exact);
        }
        let suffix = format!(".{trimmed}");
        let matches: Vec<_> = self
            .tools
            .iter()
            .filter(|tool| tool.canonical_name.ends_with(&suffix))
            .collect();
        match matches.as_slice() {
            [] => Err(AppError::Config(format!(
                "tool `{trimmed}` is not available"
            ))),
            [only] => Ok(only),
            _ => {
                let names = matches
                    .iter()
                    .map(|tool| format!("`{}`", tool.canonical_name))
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(AppError::Config(format!(
                    "tool `{trimmed}` is ambiguous; use one of {names}"
                )))
            }
        }
    }
}

impl AgenaCli {
    pub(super) async fn run_tool(self, command: ToolCommand) -> Result<(), AppError> {
        let session_id = command.session;
        let workspace = command.workspace;
        match command.command {
            ToolSubcommand::Plugins(args) => {
                self.run_tool_plugins(session_id, workspace.as_deref(), args)
                    .await
            }
            ToolSubcommand::List(args) => {
                self.run_tool_list(session_id, workspace.as_deref(), args)
                    .await
            }
            ToolSubcommand::Help(args) => {
                self.run_tool_help(session_id, workspace.as_deref(), args)
                    .await
            }
            ToolSubcommand::Call(args) => {
                self.run_tool_call(session_id, workspace.as_deref(), &args.args)
                    .await
            }
            ToolSubcommand::Direct(args) => {
                self.run_tool_call(session_id, workspace.as_deref(), &args)
                    .await
            }
        }
    }

    async fn load_server_tool_catalog(
        &self,
        session_id: Option<i64>,
        workspace: Option<&std::path::Path>,
    ) -> Result<LoadedCatalog, AppError> {
        if let Some(session_id) = session_id {
            let client = cli_server::connect_server_client(self).await?;
            let raw = client.session_tools(session_id).await.map_err(|error| {
                cli_server::client_error("failed to load session tool catalog", error)
            })?;
            let catalog: ToolApiCatalog = serde_json::from_value(raw)?;
            return Ok(LoadedCatalog::from_session_catalog(catalog));
        }

        let session = ServerSessionClient::connect(self, workspace).await?;
        let raw_tools = session
            .client
            .operator_tools()
            .await
            .map_err(|error| cli_server::client_error("failed to list server tools", error))?;
        let tools: Vec<OperatorToolResource> = serde_json::from_value(raw_tools)?;
        let plugins = session
            .client
            .plugin_statuses()
            .await
            .map(|response| response.items)
            .unwrap_or_default();
        Ok(LoadedCatalog::from_operator_tools(tools, plugins))
    }

    async fn run_tool_plugins(
        &self,
        session_id: Option<i64>,
        workspace: Option<&std::path::Path>,
        args: ToolPluginsArgs,
    ) -> Result<(), AppError> {
        let catalog = self.load_server_tool_catalog(session_id, workspace).await?;
        print_plugins(&catalog.plugins, args.json);
        Ok(())
    }

    async fn run_tool_list(
        &self,
        session_id: Option<i64>,
        workspace: Option<&std::path::Path>,
        args: ToolListArgs,
    ) -> Result<(), AppError> {
        let catalog = self.load_server_tool_catalog(session_id, workspace).await?;
        let plugin_filter = args.plugin.or(args.plugin_positional);
        let mut items = catalog.tools;
        if let Some(plugin) = plugin_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            items.retain(|tool| {
                tool.plugin_id == plugin || tool.plugin_id.strip_prefix("agena.") == Some(plugin)
            });
        }

        if let Some(query) = args
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let docs: Vec<_> = items
                .iter()
                .map(|tool| {
                    ToolSearchDocument::new(
                        tool.name.clone(),
                        tool.summary.clone(),
                        tool.tags.clone(),
                        Some(tool.plugin_id.clone()),
                    )
                })
                .collect();
            let max_hits = args.limit.unwrap_or(20);
            let ranked = search_tools(&docs, query, max_hits + 1);
            let truncated = ranked.len() > max_hits;
            let mut by_name: HashMap<String, BridgeToolDetail> = items
                .into_iter()
                .map(|tool| (tool.name.clone(), tool))
                .collect();
            let summaries: Vec<BridgeToolSummary> = ranked
                .into_iter()
                .take(max_hits)
                .filter_map(|hit| by_name.remove(&hit.name))
                .map(detail_to_summary)
                .collect();
            print_tools(&summaries, truncated, args.json);
            return Ok(());
        }

        let total = items.len();
        let truncated = args.limit.is_some_and(|max| total > max);
        if let Some(max) = args.limit {
            items.truncate(max);
        }
        let summaries: Vec<BridgeToolSummary> = items.into_iter().map(detail_to_summary).collect();
        print_tools(&summaries, truncated, args.json);
        Ok(())
    }

    async fn run_tool_help(
        &self,
        session_id: Option<i64>,
        workspace: Option<&std::path::Path>,
        args: ToolHelpArgs,
    ) -> Result<(), AppError> {
        let catalog = self.load_server_tool_catalog(session_id, workspace).await?;
        let mut details = Vec::with_capacity(args.tools.len());
        for query in &args.tools {
            details.push(catalog.resolve_tool(query)?.clone());
        }
        print_tool_help(&details, args.json);
        Ok(())
    }

    async fn run_tool_call(
        &self,
        session_id: Option<i64>,
        workspace: Option<&std::path::Path>,
        tokens: &[String],
    ) -> Result<(), AppError> {
        let parsed = match parse_call_invocation(tokens).map_err(AppError::Config)? {
            CallParseResult::Help => {
                print_call_usage();
                return Ok(());
            }
            CallParseResult::Invocation(inv) => inv,
        };

        let raw_summary = if let Some(session_id) = session_id {
            let client = cli_server::connect_server_client(self).await?;
            let resolved = if parsed.needs_tool_schema() {
                let raw = client.session_tools(session_id).await.map_err(|error| {
                    cli_server::client_error("failed to load session tool catalog", error)
                })?;
                let catalog: ToolApiCatalog = serde_json::from_value(raw)?;
                let loaded = LoadedCatalog::from_session_catalog(catalog);
                let detail = loaded.resolve_tool(&parsed.tool)?;
                match parsed
                    .resolve_with_schema(detail)
                    .map_err(AppError::Config)?
                {
                    ResolvedCall::ShowToolHelp => {
                        print_tool_help(std::slice::from_ref(detail), false);
                        return Ok(());
                    }
                    other => other,
                }
            } else {
                parsed.resolve_without_schema().map_err(AppError::Config)?
            };
            let ResolvedCall::Invoke { input, format } = resolved else {
                return Ok(());
            };
            let raw_summary = client
                .invoke_session_tool(session_id, &parsed.tool, Some(input))
                .await
                .map_err(|error| cli_server::client_error("tool invocation failed", error))?;
            (raw_summary, format)
        } else {
            let session = ServerSessionClient::connect(self, workspace).await?;
            let raw_tools =
                session.client.operator_tools().await.map_err(|error| {
                    cli_server::client_error("failed to list server tools", error)
                })?;
            let tools: Vec<OperatorToolResource> = serde_json::from_value(raw_tools)?;
            let catalog = LoadedCatalog::from_operator_tools(tools, Vec::new());
            let detail = catalog.resolve_tool(&parsed.tool)?;
            let resolved = if parsed.needs_tool_schema() {
                match parsed
                    .resolve_with_schema(detail)
                    .map_err(AppError::Config)?
                {
                    ResolvedCall::ShowToolHelp => {
                        print_tool_help(std::slice::from_ref(detail), false);
                        return Ok(());
                    }
                    other => other,
                }
            } else {
                parsed.resolve_without_schema().map_err(AppError::Config)?
            };
            let ResolvedCall::Invoke { input, format } = resolved else {
                return Ok(());
            };
            let raw_summary = session
                .client
                .invoke_operator_tool(session.workspace_id, &detail.canonical_name, Some(input))
                .await
                .map_err(|error| cli_server::client_error("tool invocation failed", error))?;
            (raw_summary, format)
        };

        let (raw_summary, format) = raw_summary;
        let summary: agena_tool::ToolExecutionSummary = serde_json::from_value(raw_summary)?;
        let output = BridgeCallOutput {
            payload: summary.payload,
            text: summary.output_text,
            truncated: false,
            attachment_count: summary.attachments.len(),
            attachments: Vec::new(),
        };
        print_call_output(&output, format);
        Ok(())
    }
}

fn detail_to_summary(tool: BridgeToolDetail) -> BridgeToolSummary {
    BridgeToolSummary {
        name: tool.name,
        canonical_name: tool.canonical_name,
        plugin_id: tool.plugin_id,
        summary: tool.summary,
        tags: tool.tags,
    }
}
