//! Thin one-shot session commands backed by the long-lived server.
//!
//! Server operations use the public API/client contracts; request construction
//! reuses neutral configuration validation. This module never opens the session
//! database, creates an Application, or starts a scheduler/plugin host.

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use super::{
    AgenaCli, AppError, ApplyArgs, ApplyOutput, AuthCommand, AuthListArgs, AuthListOutput,
    AuthSubcommand, AuthSummary, CallToolParams, CallToolResult, CommitArgs, CommitOutput,
    ConfigCommand, ConfigResolveArgs, ConfigSubcommand, ContinueArgs, CostArgs, CostOutput,
    DebugCommand, DebugRunOutput, DebugSessionArgs, DebugSessionOutput, DebugSubcommand,
    DiagnosticsArgs, DiagnosticsConfigOutput, DiagnosticsEnvironmentOutput, DiagnosticsOutput,
    ExecArgs, ExecOutput, ForkArgs, GitArgs, GitOutput, LoginArgs, LogoutArgs, McpAddArgs,
    McpConfigLayerArg, McpHttpAuthArg, McpPluginToggleArgs, McpReconnectArgs, McpRemoveArgs,
    McpServerArgs, McpServerBackend, McpServerError, McpStatusArgs, MemoryCommand, MemoryListArgs,
    MemoryListOutput, MemorySubcommand, MemorySummaryOutput, OutputFormat, PermissionModeArg,
    PermissionReplyKindArg, PermissionScopeArg, PermissionsArgs, PermissionsListArgs,
    PermissionsOutput, PermissionsSubcommand, PermissionsWriteArgs, PluginArchitectureArgs,
    PluginInspectArgs, PluginJsRuntimeSettingArg, PluginLogOutputFormat, PluginLogsArgs,
    PluginRuntimeArgs, PluginSettingsArgs, PluginStatusArgs, PluginStatusOutput,
    PrArgs, PrOutput, ProviderCapabilitiesOutput, ProviderCommand, ProviderListArgs,
    ProviderListOutput, ProviderModelsOutput, ProviderSubcommand, ProviderSummary, ResumeArgs,
    ReviewArgs, SessionDetail, SessionForkOutput, SessionListArgs, SessionListOutput,
    SessionListView, SessionOutput, SessionsCommand, SessionsSubcommand, ToolDescriptor, UsageArgs,
    UsageOutputFormat, async_trait, browser_login_redirect_uri, filter_session_summaries_by_view,
    format_apply_output, format_debug_session_output, format_plugin_logs_output,
    normalize_login_provider, normalized_mcp_server_name, paginate_session_summaries,
    permission_rule_output, prompt_browser_login, prompt_device_login, render_serialized,
    render_usage_text, review_prompt, session_summary_from_resource, title_from_prompt,
    usage_stats_query_from_args,
};
use agena_api::{
    commands::{
        Command, CommandResult, ForkSessionParams, ListSessionTreeParams,
        ReplacePermissionRuleParams, ResolveWorkspaceParams, RevokePermissionRuleParams,
        SubmitRunParams, UpsertPermissionRuleParams,
    },
    mcp_connections::{McpConnectionCatalog, McpConnectionDetail, McpConnectionSummary},
    queries::{ListPermissionRulesParams, ListSessionsParams, Query, QueryResult},
    resource::{
        AuthCredentialIssuerResource, AuthCredentialType, AuthLoginKindResource,
        AuthProviderResource, ModelRef as WireModelRef, PermissionMode as WirePermissionMode,
        PermissionReply, PermissionReplyKind as WirePermissionReplyKind,
        PermissionScope as WirePermissionScope, ProviderSummaryResource, RunOptions,
        SessionExecutionResource, SessionResource,
    },
};
use agena_application::dto::{MemoryResource, OperatorToolResource};
use agena_client::{AgenaClient, ClientError};
use agena_domain::ToolApiFunction;
use agena_mcp_server::{ToolApiAction, dispatch_tool_api, tool_api_descriptors};

pub(super) struct ServerSessionClient {
    pub(super) client: AgenaClient,
    workspace_id: i64,
    workspace_root: std::path::PathBuf,
}

async fn run_external_agent_auth(
    client: &AgenaClient,
    args: &super::SessionAgentAuthArgs,
) -> Result<agena_domain::ExternalAgentAuth, AppError> {
    use agena_domain::{
        ExternalAgentAuthAction as Action, ExternalAgentAuthFlow,
        validate_external_agent_terminal_launch,
    };
    use std::io::IsTerminal;

    let call = |action| async move {
        client
            .external_agent_auth(args.session_id, action)
            .await
            .map_err(|error| client_error("external agent authentication failed", error))
    };
    if args.logout {
        return call(Action::Logout).await;
    }
    if args.terminal
        && !client.base_url().host().is_some_and(|host| match host {
            url::Host::Domain(host) => host == "localhost",
            url::Host::Ipv4(host) => host.is_loopback(),
            url::Host::Ipv6(host) => host.is_loopback(),
        })
    {
        return Err(AppError::Config(
            "Use --terminal under the Agena server's system account and connect to its loopback address."
                .into(),
        ));
    }
    let inspection = call(Action::Inspect {
        terminal: args.terminal,
    })
    .await?;
    let Some(id) = &args.login else {
        return Ok(inspection);
    };
    let method = inspection
        .methods
        .iter()
        .find(|method| &method.id == id)
        .ok_or_else(|| {
            AppError::Config(
                "Choose a method listed by sessions agent-auth. Use --terminal on the server host to list terminal methods."
                    .into(),
            )
        })?;
    let ExternalAgentAuthFlow::Terminal { args: extra, env } = &method.flow else {
        return call(Action::Login {
            method_id: id.clone(),
        })
        .await;
    };
    if !args.terminal || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(AppError::Config(
            "Use --terminal in an interactive terminal on the Agena server host.".into(),
        ));
    }
    if !inspection.cwd.is_absolute() {
        return Err(AppError::Config(
            "Terminal login requires an absolute workspace path.".into(),
        ));
    }
    validate_external_agent_terminal_launch(extra, env)
        .map_err(|error| AppError::Config(error.into()))?;

    let (program, base_args): (String, Vec<String>) = match inspection.command.as_deref() {
        Some(command) => (command.to_owned(), inspection.base_args.clone()),
        None => {
            let (program, args) = inspection.agent.builtin_command().ok_or_else(|| {
                AppError::Config(format!(
                    "Server did not report a launch command for external agent `{}`.",
                    inspection.agent.id()
                ))
            })?;
            (
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            )
        }
    };
    let status = tokio::process::Command::new(&program)
        .args(&base_args)
        .args(extra)
        .envs(env)
        .current_dir(&inspection.cwd)
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|error| AppError::Config(format!("Could not start {program}: {error}")))?;
    if !status.success() {
        return Err(AppError::Config(format!(
            "{program} sign-in ended with {status}."
        )));
    }
    // The follow-up initializes a new ACP connection and reads the native store.
    call(Action::Inspect { terminal: true }).await
}

#[derive(serde::Deserialize)]
struct ServerMemoryOverview {
    workspace_root: String,
    directory: String,
    items: Vec<MemoryResource>,
}

#[derive(serde::Deserialize)]
struct ServerPathResource {
    path: String,
}

#[derive(Clone)]
pub(super) struct ServerMcpBackend {
    client: AgenaClient,
    workspace_id: i64,
}

#[async_trait]
impl McpServerBackend for ServerMcpBackend {
    async fn list_tools(&self) -> Result<Vec<ToolDescriptor>, McpServerError> {
        Ok(tool_api_descriptors())
    }

    async fn call_tool(&self, params: CallToolParams) -> Result<CallToolResult, McpServerError> {
        let value = self
            .client
            .operator_tools()
            .await
            .map_err(|error| McpServerError::Backend(error.user_message()))?;
        let tools = serde_json::from_value(value)?;
        let plugins = if params.name == ToolApiFunction::PluginsList.function_name() {
            self.client
                .plugin_statuses()
                .await
                .map_err(|error| McpServerError::Backend(error.user_message()))?
                .items
        } else {
            Vec::new()
        };
        let catalog = OperatorToolResource::stateless_mcp_catalog(tools, plugins);
        let request = match dispatch_tool_api(&catalog, params)? {
            ToolApiAction::Respond(response) => {
                return Ok(agena_mcp_server::text_result(response.output_text));
            }
            ToolApiAction::Execute(request) => request,
        };
        let tool = catalog
            .resolve_tool(&request.tool)
            .ok_or(McpServerError::NotFound(request.tool))?;

        let result = self
            .client
            .invoke_operator_tool_with_sandbox(
                self.workspace_id,
                &tool.canonical_name,
                Some(serde_json::Value::from(request.input)),
                false,
            )
            .await;
        match result {
            Ok(value) => {
                let summary: agena_tool::ToolExecutionSummary = serde_json::from_value(value)?;
                let text = if summary.output_text.is_empty() {
                    serde_json::to_string_pretty(&summary.payload)
                        .unwrap_or_else(|_| "<empty output>".to_owned())
                } else {
                    summary.output_text
                };
                Ok(agena_mcp_server::text_result(text))
            }
            // MCP tool output crosses a user/model boundary. Keep the raw
            // diagnostic in ClientError's operator channel and return only
            // its scrubbed, root-cause-preserving presentation here.
            Err(error) => Ok(agena_mcp_server::text_error(error.user_message())),
        }
    }
}

#[derive(serde::Serialize)]
struct McpReconnectOutput {
    title: String,
    output_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<serde_json::Value>,
}

