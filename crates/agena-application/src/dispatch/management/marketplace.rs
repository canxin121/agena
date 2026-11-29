//! Marketplace business operations shared by HTTP and plugin clients.
use super::wire;
use crate::{Application, ApplicationError, agent_packages};
use agena_api::management::marketplace::*;
use serde_json::Value;

use std::hash::{Hash, Hasher};

static MARKETPLACE_READS: agena_async::BlockingPool = agena_async::BlockingPool::new(4);
static MARKETPLACE_MUTATIONS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

impl Application {
    pub async fn search_marketplace_plugins(
        &self,
        request: MarketplaceSearchRequest,
    ) -> Result<Value, ApplicationError> {
        let config_path = self.config_path()?;
        let cwd = self.workspace_root().to_owned();
        MARKETPLACE_READS
            .run(move || {
                if let Some(ecosystem) = request.ecosystem.as_deref() {
                    return wire(
                        agent_packages::search(
                            &config_path,
                            &cwd,
                            ecosystem,
                            request.registry.registry_url.as_deref(),
                            request.query.as_deref().unwrap_or_default(),
                        )
                        .map_err(ApplicationError::service_unavailable)?,
                    );
                }
                let registry_spec = marketplace_registry_spec(
                    request.registry.registry_id.as_deref(),
                    request.registry.registry_url.as_deref(),
                    false,
                )?;
                let registry_id = registry_spec.id.clone();
                let registry_url = registry_spec.url.clone();

                let client =
                    marketplace_client(&config_path).map_err(ApplicationError::internal)?;
                let registry = client.registry(registry_spec);
                let index = registry
                    .fetch_index(request.refresh)
                    .map_err(ApplicationError::service_unavailable)?;
                let needle = request
                    .query
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();

                let marketplace = MarketplaceIdentityResource {
                    name: index.marketplace.name.clone(),
                    description: index.marketplace.description.clone(),
                    homepage: index.marketplace.homepage.clone(),
                    repository: index.marketplace.repository.clone(),
                    owner_name: index
                        .marketplace
                        .owner
                        .as_ref()
                        .map(|owner| owner.name.clone()),
                    owner_url: index
                        .marketplace
                        .owner
                        .as_ref()
                        .and_then(|owner| owner.url.clone()),
                };
                let renames = index.renames.clone();
                let target = agena_plugin_marketplace::current_target_triple();
                let mut entries = index
                    .plugins
                    .into_iter()
                    .filter(|plugin| {
                        if needle.is_empty() {
                            return true;
                        }
                        let blob = format!(
                            "{} {} {} {} {} {}",
                            plugin.id,
                            plugin.name,
                            plugin.description,
                            plugin.category.as_deref().unwrap_or_default(),
                            plugin.repository.as_deref().unwrap_or_default(),
                            plugin.tags.join(" ")
                        )
                        .to_ascii_lowercase();
                        blob.contains(&needle)
                    })
                    .map(|plugin| {
                        let version_count = plugin
                            .versions
                            .iter()
                            .map(|version| version.version.as_str())
                            .collect::<std::collections::BTreeSet<_>>()
                            .len();
                        let latest = plugin
                            .versions
                            .iter()
                            .filter(|version| {
                                version.platform == target || version.platform == "any"
                            })
                            .max_by(|left, right| {
                                let left_semver = semver::Version::parse(&left.version).ok();
                                let right_semver = semver::Version::parse(&right.version).ok();
                                match (left_semver, right_semver) {
                                    (Some(left_version), Some(right_version)) => {
                                        left_version.cmp(&right_version)
                                    }
                                    _ => left.version.cmp(&right.version),
                                }
                            });
                        MarketplacePluginResource {
                            plugin_id: plugin.id,
                            install_spec: None,
                            install_registry: None,
                            package_source: None,
                            name: plugin.name,
                            description: plugin.description,
                            homepage: plugin.homepage,
                            repository: plugin.repository,
                            license: plugin.license,
                            category: plugin.category,
                            tags: plugin.tags,
                            version_count,
                            latest_version: latest.map(|version| version.version.clone()),
                            latest_kind: latest.map(|version| version.kind.to_string()),
                            latest_platform: latest.map(|version| version.platform.clone()),
                            latest_source_repository: latest
                                .and_then(|version| version.source.as_ref())
                                .map(|source| source.repository.clone()),
                            latest_source_tag: latest
                                .and_then(|version| version.source.as_ref())
                                .map(|source| source.tag.clone()),
                            latest_source_commit: latest
                                .and_then(|version| version.source.as_ref())
                                .map(|source| source.commit.clone()),
                            review_tier: plugin.review_tier.as_str().to_string(),
                            featured: plugin.featured,
                        }
                    })
                    .collect::<Vec<_>>();
                entries.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));

                wire(MarketplaceSearchResponse {
                    registry_id,
                    registry_url,
                    marketplace,
                    entries,
                    renames,
                })
            })
            .await
            .map_err(|error| ApplicationError::internal_error(&error))?
    }

    pub async fn sync_marketplace_registry(
        &self,
        request: MarketplaceRegistryRequest,
    ) -> Result<Value, ApplicationError> {
        let registry_spec = marketplace_registry_spec(
            request.registry_id.as_deref(),
            request.registry_url.as_deref(),
            false,
        )?;
        let registry_id = registry_spec.id.clone();
        let registry_url = registry_spec.url.clone();
        let config_path = self.config_path()?;

        spawn_marketplace_background_task(
            self,
            agena_runtime::RuntimeBackgroundTaskKind::MarketplaceRegistrySync,
            format!("Sync marketplace registry {registry_id}"),
            Some(format!(
                "marketplace_registry_sync:{registry_id}:{registry_url}"
            )),
            "sync marketplace registry task failed",
            move || {
                let client = marketplace_client(&config_path)?;
                let registry = client.registry(registry_spec);
                let index = registry.fetch_index(true)?;
                Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                    format!(
                        "Synced registry {registry_id} ({} plugins).",
                        index.plugins.len()
                    ),
                ))
            },
        )
        .await
    }

    pub async fn list_marketplace_installed_plugins(&self) -> Result<Value, ApplicationError> {
        let config_path = self.config_path()?;
        MARKETPLACE_READS
            .run(move || {
                let client =
                    marketplace_client(&config_path).map_err(ApplicationError::internal)?;
                let mut entries = client
                    .list_installed()
                    .map_err(ApplicationError::internal)?
                    .into_iter()
                    .map(|record| MarketplaceInstalledPluginResource {
                        plugin_id: record.plugin_id,
                        version: record.version,
                        kind: record.kind.to_string(),
                        platform: record.platform,
                        binary_path: record.binary_path.display().to_string(),
                        config_path: record.config_path.display().to_string(),
                        sha256: record.sha256,
                        installed_at: record.installed_at,
                        registry_id: record.registry_id,
                        registry_url: record.registry_url,
                        require_signature: record.require_signature,
                        require_github_distribution: record.require_github_distribution,
                        archive_extracted: record.archive_extracted,
                        has_install_source: false,
                    })
                    .collect::<Vec<_>>();
                for package in
                    agent_packages::list(&config_path).map_err(ApplicationError::internal)?
                {
                    let Some(source) = package.source else {
                        continue;
                    };
                    let updated_at = std::fs::metadata(&package.root)
                        .and_then(|info| info.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    entries.push(MarketplaceInstalledPluginResource {
                        plugin_id: package.id,
                        version: package.version.unwrap_or_default(),
                        kind: "agent_plugin".into(),
                        platform: "any".into(),
                        binary_path: package.root.display().to_string(),
                        config_path: config_path.display().to_string(),
                        sha256: None,
                        installed_at: updated_at.into(),
                        registry_id: source.ecosystem.as_str().to_owned(),
                        registry_url: source
                            .registry
                            .or(source.package_source)
                            .unwrap_or_default(),
                        require_signature: false,
                        require_github_distribution: false,
                        archive_extracted: false,
                        has_install_source: true,
                    });
                }
                entries.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));
                Ok(serde_json::json!({ "items": entries }))
            })
            .await
            .map_err(|error| ApplicationError::internal_error(&error))?
    }

    pub async fn list_marketplace_outdated_plugins(&self) -> Result<Value, ApplicationError> {
        let config_path = self.config_path()?;
        MARKETPLACE_READS
            .run(move || {
                let client =
                    marketplace_client(&config_path).map_err(ApplicationError::internal)?;
                let entries = client
                    .list_outdated()
                    .map_err(ApplicationError::internal)?
                    .into_iter()
                    .map(|record| MarketplaceOutdatedPluginResource {
                        plugin_id: record.plugin_id,
                        installed_version: record.installed_version,
                        latest_version: record.latest_version,
                    })
                    .collect::<Vec<_>>();
                Ok(serde_json::json!({ "items": entries }))
            })
            .await
            .map_err(|error| ApplicationError::internal_error(&error))?
    }

    pub async fn install_marketplace_plugin(
        &self,
        request: MarketplaceInstallRequest,
    ) -> Result<Value, ApplicationError> {
        if agena_plugin_marketplace::agent_packages::AgentEcosystem::parse_selector(
            request.spec.trim(),
        )
        .is_some()
        {
            return self.install_external_marketplace_plugin(request).await;
        }
        let locator = agena_plugin_marketplace::parse_plugin_install_locator(request.spec.as_str())
            .map_err(|error| {
                ApplicationError::bad_request_with_diagnostic(
                    "The plugin install specification is invalid.",
                    error,
                )
            })?;
        let require_signature = request.require_signature;
        let plan = match (request.registry.registry_url.as_deref(), locator) {
            (
                source,
                agena_plugin_marketplace::PluginInstallLocator::Marketplace { plugin_id, version },
            ) => MarketplaceInstallPlan::Marketplace {
                registry: marketplace_registry_spec(
                    request.registry.registry_id.as_deref(),
                    source,
                    require_signature,
                )?,
                plugin_id,
                version,
            },
            (Some(_), agena_plugin_marketplace::PluginInstallLocator::GitHubRelease { .. }) => {
                return Err(ApplicationError::bad_request(
                    "Do not combine a direct GitHub repository install with registry_url.",
                ));
            }
            (
                None,
                agena_plugin_marketplace::PluginInstallLocator::GitHubRelease { repository, tag },
            ) => MarketplaceInstallPlan::GitHubRelease {
                registry: agena_plugin_marketplace::RegistrySpec::github_release(
                    repository,
                    tag.as_deref(),
                    require_signature,
                )
                .map_err(|error| {
                    ApplicationError::bad_request_with_diagnostic(
                        "The GitHub plugin source is invalid.",
                        error,
                    )
                })?,
            },
        };
        let config_path = self.config_path()?;
        let target = plan.display_target();
        let registry_url = plan.registry().url.clone();
        let task_title = if request.dry_run {
            format!("Dry-run install marketplace plugin {target}")
        } else {
            format!("Install marketplace plugin {target}")
        };
        let dedupe_key = format!(
            "marketplace_plugin_install:{target}:{registry_url}:{}",
            plan.requested_version().unwrap_or("latest")
        );
        let force = request.force;
        let dry_run = request.dry_run;
        let allow_unverified = request.allow_unverified;
        let refresh_index = request.refresh;

        spawn_marketplace_background_task(
            self,
            agena_runtime::RuntimeBackgroundTaskKind::MarketplacePluginInstall,
            task_title,
            Some(dedupe_key),
            "install marketplace plugin task failed",
            move || {
                let client = marketplace_client(&config_path)?;
                let (registry, plugin_id, version, install_refresh) = match plan {
                    MarketplaceInstallPlan::Marketplace {
                        registry,
                        plugin_id,
                        version,
                    } => (registry, plugin_id, version, refresh_index),
                    MarketplaceInstallPlan::GitHubRelease { registry } => {
                        let index = client
                            .registry(registry.clone())
                            .fetch_index(refresh_index)?;
                        let plugin_id = single_release_plugin_id(&index)?;
                        (registry, plugin_id, None, false)
                    }
                };
                let outcome = client.install(agena_plugin_marketplace::InstallRequest {
                    registry,
                    plugin_id: plugin_id.clone(),
                    version: version.clone(),
                    config_path,
                    force,
                    dry_run,
                    allow_unverified,
                    refresh_index: install_refresh,
                })?;
                let message = if outcome.dry_run {
                    format!(
                        "Dry-run resolved {} v{}.",
                        outcome.plugin_id, outcome.version
                    )
                } else {
                    format!("Installed {} v{}.", outcome.plugin_id, outcome.version)
                };
                Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                    message,
                ))
            },
        )
        .await
    }

    async fn install_external_marketplace_plugin(
        &self,
        request: MarketplaceInstallRequest,
    ) -> Result<Value, ApplicationError> {
        if request.require_signature || request.allow_unverified {
            return Err(ApplicationError::bad_request(
                "Marketplace artifact signature options apply to Agena packages.",
            ));
        }
        let config_path = self.config_path()?;
        let cwd = self.workspace_root().to_owned();
        let spec = request.spec.trim().to_owned();
        let title = if request.dry_run {
            format!("Preview installation of {spec}")
        } else {
            format!("Install {spec}")
        };
        let options = request.agent_options;
        let args = agent_packages::AgentInstallRequest {
            spec: spec.clone(),
            registry: request.registry.registry_url,
            package_source: options.package_source,
            force: request.force,
            dry_run: request.dry_run,
            refresh: request.refresh,
            enable_hooks: options.enable_hooks,
            js_runtime: options.js_runtime,
            environment: options.environment,
            option_env: options.option_env,
            accept_command: options.accept_command,
            ..agent_packages::AgentInstallRequest::default()
        };
        spawn_marketplace_background_task(
            self,
            agena_runtime::RuntimeBackgroundTaskKind::MarketplacePluginInstall,
            title,
            None,
            "install agent plugin task failed",
            move || {
                let (mut message, diagnostics) =
                    match agent_packages::install(&config_path, &cwd, args)? {
                        agent_packages::AgentInstallOutcome::Preview(preview) => {
                            (preview.summary(), preview.diagnostics)
                        }
                        agent_packages::AgentInstallOutcome::Package {
                            id,
                            version,
                            diagnostics,
                            ..
                        } => {
                            let message = match version {
                                Some(version) => format!("Installed {id} v{version}."),
                                None => format!("Installed {id}."),
                            };
                            (message, diagnostics)
                        }
                    };
                if !diagnostics.is_empty() {
                    message.push('\n');
                    message.extend(diagnostics.join("\n").chars().take(4_096));
                }
                Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                    message,
                ))
            },
        )
        .await
    }

    pub async fn uninstall_marketplace_plugin(
        &self,
        request: MarketplaceUninstallRequestBody,
    ) -> Result<Value, ApplicationError> {
        let plugin_id = request.plugin_id.trim().to_string();
        if plugin_id.is_empty() {
            return Err(ApplicationError::bad_request(
                "The plugin ID cannot be empty.",
            ));
        }
        let cascade = request.cascade;
        let config_path = self.config_path()?;
        let title = format!("Uninstall marketplace plugin {plugin_id}");
        let dedupe_key = format!("marketplace_plugin_uninstall:{plugin_id}:{cascade}");
        spawn_marketplace_background_task(
            self,
            agena_runtime::RuntimeBackgroundTaskKind::MarketplacePluginUninstall,
            title,
            Some(dedupe_key),
            "uninstall marketplace plugin task failed",
            move || {
                let removed = agent_packages::uninstall(&config_path, &plugin_id, cascade)?;
                if !removed.is_empty() {
                    return Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                        format!("Uninstalled {}.", removed.join(", ")),
                    ));
                }
                let client = marketplace_client(&config_path)?;
                let entries = client.uninstall_with(plugin_id.as_str(), cascade)?;
                let message = format!(
                    "Uninstalled {}.",
                    entries
                        .iter()
                        .map(|entry| entry.plugin_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                    message,
                ))
            },
        )
        .await
    }

    pub async fn upgrade_marketplace_plugins(
        &self,
        request: MarketplaceUpgradeRequest,
    ) -> Result<Value, ApplicationError> {
        let single_plugin_id = request
            .plugin_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string();
        let has_single_plugin = !single_plugin_id.is_empty();
        let mut plugin_ids = request
            .plugin_ids
            .into_iter()
            .map(|plugin_id| plugin_id.trim().to_string())
            .filter(|plugin_id| !plugin_id.is_empty())
            .collect::<Vec<_>>();
        plugin_ids.sort();
        plugin_ids.dedup();

        if (request.all && (has_single_plugin || !plugin_ids.is_empty()))
            || (has_single_plugin && !plugin_ids.is_empty())
        {
            return Err(ApplicationError::bad_request(
                "Choose all plugins, one plugin ID, or a list of plugin IDs.",
            ));
        }
        if plugin_ids.len() > 200 {
            return Err(ApplicationError::bad_request(
                "select no more than 200 marketplace plugins to upgrade",
            ));
        }
        if !request.all && !has_single_plugin && plugin_ids.is_empty() {
            return Err(ApplicationError::bad_request(
                "A plugin ID or plugin ID list is required unless all plugins are selected.",
            ));
        }
        let override_spec = match request.registry.registry_url.as_deref() {
            Some(source) => Some(marketplace_registry_spec(
                request.registry.registry_id.as_deref(),
                Some(source),
                false,
            )?),
            None => None,
        };
        let selected_ids = if has_single_plugin {
            vec![single_plugin_id]
        } else {
            plugin_ids
        };
        let config_path = self.config_path()?;
        let title = if request.all {
            "Upgrade marketplace plugins".to_owned()
        } else if selected_ids.len() > 1 {
            format!("Upgrade {} marketplace plugins", selected_ids.len())
        } else {
            format!("Upgrade marketplace plugin {}", selected_ids[0])
        };
        let dedupe_key = if request.all {
            "marketplace_plugin_upgrade:all".to_owned()
        } else if selected_ids.len() > 1 {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            selected_ids.hash(&mut hasher);
            format!("marketplace_plugin_upgrade:batch:{:016x}", hasher.finish())
        } else {
            format!("marketplace_plugin_upgrade:{}", selected_ids[0])
        };
        let all = request.all;
        let registry_override = request.registry.registry_url;
        spawn_marketplace_background_task(
            self,
            agena_runtime::RuntimeBackgroundTaskKind::MarketplacePluginUpgrade,
            title,
            Some(dedupe_key),
            "upgrade marketplace plugin task failed",
            move || {
                let client = marketplace_client(&config_path)?;
                let targets = if all {
                    let agent_ids = agent_packages::list(&config_path)?
                        .into_iter()
                        .filter(|entry| entry.source.is_some())
                        .map(|entry| entry.id);
                    client
                        .list_installed()?
                        .into_iter()
                        .map(|record| record.plugin_id)
                        .chain(agent_ids)
                        .collect::<Vec<_>>()
                } else {
                    selected_ids.clone()
                };

                let mut upgraded = Vec::new();
                for plugin_id in targets.into_iter().filter(|item| !item.is_empty()) {
                    if let Some(outcome) = agent_packages::upgrade(
                        &config_path,
                        &plugin_id,
                        registry_override.as_deref(),
                    )? {
                        if outcome.upgraded {
                            upgraded.push(plugin_id);
                        }
                        continue;
                    }
                    let outcome = client.upgrade(plugin_id.as_str(), override_spec.clone())?;
                    if outcome.upgraded {
                        upgraded.push(outcome.plugin_id);
                    }
                }

                let message = if upgraded.is_empty() {
                    "Marketplace plugins are already up to date.".to_owned()
                } else {
                    format!("Upgraded {}.", upgraded.join(", "))
                };
                Ok(agena_runtime::RuntimeBackgroundTaskOutcome::succeeded(
                    message,
                ))
            },
        )
        .await
    }
}

