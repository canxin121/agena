use super::{
    AgenaCli, AgenaCommand, AppError, ApplyArgs, AuthCommand, CommitArgs, CompletionArgs,
    ConfigCommand, ContinueArgs, CostArgs, DebugCommand, DiagnosticsArgs, ExecArgs, ForkArgs,
    GitArgs, InspectArgs, LoginArgs, LogoutArgs, McpCommand, McpGetArgs, McpServerArgs,
    McpStatusArgs, McpSubcommand, MemoryCommand, OutputFormat, PermissionsArgs, PluginCommand,
    PluginReleaseSubcommand, PluginSubcommand, PluginTemplateArg, PrArgs, ProviderCommand,
    ResumeArgs, ReviewArgs, SessionsCommand, UsageArgs, normalized_mcp_server_name,
    render_completion_command, render_plugin_validate_output, validate_plugin_target,
};
impl AgenaCli {
    pub async fn run_command(self) -> Result<(), AppError> {
        match self.command.clone() {
            Some(AgenaCommand::RpcServer(_))
            | Some(AgenaCommand::Server(_))
            | Some(AgenaCommand::Tui(_))
            | None => {
                unreachable!("top-level launch mode must be selected before command dispatch")
            }
            Some(AgenaCommand::Apply(args)) => self.run_apply(args).await,
            Some(AgenaCommand::Auth(command)) => self.run_auth(command).await,
            Some(AgenaCommand::Completion(args)) => self.run_completion(args),
            Some(AgenaCommand::Config(command)) => self.run_config(command).await,
            Some(AgenaCommand::Continue(args)) => self.run_continue(args).await,
            Some(AgenaCommand::Commit(args)) => self.run_commit(args).await,
            Some(AgenaCommand::Pr(args)) => self.run_pr(args).await,
            Some(AgenaCommand::Debug(command)) => self.run_debug(command).await,
            Some(AgenaCommand::Diagnostics(args)) => self.run_diagnostics(args).await,
            Some(AgenaCommand::Exec(args)) => self.run_exec(args).await,
            Some(AgenaCommand::Fork(args)) => self.run_fork(args).await,
            Some(AgenaCommand::Cost(args)) => self.run_cost(args).await,
            Some(AgenaCommand::Usage(args)) => self.run_usage(args).await,
            Some(AgenaCommand::Git(args)) => self.run_git(args).await,
            Some(AgenaCommand::Inspect(args)) => self.run_inspect(args),
            Some(AgenaCommand::Login(args)) => self.run_login(args).await,
            Some(AgenaCommand::Logout(args)) => self.run_logout(args).await,
            Some(AgenaCommand::Memory(command)) => self.run_memory(command).await,
            Some(AgenaCommand::Mcp(command)) => self.run_mcp(command).await,
            Some(AgenaCommand::McpServer(args)) => self.run_mcp_server(args).await,
            Some(AgenaCommand::Permissions(args)) => self.run_permissions(args).await,
            Some(AgenaCommand::Provider(command)) => self.run_provider(command).await,
            Some(AgenaCommand::Plugin(command)) => self.run_plugin(command).await,
            Some(AgenaCommand::Prompts(command)) => self.run_prompts(command).await,
            Some(AgenaCommand::Resume(args)) => self.run_resume(args).await,
            Some(AgenaCommand::Review(args)) => self.run_review(args).await,
            Some(AgenaCommand::Sessions(command)) => self.run_sessions(command).await,
        }
    }

    pub(super) async fn run_apply(self, args: ApplyArgs) -> Result<(), AppError> {
        let output = self.render_server_apply_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) fn run_inspect(self, args: InspectArgs) -> Result<(), AppError> {
        if args.identity_snapshot {
            print!(
                "{}",
                agena_bundled_plugins::bundled_capability_identity_snapshot_json()
            );
            return Ok(());
        }
        if args.tools_reference {
            print!(
                "{}",
                agena_bundled_plugins::bundled_tools_markdown_reference()
            );
            return Ok(());
        }
        let manifest = agena_bundled_plugins::bundled_capability_manifest();
        println!(
            "{}",
            serde_json::to_string_pretty(&manifest).map_err(|error| AppError::Config(format!(
                "serialize capability manifest: {error}"
            )))?
        );
        Ok(())
    }