impl ServerSessionClient {
    pub(super) async fn connect(
        cli: &AgenaCli,
        workspace: Option<&Path>,
    ) -> Result<Self, AppError> {
        let client = connect_server_client(cli).await?;
        let workspace_root = workspace
            .map(Path::to_path_buf)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir)?;
        let workspace = client
            .command(Command::ResolveWorkspace(ResolveWorkspaceParams {
                path: workspace_root.to_string_lossy().into_owned(),
                create_if_missing: true,
            }))
            .await
            .map_err(|error| {
                client_error(
                    "failed to resolve the CLI workspace through the server",
                    error,
                )
            })?;
        let CommandResult::Workspace(workspace) = workspace else {
            return Err(AppError::Internal(
                "server returned the wrong workspace result".to_owned(),
            ));
        };
        Ok(Self {
            client,
            workspace_id: workspace.id,
            workspace_root,
        })
    }

    async fn run_options(
        &self,
        model: Option<&str>,
        temperature: Option<f32>,
        max_output_tokens: Option<u32>,
    ) -> Result<RunOptions, AppError> {
        let model = match model {
            Some(target) => {
                let providers = self
                    .client
                    .query(Query::ListProviders)
                    .await
                    .map_err(|error| {
                        client_error("failed to read the server's provider catalog", error)
                    })?;
                let QueryResult::Providers(providers) = providers else {
                    return Err(AppError::Internal(
                        "server returned the wrong provider-list result".to_owned(),
                    ));
                };
                Some(resolve_model_target(providers.as_slice(), target)?)
            }
            None => None,
        };
        Ok(RunOptions {
            model,
            temperature,
            max_output_tokens,
            ..RunOptions::default()
        })
    }

    async fn list_sessions(&self, limit: Option<u64>) -> Result<Vec<SessionResource>, AppError> {
        let mut cursor = None;
        let mut sessions = Vec::new();
        loop {
            let response = self
                .client
                .query(Query::ListSessions(ListSessionsParams {
                    cursor,
                    limit: Some(
                        limit
                            .unwrap_or(agena_api::pagination::MAX_LIMIT)
                            .clamp(1, agena_api::pagination::MAX_LIMIT),
                    ),
                    workspace_id: Some(self.workspace_id),
                    parent_id: None,
                    roots: false,
                    exclude_subagents: true,
                    search: None,
                    ..Default::default()
                }))
                .await
                .map_err(|error| client_error("failed to list sessions from the server", error))?;
            let QueryResult::Sessions(page) = response else {
                return Err(AppError::Internal(
                    "server returned the wrong session-list result".to_owned(),
                ));
            };
            sessions.extend(page.items);
            if limit.is_some_and(|limit| sessions.len() as u64 >= limit) {
                sessions.truncate(limit.unwrap_or_default() as usize);
                return Ok(sessions);
            }
            if !page.page.has_more {
                return Ok(sessions);
            }
            cursor = page.page.next_cursor;
            if cursor.is_none() {
                return Err(AppError::Internal(
                    "server returned a truncated session page without a cursor".to_owned(),
                ));
            }
        }
    }

    async fn list_permission_rules(
        &self,
        search: Option<String>,
    ) -> Result<Vec<agena_api::resource::PermissionRuleResource>, AppError> {
        let mut cursor = None;
        let mut rules = Vec::new();
        loop {
            let response = self
                .client
                .query(Query::ListPermissionRules(ListPermissionRulesParams {
                    cursor,
                    limit: Some(200),
                    search: search.clone(),
                }))
                .await
                .map_err(|error| {
                    client_error("failed to list permission rules from server", error)
                })?;
            let QueryResult::PermissionRules(page) = response else {
                return Err(AppError::Internal(
                    "server returned the wrong permission-rule list result".to_owned(),
                ));
            };
            rules.extend(page.items);
            if !page.page.has_more {
                return Ok(rules);
            }
            cursor = page.page.next_cursor;
            if cursor.is_none() {
                return Err(AppError::Internal(
                    "server returned a truncated permission-rule page without a cursor".to_owned(),
                ));
            }
        }
    }

    async fn selected_session_id(
        &self,
        session_id: Option<i64>,
        last: bool,
    ) -> Result<i64, AppError> {
        if session_id.is_some() && last {
            return Err(AppError::Config(
                "pass either a session id or --last, not both".to_owned(),
            ));
        }
        if let Some(session_id) = session_id {
            return Ok(session_id);
        }
        self.list_sessions(Some(1))
            .await?
            .first()
            .map(|session| session.id)
            .ok_or_else(|| AppError::Config("no sessions found".to_owned()))
    }

    async fn execution(&self, session_id: i64) -> Result<SessionExecutionResource, AppError> {
        let mut execution = self
            .client
            .get_session_state(session_id)
            .await
            .map_err(|error| client_error("failed to read session from server", error))?;
        execution.parts = self
            .client
            .session_all_parts(session_id)
            .await
            .map_err(|error| client_error("failed to read session parts from server", error))?;
        Ok(execution)
    }
}

async fn connect_server_client(cli: &AgenaCli) -> Result<AgenaClient, AppError> {
    if !cli.overrides.is_empty() {
        return Err(AppError::Config(
            "--set overrides belong to the server and cannot be used by thin CLI session commands"
                .to_owned(),
        ));
    }

    let server_url = agena_client::resolve_server_url(cli.server.as_deref());
    let client = AgenaClient::connect_server(
        &server_url,
        cli.server_token.as_deref(),
        cli.server_password.as_deref(),
    )
    .await
    .map_err(|error| client_error("server readiness handshake failed", error))?;
    Ok(client)
}

fn ensure_server_workspace_matches(
    workspace_root: &str,
    requested_workspace: &Path,
) -> Result<(), AppError> {
    let cli_workspace = fs::canonicalize(requested_workspace).map_err(|error| {
        AppError::Config(format!(
            "failed to canonicalize requested CLI workspace `{}`: {error}",
            requested_workspace.display()
        ))
    })?;
    let server_workspace = fs::canonicalize(workspace_root).map_err(|error| {
        AppError::Config(format!(
            "failed to canonicalize server workspace `{workspace_root}`: {error}"
        ))
    })?;
    if cli_workspace != server_workspace {
        return Err(AppError::Config(format!(
            "server is bound to workspace `{}`, but the CLI current directory is `{}`; refusing to operate on a different repository",
            server_workspace.display(),
            cli_workspace.display()
        )));
    }
    Ok(())
}

fn ensure_server_workspace_matches_cli(workspace_root: &str) -> Result<(), AppError> {
    let current_dir = std::env::current_dir()?;
    ensure_server_workspace_matches(workspace_root, current_dir.as_path())
}

fn decode_server_resource<T>(value: serde_json::Value, resource_name: &str) -> Result<T, AppError>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(value).map_err(|error| {
        AppError::Internal(format!(
            "server returned an invalid {resource_name} response: {error}"
        ))
    })
}

async fn connect_workspace_bound_client(
    cli: &AgenaCli,
    requested_workspace: &Path,
) -> Result<ServerMcpBackend, AppError> {
    let client = connect_server_client(cli).await?;
    let status = client
        .git_status()
        .await
        .map_err(|error| client_error("failed to verify the server workspace", error))?;
    ensure_server_workspace_matches(status.workspace_root.as_str(), requested_workspace)?;
    let workspace = client
        .command(Command::ResolveWorkspace(ResolveWorkspaceParams {
            path: requested_workspace.to_string_lossy().into_owned(),
            create_if_missing: true,
        }))
        .await
        .map_err(|error| {
            client_error(
                "failed to resolve the operator workspace through the server",
                error,
            )
        })?;
    let CommandResult::Workspace(workspace) = workspace else {
        return Err(AppError::Internal(
            "server returned the wrong operator workspace result".to_owned(),
        ));
    };
    Ok(ServerMcpBackend {
        client,
        workspace_id: workspace.id,
    })
}