#[derive(Debug, Clone)]
enum MarketplaceInstallPlan {
    Marketplace {
        registry: agena_plugin_marketplace::RegistrySpec,
        plugin_id: String,
        version: Option<String>,
    },
    GitHubRelease {
        registry: agena_plugin_marketplace::RegistrySpec,
    },
}

impl MarketplaceInstallPlan {
    fn registry(&self) -> &agena_plugin_marketplace::RegistrySpec {
        match self {
            Self::Marketplace { registry, .. } | Self::GitHubRelease { registry } => registry,
        }
    }

    fn display_target(&self) -> String {
        match self {
            Self::Marketplace { plugin_id, .. } => plugin_id.clone(),
            Self::GitHubRelease { registry } => registry.id.clone(),
        }
    }

    fn requested_version(&self) -> Option<&str> {
        match self {
            Self::Marketplace { version, .. } => version.as_deref(),
            Self::GitHubRelease { .. } => None,
        }
    }
}

fn marketplace_registry_spec(
    registry_id: Option<&str>,
    source: Option<&str>,
    require_signature: bool,
) -> Result<agena_plugin_marketplace::RegistrySpec, ApplicationError> {
    let source = source
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .unwrap_or(agena_plugin_marketplace::DEFAULT_MARKETPLACE_SOURCE);
    let default_id = if source == agena_plugin_marketplace::DEFAULT_MARKETPLACE_SOURCE {
        "official"
    } else {
        "default"
    };
    agena_plugin_marketplace::RegistrySpec::from_source(
        registry_id.unwrap_or(default_id),
        source,
        require_signature,
    )
    .map_err(|error| {
        ApplicationError::bad_request_with_diagnostic("The marketplace source is invalid.", error)
    })
}