    pub(super) async fn run_plugin(self, command: PluginCommand) -> Result<(), AppError> {
        use agena_plugin_marketplace::{
            AssembleReleaseRequest, PackagePluginRequest, PluginReleaseSource, PluginTemplateKind,
            ScaffoldPluginRequest, assemble_release, current_target_triple,
            generate_plugin_lockfile, package_plugin, scaffold_plugin,
        };

        if let PluginSubcommand::Install(args) = &command.command {
            if super::cli_agent_plugins::is_agent_source(&args.spec) {
                return super::cli_agent_plugins::install(args.clone()).await;
            }
            super::cli_agent_plugins::reject_agent_options(args)?;
        }
        if matches!(
            &command.command,
            PluginSubcommand::Install(_)
                | PluginSubcommand::Uninstall(_)
                | PluginSubcommand::ListInstalled
                | PluginSubcommand::Sync(_)
                | PluginSubcommand::Search(_)
                | PluginSubcommand::Upgrade(_)
                | PluginSubcommand::Outdated
        ) {
            return tokio::task::spawn_blocking(move || {
                run_plugin_marketplace_lifecycle(command.command)
            })
            .await
            .map_err(|error| {
                AppError::Internal(format!("plugin marketplace task join failed: {error}"))
            })?;
        }

        match command.command {
            PluginSubcommand::Status(args) => {
                println!("{}", self.render_server_plugin_status(args).await?);
                Ok(())
            }
            PluginSubcommand::Inspect(args) => {
                println!("{}", self.render_server_plugin_inspect(args).await?);
                Ok(())
            }
            PluginSubcommand::Settings(args) => {
                println!("{}", self.render_server_plugin_settings(args).await?);
                Ok(())
            }
            PluginSubcommand::Runtime(args) => {
                println!("{}", self.render_server_plugin_runtime(args).await?);
                Ok(())
            }
            PluginSubcommand::Architecture(args) => {
                println!("{}", self.render_server_plugin_architecture(args).await?);
                Ok(())
            }
            PluginSubcommand::Logs(args) => {
                println!("{}", self.render_server_plugin_logs(args).await?);
                Ok(())
            }
            PluginSubcommand::Validate(args) => {
                let output = validate_plugin_target(args.path.as_path(), args.strict)?;
                let has_errors = !output.errors.is_empty();
                println!("{}", render_plugin_validate_output(args.format, &output)?);
                if has_errors {
                    return Err(AppError::Config(format!(
                        "plugin validation failed with {} error(s)",
                        output.errors.len()
                    )));
                }
                Ok(())
            }
            PluginSubcommand::Init(args) => {
                let skip_lockfile = args.skip_lockfile;
                let short_name = args
                    .id
                    .split_once('.')
                    .map(|(_, name)| name)
                    .unwrap_or(args.id.as_str());
                let crate_name = args
                    .crate_name
                    .unwrap_or_else(|| format!("agena-plugin-{}", short_name.replace('_', "-")));
                let display_name = args
                    .name
                    .unwrap_or_else(|| humanize_plugin_name(short_name));
                let kind = match args.kind {
                    PluginTemplateArg::Stdio => PluginTemplateKind::Stdio,
                    PluginTemplateArg::Cdylib => PluginTemplateKind::Cdylib,
                };
                scaffold_plugin(ScaffoldPluginRequest {
                    destination: args.path.clone(),
                    plugin_id: args.id,
                    crate_name,
                    display_name,
                    description: args.description,
                    author: args.author,
                    repository: args.repository,
                    kind,
                    force: args.force,
                })
                .map_err(|error| AppError::config_error(&error))?;
                if !skip_lockfile {
                    generate_plugin_lockfile(&args.path)
                        .map_err(|error| AppError::config_error(&error))?;
                }
                println!("Created Agena plugin repository at {}", args.path.display());
                println!("Next: agena plugin validate .");
                Ok(())
            }
            PluginSubcommand::Package(args) => {
                let outcome = package_plugin(PackagePluginRequest {
                    manifest_path: args.manifest,
                    artifact_path: args.artifact,
                    target: args
                        .target
                        .unwrap_or_else(|| current_target_triple().to_string()),
                    output_dir: args.output,
                })
                .map_err(|error| AppError::config_error(&error))?;
                println!(
                    "Packaged {} v{} for {}\narchive: {}\nfragment: {}\nsha256: {}",
                    outcome.plugin_id,
                    outcome.version,
                    outcome.target,
                    outcome.archive_path.display(),
                    outcome.fragment_path.display(),
                    outcome.sha256
                );
                Ok(())
            }
            PluginSubcommand::Release(operation) => match operation.command {
                PluginReleaseSubcommand::Assemble(args) => {
                    let source = args
                        .github_repository
                        .map(|repository| PluginReleaseSource {
                            repository,
                            tag: args.github_tag.expect("clap requires github_tag"),
                            commit: args.github_commit.expect("clap requires github_commit"),
                            workflow_run_url: args.github_workflow_run_url,
                        });
                    let outcome = assemble_release(AssembleReleaseRequest {
                        fragments_dir: args.fragments,
                        output_dir: args.output,
                        base_url: args.base_url,
                        expected_version: args.expected_version,
                        source,
                    })
                    .map_err(|error| AppError::config_error(&error))?;
                    println!(
                        "Assembled {} artifact(s) into {}",
                        outcome.artifact_count,
                        outcome.release_manifest_path.display()
                    );
                    Ok(())
                }
            },
            PluginSubcommand::Install(_)
            | PluginSubcommand::Uninstall(_)
            | PluginSubcommand::ListInstalled
            | PluginSubcommand::Sync(_)
            | PluginSubcommand::Search(_)
            | PluginSubcommand::Upgrade(_)
            | PluginSubcommand::Outdated => {
                unreachable!("marketplace lifecycle commands are dispatched through spawn_blocking")
            }
        }
    }