impl AgenaCli {
    pub(super) async fn render_server_apply_command(
        &self,
        args: ApplyArgs,
    ) -> Result<String, AppError> {
        let requested_workspace = args
            .workspace
            .as_deref()
            .map(Path::to_path_buf)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir)?;
        let operator = connect_workspace_bound_client(self, requested_workspace.as_path()).await?;
        let patch = fs::read_to_string(&args.patch_file)?;
        let value = operator
            .client
            .invoke_operator_tool(
                operator.workspace_id,
                "fs.apply_patch",
                Some(serde_json::json!({ "patch": patch })),
            )
            .await
            .map_err(|error| client_error("failed to apply patch through server", error))?;
        let summary: agena_tool::ToolExecutionSummary =
            decode_server_resource(value, "operator-tool-result")?;
        let patch_payload = summary.payload.ok_or_else(|| {
            AppError::Internal("apply_patch tool did not return patch metadata".to_owned())
        })?;
        let patch = agena_tool::ApplyPatchExecution::from_tool_payload(&patch_payload).ok_or_else(
            || AppError::Internal("apply_patch tool returned invalid patch metadata".to_owned()),
        )?;
        if args.json {
            render_serialized(
                OutputFormat::Json,
                &ApplyOutput {
                    title: summary.title,
                    output_text: summary.output_text,
                    patch,
                },
            )
        } else {
            Ok(format_apply_output(&patch))
        }
    }

    pub(super) async fn server_mcp_backend(
        &self,
        args: McpServerArgs,
    ) -> Result<ServerMcpBackend, AppError> {
        let requested_workspace = args
            .workspace
            .as_deref()
            .map(Path::to_path_buf)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir)?;
        connect_workspace_bound_client(self, requested_workspace.as_path()).await
    }

    pub(super) async fn render_server_mcp_reconnect(
        &self,
        args: McpReconnectArgs,
    ) -> Result<String, AppError> {
        let server = normalized_mcp_server_name(args.server.as_str())?;
        let client = connect_server_client(self).await?;
        let catalog = client
            .list_mcp_connections()
            .await
            .map_err(|error| client_error("failed to read saved MCP connections", error))?;
        let connection = effective_mcp_connection(&catalog, &server)?;
        let detail = client
            .reconnect_mcp_connection(&connection.id)
            .await
            .map_err(|error| {
                client_error("failed to reconnect the effective MCP connection", error)
            })?;
        render_serialized(
            args.format,
            &McpReconnectOutput {
                title: "MCP connection refreshed".to_owned(),
                output_text: format!(
                    "MCP connection '{}' is {}.",
                    detail.summary.name,
                    detail.summary.state.replace('_', " ")
                ),
                payload: Some(mcp_detail_output(detail)?),
            },
        )
    }

    pub(super) async fn render_server_mcp_add(&self, args: McpAddArgs) -> Result<String, AppError> {
        let server = normalized_mcp_server_name(args.server.as_str())?;
        let config = mcp_server_config_value(&args)?;
        self.mutate_server_mcp_plugin_config(
            args.layer,
            args.dry_run,
            !args.no_reload,
            args.format,
            McpConfigMutation::Add {
                server,
                config,
                force: args.force,
            },
        )
        .await
    }

    pub(super) async fn render_server_mcp_remove(
        &self,
        args: McpRemoveArgs,
    ) -> Result<String, AppError> {
        let server = normalized_mcp_server_name(args.server.as_str())?;
        self.mutate_server_mcp_plugin_config(
            args.layer,
            args.dry_run,
            !args.no_reload,
            args.format,
            McpConfigMutation::Remove { server },
        )
        .await
    }

    pub(super) async fn render_server_mcp_toggle(
        &self,
        args: McpPluginToggleArgs,
        enabled: bool,
    ) -> Result<String, AppError> {
        self.mutate_server_mcp_plugin_config(
            args.layer,
            args.dry_run,
            !args.no_reload,
            args.format,
            McpConfigMutation::SetEnabled(enabled),
        )
        .await
    }

    async fn mutate_server_mcp_plugin_config(
        &self,
        layer: McpConfigLayerArg,
        dry_run: bool,
        reload: bool,
        format: OutputFormat,
        mutation: McpConfigMutation,
    ) -> Result<String, AppError> {
        let client = match layer {
            McpConfigLayerArg::Global => connect_server_client(self).await?,
            McpConfigLayerArg::Workspace => {
                let current = std::env::current_dir()?;
                connect_workspace_bound_client(self, current.as_path())
                    .await?
                    .client
            }
        };
        let layer = mcp_config_layer_name(layer);
        let current = client
            .settings_layer_value(layer, MCP_PLUGIN_SETTINGS_PATH)
            .await
            .map_err(|error| client_error("failed to read server MCP settings", error))?;
        let revision = current
            .get("revision")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                AppError::Internal(
                    "server returned MCP settings without a file revision".to_owned(),
                )
            })?
            .to_owned();
        let current = current.get("value").cloned().ok_or_else(|| {
            AppError::Internal("server returned an invalid settings-layer response".to_owned())
        })?;
        let inherited_enabled = if layer == "workspace" && current.is_null() {
            let global = client
                .settings_layer_value("global", MCP_PLUGIN_SETTINGS_PATH)
                .await
                .map_err(|error| {
                    client_error("failed to read global MCP bridge settings", error)
                })?;
            global
                .pointer("/value/enabled")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        } else {
            true
        };
        let mut record = mcp_plugin_record(current, inherited_enabled)?;
        apply_mcp_config_mutation(&mut record, mutation)?;
        let response = client
            .set_settings_layer_value_if_revision(
                layer,
                MCP_PLUGIN_SETTINGS_PATH,
                serde_json::Value::Object(record),
                dry_run,
                reload,
                Some(&revision),
            )
            .await
            .map_err(|error| client_error("failed to update server MCP settings", error))?;
        // Redaction is a display boundary; typed transport values are kept intact.
        let mut response = serde_json::to_value(response)?;
        redact_mcp_settings_edit(&mut response);
        render_serialized(format, &response)
    }

    pub(super) async fn render_server_memory_command(
        &self,
        command: MemoryCommand,
    ) -> Result<String, AppError> {
        let command = command
            .command
            .unwrap_or(MemorySubcommand::List(MemoryListArgs {
                workspace: None,
                format: OutputFormat::Json,
            }));
        let requested_workspace = match &command {
            MemorySubcommand::List(args) => args.workspace.as_deref(),
            MemorySubcommand::Forget(args) => args.workspace.as_deref(),
            MemorySubcommand::Edit(args) => args.workspace.as_deref(),
        }
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(std::env::current_dir)?;
        let client = connect_server_client(self).await?;
        let overview: ServerMemoryOverview = decode_server_resource(
            client
                .memory_overview()
                .await
                .map_err(|error| client_error("failed to read memories from server", error))?,
            "memory-overview",
        )?;
        ensure_server_workspace_matches(
            overview.workspace_root.as_str(),
            requested_workspace.as_path(),
        )?;

        match command {
            MemorySubcommand::List(args) => {
                let memories = overview
                    .items
                    .into_iter()
                    .map(|memory| MemorySummaryOutput {
                        file_name: memory.file_name,
                        name: memory.name,
                        description: memory.description,
                        metadata: memory.metadata,
                        sha256: memory.sha256,
                        path: memory.path,
                    })
                    .collect::<Vec<_>>();
                render_serialized(
                    args.format,
                    &MemoryListOutput {
                        dir: overview.directory,
                        count: memories.len(),
                        memories,
                    },
                )
            }
            MemorySubcommand::Forget(args) => {
                let memory: MemoryResource = decode_server_resource(
                    client
                        .get_memory(args.name.as_str())
                        .await
                        .map_err(|error| {
                            client_error("failed to read memory before deletion", error)
                        })?,
                    "memory",
                )?;
                client
                    .delete_memory(args.name.as_str(), &memory.sha256)
                    .await
                    .map_err(|error| {
                        client_error("failed to forget memory through server", error)
                    })?;
                Ok(format!("forgot memory: {}", args.name))
            }
            MemorySubcommand::Edit(args) => match args.name {
                Some(name) => {
                    let memory: MemoryResource = decode_server_resource(
                        client.get_memory(name.as_str()).await.map_err(|error| {
                            client_error("failed to read memory from server", error)
                        })?,
                        "memory",
                    )?;
                    Ok(memory.path)
                }
                None => {
                    let index: ServerPathResource = decode_server_resource(
                        client.ensure_memory_index().await.map_err(|error| {
                            client_error("failed to ensure memory index through server", error)
                        })?,
                        "memory-index",
                    )?;
                    Ok(index.path)
                }
            },
        }
    }

    pub(super) async fn render_server_mcp_status(
        &self,
        args: McpStatusArgs,
        server: Option<String>,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let catalog = client
            .list_mcp_connections()
            .await
            .map_err(|error| client_error("failed to read saved MCP connections", error))?;
        match server {
            Some(server) => {
                let connection = effective_mcp_connection(&catalog, &server)?;
                let detail = client
                    .get_mcp_connection(&connection.id)
                    .await
                    .map_err(|error| {
                        client_error("failed to read MCP connection details", error)
                    })?;
                render_serialized(args.format, &mcp_detail_output(detail)?)
            }
            None => render_serialized(args.format, &mcp_catalog_output(catalog)?),
        }
    }

    pub(super) async fn render_server_config_command(
        &self,
        command: ConfigCommand,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        match command
            .command
            .unwrap_or(ConfigSubcommand::Resolve(ConfigResolveArgs {
                format: OutputFormat::Json,
            })) {
            ConfigSubcommand::Resolve(args) => {
                let document = client.resolved_config().await.map_err(|error| {
                    client_error("failed to read resolved configuration from server", error)
                })?;
                render_serialized(args.format, &document)
            }
            ConfigSubcommand::Validate => {
                let response = client.validate_config().await.map_err(|error| {
                    client_error("failed to validate server configuration", error)
                })?;
                let valid = response
                    .get("valid")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let path = response
                    .get("config_path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<unknown>");
                if !valid {
                    return Err(AppError::Config(format!(
                        "server configuration is invalid: path={path}"
                    )));
                }
                Ok(format!("config valid: path={path}"))
            }
        }
    }

    pub(super) async fn render_server_diagnostics_command(
        &self,
        args: DiagnosticsArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let runtime = client
            .runtime_status()
            .await
            .map_err(|error| client_error("failed to read server runtime status", error))?;
        ensure_server_workspace_matches_cli(runtime.workspace_root.as_str())?;
        let document = client
            .resolved_config()
            .await
            .map_err(|error| client_error("failed to read server configuration metadata", error))?;
        let metadata = document.get("meta").cloned().unwrap_or_default();
        let project_path = metadata
            .get("project_config_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let project_found = metadata
            .get("project_config_found")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let applied_layers = metadata
            .get("applied_layers")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|layer| layer.get("description").and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .collect();
        render_serialized(
            args.format,
            &DiagnosticsOutput {
                version: env!("CARGO_PKG_VERSION"),
                os: std::env::consts::OS.to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                current_dir: std::env::current_dir()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| "<unavailable>".to_owned()),
                config: DiagnosticsConfigOutput {
                    path: runtime.config_path,
                    found: runtime.config_found,
                    project_path,
                    project_found,
                    applied_layers,
                    provider_count: runtime.provider_ids.len(),
                    plugin_count: runtime.plugin_count,
                },
                environment: DiagnosticsEnvironmentOutput {
                    agena_data_dir_set: std::env::var_os("AGENA_DATA_DIR").is_some(),
                    agena_adapter_log_set: std::env::var_os("AGENA_ADAPTER_LOG").is_some(),
                },
            },
        )
    }

    pub(super) async fn render_server_git_command(
        &self,
        args: GitArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let status = client
            .git_status()
            .await
            .map_err(|error| client_error("failed to read git status from server", error))?;
        ensure_server_workspace_matches_cli(status.workspace_root.as_str())?;
        render_serialized(
            args.format,
            &GitOutput {
                workspace_root: status.workspace_root,
                git_available: status.git_available,
                repo: status.repo,
                gh_available: status.gh_available,
                branch: status.branch,
                upstream: status.upstream,
                ahead: status.ahead,
                behind: status.behind,
                staged_files: status.staged_files,
                unstaged_files: status.unstaged_files,
                untracked_files: status.untracked_files,
                changed_files: status.changed_files,
                clean: status.clean,
            },
        )
    }

    pub(super) async fn render_server_commit_command(
        &self,
        args: CommitArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let status = client.git_status().await.map_err(|error| {
            client_error(
                "failed to verify the server workspace before committing",
                error,
            )
        })?;
        ensure_server_workspace_matches_cli(status.workspace_root.as_str())?;

        let result = client
            .create_git_commit(args.message)
            .await
            .map_err(|error| client_error("failed to create git commit through server", error))?;
        ensure_server_workspace_matches_cli(result.status.workspace_root.as_str())?;
        render_serialized(
            args.format,
            &CommitOutput {
                workspace_root: result.status.workspace_root,
                commit: result.commit,
                summary: result.summary,
            },
        )
    }

    pub(super) async fn render_server_pr_command(&self, args: PrArgs) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let status = client.git_status().await.map_err(|error| {
            client_error(
                "failed to verify the server workspace before creating a pull request",
                error,
            )
        })?;
        ensure_server_workspace_matches_cli(status.workspace_root.as_str())?;
        let branch = args
            .head
            .clone()
            .or(status.branch)
            .ok_or_else(|| AppError::Config("could not determine current branch".to_owned()))?;
        let created = client
            .create_git_pull_request(args.title, args.body, args.base, args.head)
            .await
            .map_err(|error| client_error("failed to create pull request through server", error))?;
        render_serialized(
            args.format,
            &PrOutput {
                workspace_root: status.workspace_root,
                branch,
                url: created.url,
            },
        )
    }

    pub(super) async fn render_server_auth_command(
        &self,
        command: AuthCommand,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        match command
            .command
            .unwrap_or(AuthSubcommand::List(AuthListArgs {
                format: OutputFormat::Json,
            })) {
            AuthSubcommand::List(args) => {
                let providers = client.auth_providers().await.map_err(|error| {
                    client_error("failed to read provider authentication from server", error)
                })?;
                let mut credentials = providers
                    .into_iter()
                    .map(auth_summary_from_resource)
                    .collect::<Result<Vec<_>, _>>()?;
                credentials.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
                render_serialized(args.format, &AuthListOutput { credentials })
            }
        }
    }

    pub(super) async fn run_server_login(&self, args: LoginArgs) -> Result<(), AppError> {
        let provider_id = normalize_login_provider(args.provider_id.as_str());
        let method_count = usize::from(args.api_key.is_some())
            + usize::from(args.browser)
            + usize::from(args.device);
        if method_count != 1 {
            return Err(AppError::Config(
                "login requires exactly one of --api-key, --browser, or --device".to_owned(),
            ));
        }
        let client = connect_server_client(self).await?;
        let provider = client
            .auth_provider(provider_id.as_str())
            .await
            .map_err(|error| {
                client_error("failed to read provider authentication from server", error)
            })?;

        if let Some(api_key) = args.api_key {
            if !provider.api_key_write_supported {
                return Err(AppError::Config(format!(
                    "{provider_id} does not support api key login"
                )));
            }
            client
                .set_auth_api_key(provider_id.as_str(), api_key)
                .await
                .map_err(|error| {
                    client_error("failed to store provider credential in server", error)
                })?;
            println!("logged in: {provider_id}");
            return Ok(());
        }

        if args.browser {
            let kind = provider.browser_login_kind.ok_or_else(|| {
                AppError::Config(format!("{provider_id} does not support browser login"))
            })?;
            let redirect_uri = browser_login_redirect_uri(args.port);
            let start = match kind {
                AuthLoginKindResource::OpenaiChatgpt => {
                    client
                        .start_openai_browser_auth(provider_id.as_str(), redirect_uri.as_str())
                        .await
                }
                AuthLoginKindResource::Gitlab => {
                    client
                        .start_gitlab_browser_auth(provider_id.as_str(), redirect_uri.as_str())
                        .await
                }
                AuthLoginKindResource::GithubCopilot => {
                    return Err(AppError::Config(format!(
                        "{provider_id} does not support browser login"
                    )));
                }
            }
            .map_err(|error| client_error("failed to start browser login through server", error))?;
            prompt_browser_login(start.authorize_url.as_str())?;
            let callback = agena_runtime::wait_for_oauth_callback_async(
                args.port,
                start.state.as_str(),
                Duration::from_secs(args.timeout_secs),
            )
            .await
            .map_err(|error| AppError::Config(format!("browser login failed: {error}")))?;
            let result = match kind {
                AuthLoginKindResource::OpenaiChatgpt => {
                    client
                        .finish_openai_browser_auth(
                            provider_id.as_str(),
                            callback.code,
                            start.pkce_verifier,
                            redirect_uri,
                        )
                        .await
                }
                AuthLoginKindResource::Gitlab => {
                    client
                        .finish_gitlab_browser_auth(
                            provider_id.as_str(),
                            callback.code,
                            start.pkce_verifier,
                            redirect_uri,
                        )
                        .await
                }
                AuthLoginKindResource::GithubCopilot => unreachable!("rejected above"),
            }
            .map_err(|error| {
                client_error("failed to finish browser login through server", error)
            })?;
            if !result.completed {
                return Err(AppError::Internal(
                    "server did not complete browser login".to_owned(),
                ));
            }
            println!("logged in: {provider_id}");
            return Ok(());
        }

        let kind = provider.device_login_kind.ok_or_else(|| {
            AppError::Config(format!("{provider_id} does not support device login"))
        })?;
        let enterprise_domain = args
            .enterprise_domain
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let start = match kind {
            AuthLoginKindResource::OpenaiChatgpt => {
                client.start_openai_device_auth(provider_id.as_str()).await
            }
            AuthLoginKindResource::GithubCopilot => {
                client
                    .start_copilot_device_auth(provider_id.as_str(), enterprise_domain.as_deref())
                    .await
            }
            AuthLoginKindResource::Gitlab => {
                return Err(AppError::Config(format!(
                    "{provider_id} does not support device login"
                )));
            }
        }
        .map_err(|error| client_error("failed to start device login through server", error))?;
        prompt_device_login(&start)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(args.timeout_secs);
        let interval = Duration::from_secs(start.interval_seconds.max(1));
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(AppError::Config("device login timed out".to_owned()));
            }
            tokio::time::sleep(interval.min(deadline - now)).await;
            let result = match kind {
                AuthLoginKindResource::OpenaiChatgpt => {
                    client
                        .poll_openai_device_auth(
                            provider_id.as_str(),
                            start.device_code.clone(),
                            start.user_code.clone(),
                        )
                        .await
                }
                AuthLoginKindResource::GithubCopilot => {
                    client
                        .poll_copilot_device_auth(
                            provider_id.as_str(),
                            start.device_code.clone(),
                            enterprise_domain.as_deref(),
                        )
                        .await
                }
                AuthLoginKindResource::Gitlab => unreachable!("rejected above"),
            }
            .map_err(|error| client_error("failed to poll device login through server", error))?;
            if result.completed {
                println!("logged in: {provider_id}");
                return Ok(());
            }
        }
    }

    pub(super) async fn run_server_logout(&self, args: LogoutArgs) -> Result<(), AppError> {
        let provider_id = normalize_login_provider(args.provider_id.as_str());
        let client = connect_server_client(self).await?;
        client
            .delete_auth_provider(provider_id.as_str())
            .await
            .map_err(|error| {
                client_error("failed to remove provider credential from server", error)
            })?;
        println!("logged out: {provider_id}");
        Ok(())
    }

    pub(super) async fn render_server_plugin_status(
        &self,
        args: PluginStatusArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let value = client
            .plugin_statuses()
            .await
            .map_err(|error| client_error("failed to read plugin status from server", error))?;
        let statuses = value.items;
        render_serialized(args.format, &PluginStatusOutput { statuses })
    }

    pub(super) async fn render_server_plugin_inspect(
        &self,
        args: PluginInspectArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let value = client
            .plugin_inspect(args.plugin_id.as_str())
            .await
            .map_err(|error| client_error("failed to inspect plugin through server", error))?;
        render_serialized(args.format, &value)
    }

    pub(super) async fn render_server_plugin_settings(
        &self,
        args: PluginSettingsArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let current = client
            .plugin_settings(args.plugin_id.as_str())
            .await
            .map_err(|error| client_error("failed to read plugin settings from server", error))?;
        if args.options.is_empty() && args.unset.is_empty() {
            return render_serialized(args.format, &current);
        }
        let mut next = current
            .get("configured")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        for key in args.unset {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Err(AppError::Config("--unset requires a non-empty key".into()));
            }
            next.remove(trimmed);
        }
        for pair in args.options {
            let (raw_key, raw_value) = pair.split_once('=').ok_or_else(|| {
                AppError::Config(format!(
                    "invalid --option entry {pair:?}; expected KEY=VALUE"
                ))
            })?;
            let key = raw_key.trim();
            if key.is_empty() {
                return Err(AppError::Config(
                    "--option requires a non-empty key".into(),
                ));
            }
            let parsed = serde_json::from_str::<serde_json::Value>(raw_value)
                .unwrap_or_else(|_| serde_json::Value::String(raw_value.to_owned()));
            next.insert(key.to_owned(), parsed);
        }
        let updated = client
            .update_plugin_settings(args.plugin_id.as_str(), serde_json::Value::Object(next))
            .await
            .map_err(|error| client_error("failed to update plugin settings through server", error))?;
        render_serialized(args.format, &updated)
    }

    pub(super) async fn render_server_plugin_runtime(
        &self,
        args: PluginRuntimeArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let value = match args.runtime {
            None => client
                .plugin_js_runtime(args.plugin_id.as_str())
                .await
                .map_err(|error| {
                    client_error("failed to read plugin JavaScript runtime from server", error)
                })?,
            Some(setting) => {
                let target = match setting {
                    PluginJsRuntimeSettingArg::Quickjs => Some("quickjs"),
                    PluginJsRuntimeSettingArg::Node => Some("node"),
                    PluginJsRuntimeSettingArg::Default => None,
                };
                client
                    .update_plugin_js_runtime(args.plugin_id.as_str(), target)
                    .await
                    .map_err(|error| {
                        client_error(
                            "failed to update plugin JavaScript runtime through server",
                            error,
                        )
                    })?
            }
        };
        render_serialized(args.format, &value)
    }

    pub(super) async fn render_server_plugin_architecture(
        &self,
        args: PluginArchitectureArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let value = client
            .plugin_architecture_catalog()
            .await
            .map_err(|error| {
                client_error("failed to read plugin architecture from server", error)
            })?;
        render_serialized(args.format, &value)
    }

    pub(super) async fn render_server_plugin_logs(
        &self,
        args: PluginLogsArgs,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        let value = client
            .plugin_logs(args.plugin_id.as_str(), args.after_seq, args.limit)
            .await
            .map_err(|error| client_error("failed to read plugin logs from server", error))?;
        let output = value;
        match args.format {
            PluginLogOutputFormat::Text => Ok(format_plugin_logs_output(&output)),
            PluginLogOutputFormat::Json => serde_json::to_string_pretty(&output).map_err(|error| {
                AppError::Config(format!("failed to render json output: {error}"))
            }),
        }
    }

    pub(super) async fn render_server_debug_command(
        &self,
        command: DebugCommand,
    ) -> Result<String, AppError> {
        match command.command {
            DebugSubcommand::Session(args) => self.render_server_debug_session(args).await,
        }
    }

    async fn render_server_debug_session(
        &self,
        args: DebugSessionArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let execution = server.execution(args.session_id).await?;
        let parts = &execution.parts;
        let mut text_by_run = std::collections::BTreeMap::<i64, String>::new();
        for part in parts.iter().filter(|p| p.kind == "text") {
            let Some(run_id) = part.run_id else {
                continue;
            };
            let text = complete_part_text(&server.client, args.session_id, part).await?;
            let body = text_by_run.entry(run_id).or_default();
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&text);
        }
        let runs = parts
            .iter()
            .filter(|part| part.is_message_boundary())
            .map(|run| {
                Ok(DebugRunOutput {
                    id: run.part_id,
                    role: run.role.parse().map_err(|error| {
                        AppError::Internal(format!(
                            "server returned invalid run role `{}`: {error}",
                            run.role
                        ))
                    })?,
                    state: run.state.parse().map_err(|error| {
                        AppError::Internal(format!(
                            "server returned invalid run state `{}`: {error}",
                            run.state
                        ))
                    })?,
                    text: text_by_run.get(&run.part_id).cloned().unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        let output = DebugSessionOutput {
            session: session_detail(&execution),
            runs,
        };
        if args.json {
            render_serialized(OutputFormat::Json, &output)
        } else {
            Ok(format_debug_session_output(&output))
        }
    }

    pub(super) async fn render_server_provider_command(
        &self,
        command: ProviderCommand,
    ) -> Result<String, AppError> {
        let client = connect_server_client(self).await?;
        match command
            .command
            .unwrap_or(ProviderSubcommand::List(ProviderListArgs {
                format: OutputFormat::Json,
            })) {
            ProviderSubcommand::List(args) => {
                let providers = server_providers(&client).await?;
                let mut providers = providers
                    .into_iter()
                    .map(|provider| ProviderSummary {
                        provider_id: provider.provider_id,
                    })
                    .collect::<Vec<_>>();
                providers.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
                render_serialized(args.format, &ProviderListOutput { providers })
            }
            ProviderSubcommand::Models(args) => {
                let response = server_provider_models(&client, args.provider_id.as_str()).await?;
                render_serialized(
                    args.format,
                    &ProviderModelsOutput {
                        provider_id: response.provider_id,
                        models: response.models,
                    },
                )
            }
            ProviderSubcommand::Capabilities(args) => {
                let providers = server_providers(&client).await?;
                let model_ref = resolve_provider_model_target(
                    providers.as_slice(),
                    args.target.as_str(),
                    args.model.as_deref(),
                )?;
                let response =
                    server_provider_models(&client, model_ref.provider_id.as_str()).await?;
                let model = response
                    .models
                    .into_iter()
                    .find(|candidate| {
                        candidate.id == model_ref.model_id
                            && model_ref.adapter_id.as_ref().is_none_or(|adapter| {
                                candidate.adapter_id.as_ref() == Some(adapter)
                            })
                    })
                    .ok_or_else(|| {
                        AppError::Config(format!(
                            "model not found: {}/{}",
                            model_ref.provider_id, model_ref.model_id
                        ))
                    })?;
                let model_ref_text = match model_ref.adapter_id.as_deref() {
                    Some(adapter) => format!(
                        "provider={} adapter={} model={}",
                        model_ref.provider_id, adapter, model_ref.model_id
                    ),
                    None => format!("{}/{}", model_ref.provider_id, model_ref.model_id),
                };
                render_serialized(
                    args.format,
                    &ProviderCapabilitiesOutput {
                        provider_id: model_ref.provider_id,
                        model: model_ref.model_id,
                        model_ref: model_ref_text,
                        capabilities: model.capabilities,
                        metadata: model.metadata,
                    },
                )
            }
        }
    }

    pub(super) async fn render_server_permissions_command(
        &self,
        args: PermissionsArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        match args
            .command
            .unwrap_or(PermissionsSubcommand::List(PermissionsListArgs {
                search: None,
                format: OutputFormat::Json,
            })) {
            PermissionsSubcommand::List(args) => {
                let rules = server
                    .list_permission_rules(
                        args.search
                            .map(|search| search.trim().to_owned())
                            .filter(|search| !search.is_empty()),
                    )
                    .await?
                    .into_iter()
                    .map(permission_rule_output)
                    .collect::<Result<Vec<_>, _>>()?;
                render_serialized(
                    args.format,
                    &PermissionsOutput {
                        count: rules.len(),
                        rules,
                    },
                )
            }
            PermissionsSubcommand::Create(args) => {
                let format = args.format;
                let params = permission_rule_params(&server, args)?;
                let result = server
                    .client
                    .command(Command::UpsertPermissionRule(params))
                    .await
                    .map_err(|error| {
                        client_error("failed to create permission rule through server", error)
                    })?;
                let CommandResult::PermissionRule(rule) = result else {
                    return Err(AppError::Internal(
                        "server returned the wrong permission-rule create result".to_owned(),
                    ));
                };
                render_serialized(format, &permission_rule_output(rule)?)
            }
            PermissionsSubcommand::Replace(args) => {
                let format = args.rule.format;
                let rule_id = args.rule_id;
                let rule = permission_rule_params(&server, args.rule)?;
                let result = server
                    .client
                    .command(Command::ReplacePermissionRule(
                        ReplacePermissionRuleParams { rule_id, rule },
                    ))
                    .await
                    .map_err(|error| {
                        client_error("failed to replace permission rule through server", error)
                    })?;
                let CommandResult::PermissionRule(rule) = result else {
                    return Err(AppError::Internal(
                        "server returned the wrong permission-rule replace result".to_owned(),
                    ));
                };
                render_serialized(format, &permission_rule_output(rule)?)
            }
            PermissionsSubcommand::Revoke(args) => {
                let result = server
                    .client
                    .command(Command::RevokePermissionRule(RevokePermissionRuleParams {
                        rule_id: args.rule_id,
                        reason: args.reason,
                    }))
                    .await
                    .map_err(|error| {
                        client_error("failed to revoke permission rule through server", error)
                    })?;
                let CommandResult::PermissionRule(rule) = result else {
                    return Err(AppError::Internal(
                        "server returned the wrong permission-rule revoke result".to_owned(),
                    ));
                };
                render_serialized(args.format, &permission_rule_output(rule)?)
            }
            PermissionsSubcommand::Reply(args) => {
                let session_id = server
                    .selected_session_id(args.session_id, args.last)
                    .await?;
                let execution = server
                    .client
                    .reply_permission(agena_api::commands::ReplyPermissionParams {
                        session_id,
                        options: RunOptions::default(),
                        reply: PermissionReply {
                            request_id: args.request_id,
                            kind: permission_reply_kind(args.kind),
                            reason: args.reason,
                            scope: args.scope.map(permission_scope),
                        },
                    })
                    .await
                    .map_err(|error| {
                        client_error(
                            "failed to reply to permission request through server",
                            error,
                        )
                    })?;
                render_serialized(
                    args.format,
                    &SessionOutput {
                        session: session_detail(&execution),
                    },
                )
            }
        }
    }

    pub(super) async fn run_server_sessions_command(
        &self,
        command: SessionsCommand,
    ) -> Result<(), AppError> {
        let workspace = match command.command.as_ref() {
            Some(SessionsSubcommand::Create(args)) => args.workspace.as_deref(),
            Some(SessionsSubcommand::AgentSessions(args)) => args.workspace.as_deref(),
            _ => None,
        };
        let server = ServerSessionClient::connect(self, workspace).await?;
        let output = match command
            .command
            .unwrap_or(SessionsSubcommand::List(SessionListArgs {
                limit: 20,
                offset: 0,
                view: SessionListView::All,
                anchor_session_id: None,
                format: OutputFormat::Json,
            })) {
            SessionsSubcommand::List(args) => {
                let resources = server.list_sessions(None).await?;
                let summaries = resources
                    .into_iter()
                    .map(session_summary_from_resource)
                    .collect::<Vec<_>>();
                let summaries =
                    filter_session_summaries_by_view(summaries, args.view, args.anchor_session_id)?;
                let sessions = paginate_session_summaries(summaries, args.offset, args.limit);
                render_serialized(args.format, &SessionListOutput { sessions })
            }
            SessionsSubcommand::Export(args) => {
                let mut output = tokio::io::stdout();
                server
                    .client
                    .export_session_archive(args.session_id, &mut output)
                    .await
                    .map_err(|error| client_error("failed to export session from server", error))?;
                return Ok(());
            }
            SessionsSubcommand::Create(args) => {
                let worktree = args.worktree.map(|name| agena_domain::SessionWorktreeRequest {
                    name: (!name.trim().is_empty()).then_some(name),
                    refresh_remote: args.worktree_refresh_remote,
                    cleanup_policy: args
                        .worktree_cleanup
                        .map(Into::into)
                        .unwrap_or_default(),
                });
                let session = server
                    .client
                    .create_session_configured(agena_api::commands::CreateSessionParams {
                        workspace_id: server.workspace_id,
                        title: args.title,
                        parent_id: args.parent,
                        auto_title: false,
                        profile: args.profile,
                        prompts: None,
                        setup: args.setup.map(Into::into),
                        worktree,
                        team_name: args.team,
                        task_list_id: args.task_list,
                        external_agent: args.external_agent,
                    })
                    .await
                    .map_err(|error| {
                        client_error("failed to create session through server", error)
                    })?;
                let state = server
                    .client
                    .get_session_state(session.id)
                    .await
                    .map_err(|error| {
                        client_error("failed to read created session from server", error)
                    })?;
                render_serialized(args.format, &state)
            }
            SessionsSubcommand::Update(args) => {
                server
                    .client
                    .set_session_profile(args.session_id, Some(args.profile))
                    .await
                    .map_err(|error| client_error("failed to update session profile", error))?;
                let state = server
                    .client
                    .get_session_state(args.session_id)
                    .await
                    .map_err(|error| {
                        client_error("failed to read updated session from server", error)
                    })?;
                render_serialized(args.format, &state)
            }
            SessionsSubcommand::WorkingDirectories(args) => {
                if let Some(path) = args.add {
                    let registration = server
                        .client
                        .register_working_directory_with_access(
                            args.session_id,
                            path,
                            args.access.into(),
                        )
                        .await
                        .map_err(|error| {
                            client_error("failed to add session working directory", error)
                        })?;
                    render_serialized(OutputFormat::Json, &registration)
                } else if let Some(path) = args.remove {
                    let removal = server
                        .client
                        .remove_working_directory(args.session_id, path)
                        .await
                        .map_err(|error| {
                            client_error("failed to remove session working directory", error)
                        })?;
                    render_serialized(OutputFormat::Json, &removal)
                } else if args.detailed {
                    let view = server
                        .client
                        .working_directories(args.session_id)
                        .await
                        .map_err(|error| {
                            client_error("failed to list session working directories", error)
                        })?;
                    render_serialized(OutputFormat::Json, &view)
                } else {
                    let directories = server
                        .client
                        .list_working_directories(args.session_id)
                        .await
                        .map_err(|error| {
                            client_error("failed to list session working directories", error)
                        })?;
                    render_serialized(OutputFormat::Json, &directories)
                }
            }
            SessionsSubcommand::Channels(args) => {
                use agena_domain::claude_channels::ClaudeChannelAction;

                if args.catalog {
                    let catalog = server
                        .client
                        .claude_channel_catalog(args.session_id)
                        .await
                        .map_err(|error| client_error("failed to list Claude channels", error))?;
                    render_serialized(OutputFormat::Json, &catalog)
                } else {
                    let action = match (args.enable, args.disable) {
                        (Some(server), _) => Some(ClaudeChannelAction::Enable {
                            server,
                            permission_relay: args.permission_relay,
                        }),
                        (_, Some(server)) => Some(ClaudeChannelAction::Disable { server }),
                        _ => None,
                    };
                    let channels = server
                        .client
                        .claude_channels(args.session_id, action)
                        .await
                        .map_err(|error| client_error("failed to configure Claude channels", error))?;
                    render_serialized(OutputFormat::Json, &channels)
                }
            }
            SessionsSubcommand::Team(args) => {
                if let Some(member) = args.diff {
                    let diff = server
                        .client
                        .session_team_worktree_diff(args.session_id, &member)
                        .await
                        .map_err(|error| client_error("failed to inspect teammate worktree diff", error))?;
                    render_serialized(OutputFormat::Json, &diff)
                } else if let Some(member) = args.integrate {
                    let result = server
                        .client
                        .session_team_worktree_integrate(
                            args.session_id,
                            &member,
                            agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest {
                                check_only: args.check_only,
                                cleanup_after: args.cleanup,
                            },
                        )
                        .await
                        .map_err(|error| client_error("failed to integrate teammate worktree", error))?;
                    render_serialized(OutputFormat::Json, &result)
                } else if let Some(member) = args.discard {
                    let result = server
                        .client
                        .session_team_worktree_discard(
                            args.session_id,
                            &member,
                            agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest {
                                force: args.force,
                            },
                        )
                        .await
                        .map_err(|error| client_error("failed to discard teammate worktree", error))?;
                    render_serialized(OutputFormat::Json, &result)
                } else if args.shutdown {
                    let response = server
                        .client
                        .shutdown_session_team(
                            args.session_id,
                            agena_domain::agent_teams::AgentTeamShutdownHttpRequest {
                                target: args.target,
                                disband: args.disband,
                                summary: args.summary,
                            },
                        )
                        .await
                        .map_err(|error| client_error("failed to shut down session agent team", error))?;
                    render_serialized(OutputFormat::Json, &response)
                } else {
                    let response = server
                        .client
                        .session_team(args.session_id)
                        .await
                        .map_err(|error| client_error("failed to fetch session agent team", error))?;
                    render_serialized(OutputFormat::Json, &response)
                }
            }
            SessionsSubcommand::Checkpoints(args) => {
                if let Some(entry_id) = args.diff {
                    let diff = server
                        .client
                        .session_checkpoint_diff(args.session_id, entry_id)
                        .await
                        .map_err(|error| client_error("failed to inspect checkpoint diff", error))?;
                    render_serialized(OutputFormat::Json, &diff)
                } else {
                    let list = server
                        .client
                        .list_session_checkpoints(args.session_id)
                        .await
                        .map_err(|error| client_error("failed to list session checkpoints", error))?;
                    render_serialized(OutputFormat::Json, &list)
                }
            }
            SessionsSubcommand::AgentOptions(args) => {
                use agena_domain::{ExternalAgentOptionChange, ExternalAgentOptionKind};
                let generic = args
                    .option
                    .map(|argument| {
                        let Some((key, value)) = argument.split_once('=') else {
                            return Err(AppError::Config(
                                "Use --option KEY=VALUE with an advertised option key.".into(),
                            ));
                        };
                        let kind = ExternalAgentOptionKind::try_from(key.to_owned())
                            .map_err(|error| AppError::Config(error.into()))?;
                        Ok((kind, value.to_owned()))
                    })
                    .transpose()?;
                let change = args
                    .model
                    .map(|value| (ExternalAgentOptionKind::Model, value))
                    .or_else(|| {
                        args.thinking
                            .map(|value| (ExternalAgentOptionKind::ThoughtLevel, value))
                    })
                    .or_else(|| args.mode.map(|value| (ExternalAgentOptionKind::Mode, value)))
                    .or(generic)
                    .map(|(kind, value)| ExternalAgentOptionChange {
                        kind,
                        value: (!value.is_empty()).then_some(value),
                    });
                let options = if args.preview {
                    server
                        .client
                        .preview_external_agent_options(args.session_id)
                        .await
                } else {
                    server
                        .client
                        .external_agent_options(args.session_id, change)
                        .await
                }
                .map_err(|error| {
                    client_error("failed to read or change external agent options", error)
                })?;
                render_serialized(args.format, &options)
            }
            SessionsSubcommand::AgentAuth(args) => {
                if args.live {
                    let status = server
                        .client
                        .external_agent_live_auth(args.session_id)
                        .await
                        .map_err(|error| {
                            client_error("could not read external agent connection status", error)
                        })?;
                    render_serialized(args.format, &status)
                } else {
                    let mut auth = run_external_agent_auth(&server.client, &args).await?;
                    for method in &mut auth.methods {
                        if let agena_domain::ExternalAgentAuthFlow::Terminal { env, .. } =
                            &mut method.flow
                        {
                            env.clear();
                        }
                    }
                    render_serialized(args.format, &auth)
                }
            }
            SessionsSubcommand::AgentProviders(args) => {
                let providers = server
                    .client
                    .external_agent_providers(args.session_id)
                    .await
                    .map_err(|error| {
                        client_error("could not read external agent provider routing", error)
                    })?;
                render_serialized(args.format, &providers)
            }
            SessionsSubcommand::AgentSteer(args) => {
                server
                    .client
                    .steer_external_agent(args.session_id, &args.text)
                    .await
                    .map_err(|error| client_error("failed to steer the external agent", error))?;
                render_serialized(args.format, &serde_json::json!({"accepted": true}))
            }
            SessionsSubcommand::AgentWork(args) => {
                let cancel_id = args
                    .cancel
                    .map(|id| {
                        id.parse().map_err(|_| {
                            AppError::Config("Choose a cancel_id from sessions agent-work.".into())
                        })
                    })
                    .transpose()?;
                let items = server
                    .client
                    .external_agent_work(args.session_id, cancel_id)
                    .await
                    .map_err(|error| client_error("failed to manage external agent work", error))?;
                render_serialized(args.format, &items)
            }
            SessionsSubcommand::AgentSessions(args) => {
                use super::AgentSessionsAction as Action;
                use agena_domain::ExternalAgentWorkspaceAction as Request;
                if matches!(args.action, Action::Agents) {
                    let agents = server
                        .client
                        .list_external_agents()
                        .await
                        .map_err(|error| client_error("failed to list ACP agents", error))?;
                    render_serialized(args.format, &agents)
                } else {
                    let action = match args.action {
                        Action::Agents => unreachable!(),
                        Action::List {
                            agent,
                            cursor,
                            archived: Some(archived),
                        } => Request::IndexList {
                            agent,
                            cursor,
                            archived: archived.into(),
                        },
                        Action::List {
                            agent,
                            cursor,
                            archived: None,
                        } => Request::List { agent, cursor },
                        Action::Open { agent, native_id } => Request::Open { agent, native_id },
                        Action::Import { agent, native_id } => Request::Import { agent, native_id },
                        Action::BatchGet { agent, native_ids } => {
                            Request::BatchGet { agent, native_ids }
                        }
                        Action::Archive { agent, native_id } => Request::SetArchived {
                            agent,
                            native_id,
                            archived: true,
                        },
                        Action::Unarchive { agent, native_id } => Request::SetArchived {
                            agent,
                            native_id,
                            archived: false,
                        },
                        Action::Watch {
                            agent,
                            wait_seconds,
                        } => Request::Watch {
                            agent,
                            wait_seconds,
                        },
                        Action::PreviewHistory {
                            agent,
                            native_id,
                            before_turn,
                        } => Request::PreviewHistory {
                            agent,
                            native_id,
                            before_turn,
                        },
                    };
                    let result = server
                        .client
                        .external_agent_workspace(server.workspace_id, action)
                        .await
                        .map_err(|error| {
                            client_error("failed to manage native conversations", error)
                        })?;
                    render_serialized(args.format, &result)
                }
            }
            SessionsSubcommand::AgentSession(args) => {
                use agena_domain::ExternalAgentSessionAction;
                let action = match args.action {
                    super::AgentSessionAction::Status => ExternalAgentSessionAction::Status,
                    super::AgentSessionAction::Rename { title } => {
                        ExternalAgentSessionAction::SetTitle { title }
                    }
                    super::AgentSessionAction::SetDirectories { directories } => {
                        ExternalAgentSessionAction::SetDirectories { directories }
                    }
                    super::AgentSessionAction::Close => ExternalAgentSessionAction::Close,
                    super::AgentSessionAction::Delete => ExternalAgentSessionAction::Delete,
                    super::AgentSessionAction::Fork {
                        title,
                        before_message_id,
                    } => ExternalAgentSessionAction::Fork {
                        title,
                        before_message_id,
                    },
                    super::AgentSessionAction::Rewind { before_message_id } => {
                        ExternalAgentSessionAction::Rewind { before_message_id }
                    }
                };
                let result = server
                    .client
                    .external_agent_session(args.session_id, action)
                    .await
                    .map_err(|error| client_error("failed to manage native conversation", error))?;
                render_serialized(args.format, &result)
            }
            SessionsSubcommand::Import(args) => {
                let source: Box<dyn tokio::io::AsyncRead + Unpin + Send> = match args.path {
                    Some(path) => {
                        Box::new(tokio::fs::File::open(&path).await.map_err(|error| {
                            AppError::Internal(format!(
                                "open import archive {}: {error}",
                                path.display()
                            ))
                        })?)
                    }
                    None => Box::new(tokio::io::stdin()),
                };
                let imported = server
                    .client
                    .import_session_archive(args.idempotency_key.unwrap_or_default(), source)
                    .await
                    .map_err(|error| {
                        client_error("failed to import session through server", error)
                    })?;
                render_serialized(args.format, &imported)
            }
            SessionsSubcommand::Tree(args) => {
                let result = server
                    .client
                    .command(Command::ListSessionTree(ListSessionTreeParams {
                        root_id: args.root_id,
                    }))
                    .await
                    .map_err(|error| {
                        client_error("failed to read session tree from server", error)
                    })?;
                let CommandResult::SessionTree(resources) = result else {
                    return Err(AppError::Internal(
                        "server returned the wrong session-tree result".to_owned(),
                    ));
                };
                let mut sessions = resources
                    .into_iter()
                    .map(session_summary_from_resource)
                    .collect::<Vec<_>>();
                if let Some(max_depth) = args.max_depth {
                    let root_depth = sessions.first().map(|first| first.depth).unwrap_or(0);
                    sessions.retain(|session| session.depth - root_depth <= max_depth);
                }
                if let Some(limit) = args.limit {
                    sessions.truncate(limit);
                }
                render_serialized(args.format, &SessionListOutput { sessions })
            }
        }?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn render_server_resume_command(
        &self,
        args: ResumeArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let session_id = server
            .selected_session_id(args.session_id, args.last)
            .await?;
        let execution = server.execution(session_id).await?;
        render_serialized(
            args.format,
            &SessionOutput {
                session: session_detail(&execution),
            },
        )
    }

    pub(super) async fn render_server_continue_command(
        &self,
        args: ContinueArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let session_id = server
            .selected_session_id(args.session_id, args.last)
            .await?;
        let options = server
            .run_options(
                args.model.as_deref(),
                args.temperature,
                args.max_output_tokens,
            )
            .await?;
        let execution = server
            .client
            .continue_run(session_id, options)
            .await
            .map_err(|error| client_error("failed to continue session through server", error))?;
        render_serialized(
            args.format,
            &SessionOutput {
                session: session_detail(&execution),
            },
        )
    }

    pub(super) async fn render_server_cost_command(
        &self,
        args: CostArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let session_id = server
            .selected_session_id(args.session_id, args.last)
            .await?;
        let execution = server.execution(session_id).await?;
        let summary = server
            .client
            .session_cost_summary(session_id)
            .await
            .map_err(|error| client_error("failed to read session cost from server", error))?;
        render_serialized(
            args.format,
            &CostOutput {
                session: session_detail(&execution),
                summary,
            },
        )
    }

    pub(super) async fn render_server_usage_command(
        &self,
        args: UsageArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let custom_range = args.from.is_some() || args.to.is_some();
        let query = usage_stats_query_from_args(&args)?;
        let output = server
            .client
            .usage_stats(
                query.period,
                custom_range.then_some(query.from).flatten(),
                custom_range.then_some(query.to).flatten(),
                query.provider_ids.as_slice(),
                query.model_ids.as_slice(),
                query.session_ids.as_slice(),
                query.include_subagents,
                query.timezone_offset_minutes,
            )
            .await
            .map_err(|error| client_error("failed to read usage from server", error))?;
        match args.format {
            UsageOutputFormat::Json => render_serialized(OutputFormat::Json, &output),
            UsageOutputFormat::Text => Ok(render_usage_text(&output, custom_range)),
        }
    }

    pub(super) async fn render_server_exec_command(
        &self,
        args: ExecArgs,
    ) -> Result<String, AppError> {
        let title = title_from_prompt(args.prompt.as_str());
        let worktree = args.worktree.map(|name| agena_domain::SessionWorktreeRequest {
            name: (!name.trim().is_empty()).then_some(name),
            refresh_remote: args.worktree_refresh_remote,
            cleanup_policy: args
                .worktree_cleanup
                .map(Into::into)
                .unwrap_or_default(),
        });
        self.render_server_prompt_command(
            args.workspace.as_deref(),
            args.prompt.as_str(),
            title,
            args.profile.as_deref(),
            args.setup.map(Into::into),
            worktree,
            args.team,
            args.task_list,
            args.model.as_deref(),
            args.temperature,
            args.max_output_tokens,
            args.json,
        )
        .await
    }

    pub(super) async fn render_server_review_command(
        &self,
        args: ReviewArgs,
    ) -> Result<String, AppError> {
        let prompt = review_prompt(args.base.as_str());
        self.render_server_prompt_command(
            args.workspace.as_deref(),
            prompt.as_str(),
            format!("Review changes against {}", args.base),
            args.profile.as_deref(),
            None,
            None,
            None,
            None,
            args.model.as_deref(),
            args.temperature,
            args.max_output_tokens,
            args.json,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn render_server_prompt_command(
        &self,
        workspace: Option<&Path>,
        prompt: &str,
        title: String,
        profile: Option<&str>,
        setup: Option<agena_api::commands::SessionSetupTrigger>,
        worktree: Option<agena_domain::SessionWorktreeRequest>,
        team_name: Option<String>,
        task_list_id: Option<String>,
        model: Option<&str>,
        temperature: Option<f32>,
        max_output_tokens: Option<u32>,
        json: bool,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, workspace).await?;
        let options = server
            .run_options(model, temperature, max_output_tokens)
            .await?;
        let session = server
            .client
            .create_session_with_options(agena_api::commands::CreateSessionParams {
                workspace_id: server.workspace_id,
                title,
                parent_id: None,
                auto_title: true,
                profile: profile.map(str::to_owned),
                prompts: None,
                setup,
                worktree,
                team_name,
                task_list_id,
                external_agent: None,
            })
            .await
            .map_err(|error| client_error("failed to create session through server", error))?;
        let mut execution = server
            .client
            .submit_message(SubmitRunParams {
                session_id: session.id,
                options,
                document: agena_domain::ComposerDocument(vec![agena_domain::ComposerNode::Text {
                    text: prompt.to_owned(),
                }]),
                prompt_command: None,
                literal_leading_slash: false,
            })
            .await
            .map_err(|error| client_error("failed to submit run through server", error))?;
        // Submission acknowledges the committed command while its execution
        // continues on the server. One-shot commands print the settled reply.
        while execution.session.state.is_running() && !execution.session.state.is_attention() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            execution = server
                .client
                .get_session_state(session.id)
                .await
                .map_err(|error| client_error("failed to read run state from server", error))?;
        }
        if execution.session.state.is_attention() {
            return Err(AppError::Config(
                "command requires session interaction or recovery".to_owned(),
            ));
        }
        execution.parts = server
            .client
            .session_all_parts(session.id)
            .await
            .map_err(|error| {
                client_error("failed to read completed run parts from server", error)
            })?;
        let run_id = execution
            .parts
            .iter()
            .rev()
            .find(|part| part.is_message_boundary() && part.role == "assistant")
            .map(|part| part.part_id);
        let mut bodies = Vec::new();
        for part in execution
            .parts
            .iter()
            .filter(|part| part.kind == "text" && part.role == "assistant" && part.run_id == run_id)
        {
            bodies.push(complete_part_text(&server.client, session.id, part).await?);
        }
        let text = bodies.join("\n");
        if json {
            render_serialized(
                OutputFormat::Json,
                &ExecOutput {
                    session: session_detail(&execution),
                    text,
                },
            )
        } else {
            Ok(text)
        }
    }

    pub(super) async fn render_server_fork_command(
        &self,
        args: ForkArgs,
    ) -> Result<String, AppError> {
        let server = ServerSessionClient::connect(self, None).await?;
        let result = server
            .client
            .command(Command::ForkSession(ForkSessionParams {
                conversation_mode: None,
                session_id: args.session_id,
                at_message_id: args.at_message,
                title: args.title,
                expected_version: None,
            }))
            .await
            .map_err(|error| client_error("failed to fork session through server", error))?;
        let execution = expect_execution(result, "session-fork")?;
        render_serialized(
            args.format,
            &SessionForkOutput {
                source_session_id: args.session_id,
                forked: session_detail(&execution),
            },
        )
    }
}

fn auth_summary_from_resource(provider: AuthProviderResource) -> Result<AuthSummary, AppError> {
    if provider.provider_id.is_empty() {
        return Err(AppError::Internal(
            "server returned an auth provider without an id".to_owned(),
        ));
    }
    Ok(AuthSummary {
        provider_id: provider.provider_id,
        kind: match provider.credential_type {
            Some(AuthCredentialType::Api) => "api",
            Some(AuthCredentialType::Oauth) => "oauth",
            Some(AuthCredentialType::WellKnown) => "well_known",
            None => "none",
        }
        .to_owned(),
        account_id: provider.account_id,
        enterprise_url: provider.enterprise_url,
        username: provider.username,
        display_name: provider.display_name,
        email: provider.email,
        issuer: provider.credential_issuer.map(|issuer| {
            match issuer {
                AuthCredentialIssuerResource::OpenaiChatgpt => "openai_chatgpt",
                AuthCredentialIssuerResource::GithubCopilot => "github_copilot",
                AuthCredentialIssuerResource::Gitlab => "gitlab",
                AuthCredentialIssuerResource::GoogleAdc => "google_adc",
                AuthCredentialIssuerResource::SapAiCore => "sap_ai_core",
            }
            .to_owned()
        }),
        expires_at_ms: provider
            .expires_at
            .map(|timestamp| timestamp.timestamp_millis()),
    })
}

async fn server_providers(client: &AgenaClient) -> Result<Vec<ProviderSummaryResource>, AppError> {
    let response = client
        .query(Query::ListProviders)
        .await
        .map_err(|error| client_error("failed to read the server's provider catalog", error))?;
    let QueryResult::Providers(providers) = response else {
        return Err(AppError::Internal(
            "server returned the wrong provider-list result".to_owned(),
        ));
    };
    Ok(providers)
}

async fn server_provider_models(
    client: &AgenaClient,
    provider_id: &str,
) -> Result<agena_api::resource::ProviderModelsResponse, AppError> {
    let response = client
        .query(Query::ListProviderModels(
            agena_api::queries::ListProviderModelsParams {
                provider_id: provider_id.to_owned(),
            },
        ))
        .await
        .map_err(|error| client_error("failed to read provider models from server", error))?;
    let QueryResult::ProviderModels(models) = response else {
        return Err(AppError::Internal(
            "server returned the wrong provider-model result".to_owned(),
        ));
    };
    Ok(models)
}

fn resolve_provider_model_target(
    providers: &[ProviderSummaryResource],
    target: &str,
    model: Option<&str>,
) -> Result<WireModelRef, AppError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(AppError::Config(
            "provider or model reference cannot be empty".to_owned(),
        ));
    }
    if target.contains('/') {
        if model.is_some_and(|model| !model.trim().is_empty()) {
            return Err(AppError::Config(format!(
                "model reference `{target}` already includes a model; omit --model"
            )));
        }
        return resolve_model_target(providers, target);
    }
    let provider = providers
        .iter()
        .find(|provider| provider.provider_id == target)
        .ok_or_else(|| AppError::Config(format!("provider not found: {target}")))?;
    let model_id = model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .ok_or_else(|| {
            AppError::Config(format!(
                "model is required for provider `{target}`; pass --model explicitly"
            ))
        })?
        .to_owned();
    Ok(WireModelRef {
        provider_id: provider.provider_id.clone(),
        adapter_id: None,
        model_id,
    })
}

fn permission_rule_params(
    server: &ServerSessionClient,
    args: PermissionsWriteArgs,
) -> Result<UpsertPermissionRuleParams, AppError> {
    if matches!(args.scope, PermissionScopeArg::Session) && args.session_id.is_none() {
        return Err(AppError::Config(
            "session scope requires --session-id".to_owned(),
        ));
    }
    let action_key = args
        .action_key
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let tool_name = args
        .tool_name
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let network_target = args
        .network_target
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let network_host = args
        .network_host
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let path_access_kind = args
        .path_access_kind
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let target_path = args
        .target_path
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let subject_kind = if action_key.is_some() {
        None
    } else if tool_name.is_some() {
        Some("tool".to_owned())
    } else if network_target.is_some() || network_host.is_some() {
        Some("network_access".to_owned())
    } else if path_access_kind.is_some() && target_path.is_some() {
        Some("path_access".to_owned())
    } else {
        return Err(AppError::Config(
            "permission rule requires either --action-key, --tool-name, network fields, or both --path-access-kind and --target-path"
                .to_owned(),
        ));
    };
    let workspace_root = args
        .workspace_root
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            (subject_kind.as_deref() == Some("path_access"))
                .then(|| server.workspace_root.to_string_lossy().into_owned())
        });
    Ok(UpsertPermissionRuleParams {
        action_key,
        subject_kind,
        tool_name,
        qualifier: args
            .qualifier
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        path_access_kind,
        workspace_root,
        target_path,
        network_target,
        network_host,
        network_port: args.network_port,
        scope: Some(permission_scope_name(args.scope).to_owned()),
        workspace_id: None,
        session_id: args.session_id,
        mode: permission_mode(args.rule_mode),
    })
}