fn single_release_plugin_id(
    index: &agena_plugin_marketplace::RegistryIndex,
) -> Result<String, agena_plugin_marketplace::MarketplaceError> {
    match index.plugins.as_slice() {
        [plugin] => Ok(plugin.id.clone()),
        [] => Err(agena_plugin_marketplace::MarketplaceError::Index(
            "GitHub release manifest contains no plugin".to_string(),
        )),
        plugins => Err(agena_plugin_marketplace::MarketplaceError::Index(format!(
            "GitHub release manifest contains {} plugins; direct repository installs require exactly one",
            plugins.len()
        ))),
    }
}

fn marketplace_client(
    config_path: &std::path::Path,
) -> Result<
    agena_plugin_marketplace::MarketplaceClient<agena_plugin_marketplace::ReqwestFetcher>,
    agena_plugin_marketplace::MarketplaceError,
> {
    let trusted_keys = agena_plugin_marketplace::trusted_keys_from_config(config_path)?;
    Ok(agena_plugin_marketplace::MarketplaceClient::new(
        agena_plugin_marketplace::MarketplaceCache::new(
            agena_plugin_marketplace::default_cache_root(),
        ),
        trusted_keys,
    ))
}

async fn spawn_marketplace_background_task<F>(
    app: &Application,
    kind: agena_runtime::RuntimeBackgroundTaskKind,
    title: String,
    dedupe_key: Option<String>,
    task_error_context: &'static str,
    task: F,
) -> Result<Value, ApplicationError>
where
    F: FnOnce() -> Result<
            agena_runtime::RuntimeBackgroundTaskOutcome,
            agena_plugin_marketplace::MarketplaceError,
        > + Send
        + 'static,
{
    let work: agena_runtime::RuntimeBackgroundTaskWork = Box::new(move |_| {
        Box::pin(async move {
            MARKETPLACE_MUTATIONS
                .run(move || {
                    task().map_err(|error| agena_failure::diagnostic::format_error_chain(&error))
                })
                .await
                .map_err(|error| {
                    agena_runtime::RuntimeControlServiceError::new(
                        agena_failure::diagnostic::format_error_chain_with_context(
                            task_error_context,
                            &error,
                        ),
                    )
                })?
                .map_err(|diagnostic| {
                    agena_runtime::RuntimeControlServiceError::new(format!(
                        "{task_error_context}: {diagnostic}"
                    ))
                })
        })
    });
    let start = app
        .runtime_control()
        .start_background_task(
            kind,
            agena_runtime::RuntimeBackgroundTaskOrigin::User,
            title,
            dedupe_key,
            false,
            work,
        )
        .map_err(ApplicationError::from)?;
    wire(super::runtime_background_task_start_response(start))
}