    pub(super) async fn run_auth(self, command: AuthCommand) -> Result<(), AppError> {
        let output = self.render_server_auth_command(command).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_login(self, args: LoginArgs) -> Result<(), AppError> {
        self.run_server_login(args).await
    }

    pub(super) async fn run_logout(self, args: LogoutArgs) -> Result<(), AppError> {
        self.run_server_logout(args).await
    }

    pub(super) async fn run_provider(self, command: ProviderCommand) -> Result<(), AppError> {
        let output = self.render_server_provider_command(command).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_memory(self, command: MemoryCommand) -> Result<(), AppError> {
        let output = self.render_server_memory_command(command).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_sessions(self, command: SessionsCommand) -> Result<(), AppError> {
        self.run_server_sessions_command(command).await
    }

    pub(super) async fn run_resume(self, args: ResumeArgs) -> Result<(), AppError> {
        let output = self.render_server_resume_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_continue(self, args: ContinueArgs) -> Result<(), AppError> {
        let output = self.render_server_continue_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) fn run_completion(self, args: CompletionArgs) -> Result<(), AppError> {
        print!("{}", render_completion_command(args)?);
        Ok(())
    }

    pub(super) async fn run_cost(self, args: CostArgs) -> Result<(), AppError> {
        let output = self.render_server_cost_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_usage(self, args: UsageArgs) -> Result<(), AppError> {
        let output = self.render_server_usage_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_permissions(self, args: PermissionsArgs) -> Result<(), AppError> {
        let output = self.render_server_permissions_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_git(self, args: GitArgs) -> Result<(), AppError> {
        let output = self.render_server_git_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_commit(self, args: CommitArgs) -> Result<(), AppError> {
        let output = self.render_server_commit_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_pr(self, args: PrArgs) -> Result<(), AppError> {
        let output = self.render_server_pr_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_debug(self, command: DebugCommand) -> Result<(), AppError> {
        let output = self.render_server_debug_command(command).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_diagnostics(self, args: DiagnosticsArgs) -> Result<(), AppError> {
        let output = self.render_server_diagnostics_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_exec(self, args: ExecArgs) -> Result<(), AppError> {
        let output = self.render_server_exec_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_fork(self, args: ForkArgs) -> Result<(), AppError> {
        let output = self.render_server_fork_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_mcp_server(self, args: McpServerArgs) -> Result<(), AppError> {
        let backend = self.server_mcp_backend(args).await?;
        agena_mcp_server::serve_tools_stdio(backend)
            .await
            .map_err(|error| AppError::config_error(&error))
    }

    pub(super) async fn run_mcp(self, command: McpCommand) -> Result<(), AppError> {
        match command
            .command
            .unwrap_or(McpSubcommand::Status(McpStatusArgs {
                format: OutputFormat::Json,
            })) {
            McpSubcommand::Status(args) | McpSubcommand::List(args) => {
                self.run_mcp_status(args, None).await
            }
            McpSubcommand::Get(args) => self.run_mcp_get(args).await,
            McpSubcommand::Add(args) => {
                println!("{}", self.render_server_mcp_add(*args).await?);
                Ok(())
            }
            McpSubcommand::Remove(args) => {
                println!("{}", self.render_server_mcp_remove(args).await?);
                Ok(())
            }
            McpSubcommand::Enable(args) => {
                println!("{}", self.render_server_mcp_toggle(args, true).await?);
                Ok(())
            }
            McpSubcommand::Disable(args) => {
                println!("{}", self.render_server_mcp_toggle(args, false).await?);
                Ok(())
            }
            McpSubcommand::Reconnect(args) => {
                println!("{}", self.render_server_mcp_reconnect(args).await?);
                Ok(())
            }
        }
    }

    async fn run_mcp_status(
        self,
        args: McpStatusArgs,
        server: Option<String>,
    ) -> Result<(), AppError> {
        let output = self.render_server_mcp_status(args, server).await?;
        println!("{output}");
        Ok(())
    }

    async fn run_mcp_get(self, args: McpGetArgs) -> Result<(), AppError> {
        let server = normalized_mcp_server_name(args.server.as_str())?;
        self.run_mcp_status(
            McpStatusArgs {
                format: args.format,
            },
            Some(server),
        )
        .await
    }

    pub(super) async fn run_review(self, args: ReviewArgs) -> Result<(), AppError> {
        let output = self.render_server_review_command(args).await?;
        println!("{output}");
        Ok(())
    }

    pub(super) async fn run_config(self, command: ConfigCommand) -> Result<(), AppError> {
        println!("{}", self.render_server_config_command(command).await?);
        Ok(())
    }
}

fn run_plugin_marketplace_lifecycle(command: PluginSubcommand) -> Result<(), AppError> {
    use agena_plugin_marketplace::{
        DEFAULT_MARKETPLACE_SOURCE, InstallRequest, MarketplaceCache, MarketplaceClient,
        PluginInstallLocator, RegistrySpec, default_cache_root, parse_plugin_install_locator,
        trusted_keys_from_config,
    };

    let cache = MarketplaceCache::new(default_cache_root());
    let config_path = agena_runtime::default_config_path(&agena_runtime::ProcessEnvironment);
    let trusted_keys =
        trusted_keys_from_config(&config_path).map_err(|error| AppError::config_error(&error))?;
    let client = MarketplaceClient::new(cache, trusted_keys);

    match command {
        PluginSubcommand::Install(args) => {
            let locator = parse_plugin_install_locator(args.spec.as_str())
                .map_err(|error| AppError::config_error(&error))?;
            let (registry, plugin_id, version) = match (args.registry.as_deref(), locator) {
                (Some(source), PluginInstallLocator::Marketplace { plugin_id, version }) => (
                    RegistrySpec::from_source(
                        args.registry_id.clone(),
                        source,
                        args.require_signature,
                    )
                    .map_err(|error| AppError::config_error(&error))?,
                    plugin_id,
                    version,
                ),
                (Some(_), PluginInstallLocator::GitHubRelease { .. }) => {
                    return Err(AppError::Config(
                        "do not combine a direct GitHub repository install with --registry"
                            .to_string(),
                    ));
                }
                (None, PluginInstallLocator::GitHubRelease { repository, tag }) => {
                    let registry = RegistrySpec::github_release(
                        repository,
                        tag.as_deref(),
                        args.require_signature,
                    )
                    .map_err(|error| AppError::config_error(&error))?;
                    let index = client
                        .registry(registry.clone())
                        .fetch_index(args.refresh)
                        .map_err(|error| AppError::config_error(&error))?;
                    let plugin_id = single_release_plugin_id(&index)?;
                    (registry, plugin_id, None)
                }
                (None, PluginInstallLocator::Marketplace { plugin_id, version }) => (
                    RegistrySpec::from_source(
                        "official",
                        DEFAULT_MARKETPLACE_SOURCE,
                        args.require_signature,
                    )
                    .map_err(|error| AppError::config_error(&error))?,
                    plugin_id,
                    version,
                ),
            };
            let outcome = client
                .install(InstallRequest {
                    registry,
                    plugin_id,
                    version,
                    config_path,
                    force: args.force,
                    dry_run: args.dry_run,
                    allow_unverified: args.allow_unverified,
                    refresh_index: args.refresh,
                })
                .map_err(|error| AppError::config_error(&error))?;
            if outcome.dry_run {
                println!(
                    "DRY-RUN: would install {} v{} ({}) into {}",
                    outcome.plugin_id,
                    outcome.version,
                    outcome.kind,
                    outcome.config_path.display()
                );
            } else {
                println!(
                    "Installed {} v{} ({}) to {}",
                    outcome.plugin_id,
                    outcome.version,
                    outcome.kind,
                    outcome.artifact_path.display()
                );
            }
            Ok(())
        }
        PluginSubcommand::Uninstall(args) => {
            let removed =
                super::cli_agent_plugins::uninstall(&config_path, &args.plugin_id, args.cascade)
                    .map_err(|error| AppError::config_error(&error))?;
            if !removed.is_empty() {
                for id in removed {
                    println!("Removed {id} from {}", config_path.display());
                }
                return Ok(());
            }
            let outcomes = client
                .uninstall_with(&args.plugin_id, args.cascade)
                .map_err(|error| AppError::config_error(&error))?;
            for outcome in outcomes {
                println!(
                    "Uninstalled {} v{} from {}",
                    outcome.plugin_id,
                    outcome.version,
                    outcome.config_path.display()
                );
            }
            Ok(())
        }
        PluginSubcommand::ListInstalled => {
            let records = client
                .list_installed()
                .map_err(|error| AppError::config_error(&error))?;
            let agent_plugins = super::cli_agent_plugins::list(&config_path)
                .map_err(|error| AppError::config_error(&error))?;
            if records.is_empty() && agent_plugins.is_empty() {
                println!("(no installed plugins)");
            }
            for record in records {
                println!(
                    "{} v{} ({}) -> {}",
                    record.plugin_id,
                    record.version,
                    record.kind,
                    record.binary_path.display()
                );
            }
            for entry in agent_plugins {
                println!("{} (agent plugin) -> {}", entry.id, entry.root.display());
            }
            Ok(())
        }
        PluginSubcommand::Sync(args) => {
            let registry = client.registry(
                RegistrySpec::from_source(args.registry_id, args.registry, false)
                    .map_err(|error| AppError::config_error(&error))?,
            );
            let index = registry
                .fetch_index(true)
                .map_err(|error| AppError::config_error(&error))?;
            println!(
                "registry index refreshed: {} plugin(s)",
                index.plugins.len()
            );
            Ok(())
        }
        PluginSubcommand::Search(args) => {
            if let Some(ecosystem) = args.ecosystem.as_deref() {
                let cwd =
                    std::env::current_dir().map_err(|error| AppError::config_error(&error))?;
                let result = agena_application::agent_packages::search(
                    &config_path,
                    &cwd,
                    ecosystem,
                    args.registry.as_deref(),
                    &args.query,
                )
                .map_err(|error| AppError::config_error(&error))?;
                if result.entries.is_empty() {
                    println!("(no matches)");
                }
                for entry in result.entries {
                    let Some(spec) = entry.install_spec else {
                        continue;
                    };
                    println!(
                        "{spec} — {}",
                        if entry.description.is_empty() {
                            &entry.name
                        } else {
                            &entry.description
                        }
                    );
                    if let Some(source) = entry.package_source.as_deref() {
                        println!("  Package source: {source}");
                    } else if ecosystem == "deepseek"
                        && let Some(registry) = entry.install_registry.as_deref()
                    {
                        println!("  Registry: {registry}");
                    }
                }
                return Ok(());
            }
            let registry = client.registry(
                RegistrySpec::from_source(
                    args.registry_id,
                    args.registry
                        .as_deref()
                        .unwrap_or(DEFAULT_MARKETPLACE_SOURCE),
                    false,
                )
                .map_err(|error| AppError::config_error(&error))?,
            );
            let index = registry
                .fetch_index(false)
                .map_err(|error| AppError::config_error(&error))?;
            let needle = args.query.to_ascii_lowercase();
            let mut hits = 0usize;
            for plugin in index.plugins {
                let blob = format!("{} {} {}", plugin.id, plugin.name, plugin.description)
                    .to_ascii_lowercase();
                if blob.contains(&needle) {
                    hits += 1;
                    println!(
                        "{} — {} ({} version{})",
                        plugin.id,
                        if plugin.description.is_empty() {
                            plugin.name.as_str()
                        } else {
                            plugin.description.as_str()
                        },
                        plugin.versions.len(),
                        if plugin.versions.len() == 1 { "" } else { "s" }
                    );
                }
            }
            if hits == 0 {
                println!("(no matches)");
            }
            Ok(())
        }
        PluginSubcommand::Upgrade(args) => {
            let override_spec = args
                .registry
                .as_ref()
                .map(|source| RegistrySpec::from_source(args.registry_id.clone(), source, false))
                .transpose()
                .map_err(|error| AppError::config_error(&error))?;
            let targets: Vec<String> = if args.all {
                let agent_ids = super::cli_agent_plugins::list(&config_path)
                    .map_err(|error| AppError::config_error(&error))?
                    .into_iter()
                    .filter(|entry| entry.source.is_some())
                    .map(|entry| entry.id);
                client
                    .list_installed()
                    .map_err(|error| AppError::config_error(&error))?
                    .into_iter()
                    .map(|r| r.plugin_id)
                    .chain(agent_ids)
                    .collect()
            } else {
                let id = args.plugin_id.clone().ok_or_else(|| {
                    AppError::Config(
                        "agena plugin upgrade requires <plugin_id> or --all".to_string(),
                    )
                })?;
                vec![id]
            };
            let mut errors = Vec::new();
            for id in targets {
                match agena_application::agent_packages::upgrade(
                    &config_path,
                    &id,
                    args.registry.as_deref(),
                ) {
                    Ok(Some(outcome)) => {
                        if outcome.upgraded {
                            println!(
                                "Upgraded {id} {} -> {}",
                                outcome.previous_version.as_deref().unwrap_or("unknown"),
                                outcome.installed_version.as_deref().unwrap_or("unknown"),
                            );
                        } else {
                            println!("{id} is up to date.");
                        }
                        for diagnostic in outcome.diagnostics {
                            eprintln!("{id}: {diagnostic}");
                        }
                        continue;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        errors.push(format!("{id}: {error}"));
                        continue;
                    }
                }
                match client.upgrade(&id, override_spec.clone()) {
                    Ok(out) if out.upgraded => println!(
                        "Upgraded {} {} -> {}",
                        out.plugin_id, out.previous_version, out.installed_version
                    ),
                    Ok(out) => {
                        println!(
                            "{} is up to date (v{})",
                            out.plugin_id, out.previous_version
                        )
                    }
                    Err(error) => errors.push(format!(
                        "{id}: {}",
                        agena_failure::diagnostic::format_error_chain(&error)
                    )),
                }
            }
            if !errors.is_empty() {
                return Err(AppError::Config(errors.join("; ")));
            }
            Ok(())
        }
        PluginSubcommand::Outdated => {
            let outdated = client
                .list_outdated()
                .map_err(|error| AppError::config_error(&error))?;
            if outdated.is_empty() {
                println!("(all installed plugins are up to date)");
            } else {
                println!("{:<32} {:<14} LATEST", "PLUGIN", "INSTALLED");
                for record in outdated {
                    println!(
                        "{:<32} {:<14} {}",
                        record.plugin_id, record.installed_version, record.latest_version
                    );
                }
            }
            Ok(())
        }
        _ => unreachable!("non-marketplace plugin command reached blocking lifecycle helper"),
    }
}

fn single_release_plugin_id(
    index: &agena_plugin_marketplace::RegistryIndex,
) -> Result<String, AppError> {
    match index.plugins.as_slice() {
        [plugin] => Ok(plugin.id.clone()),
        [] => Err(AppError::Config(
            "GitHub release manifest contains no plugin".to_string(),
        )),
        plugins => Err(AppError::Config(format!(
            "GitHub release manifest contains {} plugins; direct repository installs require exactly one",
            plugins.len()
        ))),
    }
}

fn humanize_plugin_name(value: &str) -> String {
    value
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut characters = part.chars();
            match characters.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), characters.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