const fn permission_mode(mode: PermissionModeArg) -> WirePermissionMode {
    match mode {
        PermissionModeArg::Allow => WirePermissionMode::Allow,
        PermissionModeArg::Auto => WirePermissionMode::Auto,
        PermissionModeArg::Ask => WirePermissionMode::Ask,
        PermissionModeArg::Deny => WirePermissionMode::Deny,
    }
}

const fn permission_scope_name(scope: PermissionScopeArg) -> &'static str {
    match scope {
        PermissionScopeArg::Session => "session",
        PermissionScopeArg::Workspace => "workspace",
        PermissionScopeArg::Global => "global",
    }
}

const fn permission_scope(scope: PermissionScopeArg) -> WirePermissionScope {
    match scope {
        PermissionScopeArg::Session => WirePermissionScope::Session,
        PermissionScopeArg::Workspace => WirePermissionScope::Workspace,
        PermissionScopeArg::Global => WirePermissionScope::Global,
    }
}

const fn permission_reply_kind(kind: PermissionReplyKindArg) -> WirePermissionReplyKind {
    match kind {
        PermissionReplyKindArg::AllowOnce => WirePermissionReplyKind::AllowOnce,
        PermissionReplyKindArg::AllowAlways => WirePermissionReplyKind::AllowAlways,
        PermissionReplyKindArg::DenyOnce => WirePermissionReplyKind::DenyOnce,
        PermissionReplyKindArg::DenyAlways => WirePermissionReplyKind::DenyAlways,
    }
}

const MCP_PLUGIN_SETTINGS_PATH: &str = r#"plugins.list."agena.mcp""#;

fn effective_mcp_connection<'a>(
    catalog: &'a McpConnectionCatalog,
    name: &str,
) -> Result<&'a McpConnectionSummary, AppError> {
    catalog
        .connections
        .iter()
        .find(|entry| entry.name == name && entry.effective)
        .ok_or_else(|| AppError::Config(format!("MCP server not configured: {name}")))
}

fn mcp_catalog_output(catalog: McpConnectionCatalog) -> Result<serde_json::Value, AppError> {
    let servers = catalog
        .connections
        .into_iter()
        .map(|summary| {
            let connected = summary.state == "connected";
            let mut value = serde_json::to_value(summary)?;
            value["connected"] = serde_json::Value::Bool(connected);
            Ok(value)
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    Ok(
        serde_json::json!({"servers":servers,"bridge_enabled":catalog.bridge_enabled,"workspace_root":catalog.workspace_root}),
    )
}

fn mcp_detail_output(detail: McpConnectionDetail) -> Result<serde_json::Value, AppError> {
    let connected = detail.summary.state == "connected";
    let mut value = serde_json::to_value(detail)?;
    value["connected"] = serde_json::Value::Bool(connected);
    Ok(value)
}

fn redact_mcp_settings_edit(response: &mut serde_json::Value) {
    for field in ["previous", "current"] {
        if let Some(servers) = response
            .get_mut(field)
            .and_then(|record| record.pointer_mut("/settings/servers"))
            .and_then(serde_json::Value::as_object_mut)
        {
            for config in servers.values_mut() {
                *config = agena_runtime::mcp_connections::redact_connection_config(config).0;
            }
        }
    }
}

enum McpConfigMutation {
    Add {
        server: String,
        config: serde_json::Value,
        force: bool,
    },
    Remove {
        server: String,
    },
    SetEnabled(bool),
}

const fn mcp_config_layer_name(layer: McpConfigLayerArg) -> &'static str {
    match layer {
        McpConfigLayerArg::Global => "global",
        McpConfigLayerArg::Workspace => "workspace",
    }
}

fn mcp_server_config_value(args: &McpAddArgs) -> Result<serde_json::Value, AppError> {
    let value = match (args.url.as_deref(), args.command.as_deref()) {
        (Some(url), None) => {
            if !args.args.is_empty() || !args.env.is_empty() || args.cwd.is_some() {
                return Err(AppError::Config(
                    "--arg, --env, and --cwd are valid only with --command".to_owned(),
                ));
            }
            let url = url::Url::parse(url.trim())
                .map_err(|error| AppError::Config(format!("invalid MCP HTTP URL: {error}")))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(AppError::Config(
                    "MCP HTTP URL must use http or https".to_owned(),
                ));
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err(AppError::Config(
                    "MCP HTTP URL must not embed credentials; use --auth bearer-from-env or a configured MCP client credential store"
                        .to_owned(),
                ));
            }
            let headers = parse_mcp_key_value_pairs(&args.headers, "--header")?;
            if headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization"))
            {
                return Err(AppError::Config(
                    "Authorization headers are not accepted by mcp add; use --auth bearer-from-store or --auth bearer-from-env"
                        .to_owned(),
                ));
            }
            let auth = match args.auth {
                McpHttpAuthArg::None => {
                    if args.auth_env.is_some() {
                        return Err(AppError::Config(
                            "--auth-env requires --auth bearer-from-env".to_owned(),
                        ));
                    }
                    None
                }
                McpHttpAuthArg::BearerFromStore => {
                    if args.auth_env.is_some() {
                        return Err(AppError::Config(
                            "--auth-env is only valid with --auth bearer-from-env".to_owned(),
                        ));
                    }
                    Some(serde_json::json!({ "kind": "bearer_from_store" }))
                }
                McpHttpAuthArg::BearerFromEnv => {
                    let env = args
                        .auth_env
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            AppError::Config(
                                "--auth bearer-from-env requires --auth-env NAME".to_owned(),
                            )
                        })?;
                    Some(serde_json::json!({
                        "kind": "bearer_from_env",
                        "env": env,
                    }))
                }
                McpHttpAuthArg::OAuth => {
                    if args.auth_env.is_some() {
                        return Err(AppError::Config(
                            "--auth-env is not valid with --auth oauth".to_owned(),
                        ));
                    }
                    let scopes = args
                        .scopes
                        .iter()
                        .map(|scope| scope.trim())
                        .filter(|scope| !scope.is_empty())
                        .collect::<Vec<_>>();
                    Some(serde_json::json!({ "kind": "o_auth", "scopes": scopes }))
                }
            };
            if !matches!(args.auth, McpHttpAuthArg::OAuth) && !args.scopes.is_empty() {
                return Err(AppError::Config("--scope requires --auth oauth".to_owned()));
            }
            let mut value = serde_json::json!({
                "transport": "http",
                "endpoint": {
                    "url": url.to_string(),
                    "headers": headers,
                },
            });
            if !args.include_tools.is_empty() || !args.exclude_tools.is_empty() {
                value
                    .as_object_mut()
                    .expect("MCP HTTP config is an object")
                    .insert(
                        "tools".to_owned(),
                        serde_json::json!({
                            "include": args.include_tools,
                            "exclude": args.exclude_tools,
                        }),
                    );
            }
            if let Some(auth) = auth {
                value
                    .as_object_mut()
                    .expect("MCP HTTP config is an object")
                    .insert("auth".to_owned(), auth);
            }
            Ok(value)
        }
        (None, Some(command)) => {
            if !args.headers.is_empty()
                || !matches!(args.auth, McpHttpAuthArg::None)
                || !args.scopes.is_empty()
                || args.auth_env.is_some()
            {
                return Err(AppError::Config(
                    "--header, --auth, --scope, and --auth-env are valid only with --url"
                        .to_owned(),
                ));
            }
            let command = command.trim();
            if command.is_empty() {
                return Err(AppError::Config(
                    "MCP stdio command must not be empty".to_owned(),
                ));
            }
            let env = parse_mcp_key_value_pairs(&args.env, "--env")?;
            Ok(serde_json::json!({
                "transport": "stdio",
                "process": {
                    "command": command,
                    "args": args.args,
                    "env": env,
                    "cwd": args.cwd,
                },
                "tools": {"include":args.include_tools,"exclude":args.exclude_tools},
            }))
        }
        (Some(_), Some(_)) | (None, None) => Err(AppError::Config(
            "mcp add requires exactly one of --url or --command".to_owned(),
        )),
    }?;
    let name = normalized_mcp_server_name(&args.server)?;
    let config = agena_runtime::mcp_connections::validate_connection(&name, value)
        .map_err(|error| AppError::Config(error.message))?;
    serde_json::to_value(config).map_err(AppError::from)
}

fn parse_mcp_key_value_pairs(
    pairs: &[String],
    option_name: &str,
) -> Result<BTreeMap<String, String>, AppError> {
    let mut values = BTreeMap::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| AppError::Config(format!("{option_name} requires KEY=VALUE")))?;
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Config(format!(
                "{option_name} key must not be empty"
            )));
        }
        if values.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err(AppError::Config(format!(
                "{option_name} contains duplicate key `{name}`"
            )));
        }
    }
    Ok(values)
}

fn mcp_plugin_record(
    current: serde_json::Value,
    inherited_enabled: bool,
) -> Result<serde_json::Map<String, serde_json::Value>, AppError> {
    let mut record = match current {
        serde_json::Value::Null => serde_json::json!({
            "enabled": inherited_enabled,
            "package": { "kind": "static" },
            "settings": {},
        })
        .as_object()
        .expect("MCP default plugin record is an object")
        .clone(),
        serde_json::Value::Object(record) => record,
        _ => {
            return Err(AppError::Config(
                "plugins.list.\"agena.mcp\" must be an object".to_owned(),
            ));
        }
    };

    match record.get("package") {
        Some(serde_json::Value::Object(package))
            if package.get("kind").and_then(serde_json::Value::as_str) == Some("static") => {}
        Some(_) => {
            return Err(AppError::Config(
                "plugins.list.\"agena.mcp\" must retain package.kind=static".to_owned(),
            ));
        }
        None => {
            record.insert(
                "package".to_owned(),
                serde_json::json!({ "kind": "static" }),
            );
        }
    }
    match record.get_mut("settings") {
        Some(value) if value.is_null() => *value = serde_json::Value::Object(Default::default()),
        Some(serde_json::Value::Object(_)) => {}
        Some(_) => {
            return Err(AppError::Config(
                "plugins.list.\"agena.mcp\".settings must be an object".to_owned(),
            ));
        }
        None => {
            record.insert(
                "settings".to_owned(),
                serde_json::Value::Object(Default::default()),
            );
        }
    }
    Ok(record)
}

fn apply_mcp_config_mutation(
    record: &mut serde_json::Map<String, serde_json::Value>,
    mutation: McpConfigMutation,
) -> Result<(), AppError> {
    match mutation {
        McpConfigMutation::SetEnabled(enabled) => {
            record.insert("enabled".to_owned(), serde_json::Value::Bool(enabled));
        }
        McpConfigMutation::Add {
            server,
            config,
            force,
        } => {
            let servers = mcp_servers_mut(record)?;
            if servers.contains_key(server.as_str()) && !force {
                return Err(AppError::Config(format!(
                    "MCP server `{server}` already exists; pass --force to replace it"
                )));
            }
            servers.insert(server, config);
        }
        McpConfigMutation::Remove { server } => {
            let servers = mcp_servers_mut(record)?;
            if servers.remove(server.as_str()).is_none() {
                return Err(AppError::Config(format!(
                    "MCP server not configured in the selected layer: {server}"
                )));
            }
        }
    }
    Ok(())
}

fn mcp_servers_mut(
    record: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<&mut serde_json::Map<String, serde_json::Value>, AppError> {
    let config = record
        .get_mut("settings")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| AppError::Config("MCP plugin config must be an object".to_owned()))?;
    let servers = config
        .entry("servers".to_owned())
        .or_insert_with(|| serde_json::Value::Object(Default::default()));
    if servers.is_null() {
        *servers = serde_json::Value::Object(Default::default());
    }
    servers
        .as_object_mut()
        .ok_or_else(|| AppError::Config("MCP servers must be an object".to_owned()))
}

async fn complete_part_text(
    client: &AgenaClient,
    session_id: i64,
    part: &agena_api::part::PartResource,
) -> Result<String, AppError> {
    let mut text = Vec::new();
    client
        .write_part_text(session_id, part, &mut text)
        .await
        .map_err(|error| client_error("failed to read complete session content", error))?;
    String::from_utf8(text)
        .map_err(|error| AppError::Internal(format!("session text was not valid UTF-8: {error}")))
}

fn client_error(context: &str, error: ClientError) -> AppError {
    AppError::Config(format!("{context}: {}", error.operator_diagnostic()))
}

fn resolve_model_target(
    providers: &[ProviderSummaryResource],
    target: &str,
) -> Result<WireModelRef, AppError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(AppError::Config(
            "provider or model reference cannot be empty".to_owned(),
        ));
    }
    if let Some((provider_id, model_id)) = target.split_once('/') {
        if provider_id.trim().is_empty() || model_id.trim().is_empty() {
            return Err(AppError::Config(format!(
                "invalid model reference `{target}`; expected provider/model"
            )));
        }
        return Ok(WireModelRef {
            provider_id: provider_id.trim().to_owned(),
            adapter_id: None,
            model_id: model_id.trim().to_owned(),
        });
    }
    let provider = providers
        .iter()
        .find(|provider| provider.provider_id == target)
        .ok_or_else(|| AppError::Config(format!("provider not found: {target}")))?;
    let _ = provider;
    Err(AppError::Config(format!(
        "model is required for provider `{target}`; pass --model explicitly"
    )))
}

fn session_detail(execution: &SessionExecutionResource) -> SessionDetail {
    SessionDetail {
        id: execution.session.id,
        parent_id: execution.session.parent_id,
        workspace_id: execution.session.workspace_id,
        title: execution.session.title.clone(),
        version: execution.session.version,
        created_at: execution.session.created_at,
        updated_at: execution.session.updated_at,
        message_count: usize::try_from(execution.session.message_count).unwrap_or(usize::MAX),
        status: execution.session.state.workflow_state(),
        latest_event_seq: execution.latest_event_seq,
    }
}

fn expect_execution(
    result: CommandResult,
    operation: &str,
) -> Result<SessionExecutionResource, AppError> {
    let CommandResult::Execution(execution) = result else {
        return Err(AppError::Internal(format!(
            "server returned the wrong {operation} result"
        )));
    };
    Ok(execution)
}

#[cfg(test)]
mod mcp_tests;

#[cfg(test)]
mod auth_resource_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auth_summary_projection_keeps_cli_shape_and_excludes_credential_details() {
        let provider: AuthProviderResource = serde_json::from_value(json!({
            "provider_id":"fixture", "configured":true, "credential_present":true,
            "credential_type":"oauth", "credential_issuer":"github_copilot",
            "key_preview":"key...last", "expires_at":"1970-01-01T00:00:01.234Z",
            "account_id":"account", "enterprise_url":"https://github.example.test",
            "username":"fixture-user", "display_name":"Fixture User", "email":"user@example.test",
            "avatar_url":"https://example.test/avatar.png",
            "api_key_write_supported":false, "refresh_supported":true
        }))
        .unwrap();
        let summary = auth_summary_from_resource(provider).unwrap();
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({
                "provider_id":"fixture", "kind":"oauth", "issuer":"github_copilot",
                "account_id":"account", "enterprise_url":"https://github.example.test",
                "username":"fixture-user", "display_name":"Fixture User", "email":"user@example.test",
                "expires_at_ms":1234
            })
        );
    }

    #[test]
    fn auth_summary_projection_preserves_no_credential_and_missing_id_behaviors() {
        let mut provider: AuthProviderResource = serde_json::from_value(json!({
            "provider_id":"fixture", "configured":true, "credential_present":false,
            "api_key_write_supported":true, "refresh_supported":false
        }))
        .unwrap();
        let summary = auth_summary_from_resource(provider.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({"provider_id":"fixture","kind":"none"})
        );
        provider.provider_id.clear();
        assert!(matches!(
            auth_summary_from_resource(provider),
            Err(AppError::Internal(message)) if message == "server returned an auth provider without an id"
        ));
    }
}
