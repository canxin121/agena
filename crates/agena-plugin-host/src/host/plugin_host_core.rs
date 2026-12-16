use agena_domain::is_acp_session_id;
use tokio::time::Instant;

use crate::sdk::{PluginErrorKind, permission_wait::Deadline};

fn parse_plugin_key_for_lookup(plugin_id: &str, command: &str) -> Option<PluginKey> {
    match plugin_id.parse() {
        Ok(key) => Some(key),
        Err(error) => {
            tracing::warn!(
                command,
                plugin_id,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "parse plugin identifier",
                    &error,
                ),
                "plugin lookup rejected an invalid identifier"
            );
            None
        }
    }
}

fn plugin_tool_registry_read<'a>(
    registry: &'a RwLock<PluginToolRegistry>,
    command: &str,
) -> std::sync::RwLockReadGuard<'a, PluginToolRegistry> {
    match registry.read() {
        Ok(registry) => registry,
        Err(error) => {
            tracing::error!(
                command,
                diagnostic = %error,
                "plugin tool-registry lock was poisoned; recovering its inner state"
            );
            error.into_inner()
        }
    }
}

impl PluginHost {
    fn hook_plugins(&self, session_id: Option<i64>) -> &[Arc<LoadedPlugin>] {
        // ACP sessions share the plugin registry for tool execution. Their
        // input, lifecycle, and tool calls do not dispatch Agena hooks.
        if session_id.is_some_and(is_acp_session_id) {
            &[]
        } else {
            &self.plugins
        }
    }

    /// Activate business-dependent plugin work only after Application is bound.
    pub async fn application_ready(&self) -> Result<(), PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(30));
        for plugin in &self.plugins {
            if !plugin
                .manifest
                .hooks
                .contains(HookSubscription::APPLICATION_READY)
            {
                continue;
            }
            self.call_hook_with_default_context(
                plugin,
                method::META_READY,
                serde_json::json!({}),
                timeout,
            )
            .await
            .map_err(transport_to_plugin_error)?;
        }
        Ok(())
    }

    // Even hooks without session/tool privileges need an originating call
    // authority, so control callbacks can defer retirement until they return.
    async fn call_hook_with_default_context(
        &self,
        plugin: &LoadedPlugin,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, TransportError> {
        self._host_handle
            .run_in_authorized_callback_context(
                &plugin.key(),
                HostCallbackContext::default(),
                call_with_timeout(plugin, method, params, timeout),
            )
            .await
    }

    /// Dispatch one request/response hook with the owning session only.
    ///
    /// A hook that belongs to a session may delegate work to another plugin's
    /// tool (`HostClient::invoke_tool`). It never carries a call id, so the
    /// delegation is authorized under the session's policy rather than a
    /// transcript tool slot it does not have.
    ///
    /// Only `dispatch`-style hooks use this. A one-way `notify` returns when
    /// the frame is written, so its callback authority would already be
    /// revoked before the handler ran.
    async fn call_session_hook(
        &self,
        plugin: &LoadedPlugin,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
        session_id: Option<i64>,
    ) -> Result<serde_json::Value, TransportError> {
        self._host_handle
            .run_in_authorized_callback_context(
                &plugin.key(),
                HostCallbackContext {
                    session_id,
                    ..HostCallbackContext::default()
                },
                call_with_timeout(plugin, method, params, timeout),
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn chain_patch_with_default_context<I, P, F>(
        &self,
        method: &str,
        subscription: HookSubscription,
        timeout: Duration,
        input: I,
        apply: F,
        session_id: Option<i64>,
        runs: &mut Vec<HookRunRecord>,
    ) -> Result<I, TransportError>
    where
        I: serde::Serialize + Clone,
        P: serde::de::DeserializeOwned,
        F: FnMut(&mut I, P),
    {
        dispatcher::chain_patch_in_context(
            self.hook_plugins(session_id),
            method,
            subscription,
            timeout,
            input,
            apply,
            move |_, _| {
                Some(HostCallbackContext {
                    session_id,
                    ..HostCallbackContext::default()
                })
            },
            Some(&self._host_handle),
            session_id,
            runs,
        )
        .await
    }

    /// Creates an empty `PluginHost` with no loaded plugins, default timeouts,
    /// and a `NoopHostClient`.
    pub fn new_empty() -> Arc<Self> {
        let tool_registry = Arc::new(RwLock::new(PluginToolRegistry::new()));
        let statuses = Arc::new(crate::status::StatusRegistry::new());
        let logs = Arc::new(PluginLogStore::default());
        let host_handle = Arc::new(HostHandle::new_with_components(
            Arc::new(NoopHostClient),
            Arc::clone(&tool_registry),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::clone(&statuses),
            Arc::clone(&logs),
            None,
        ));
        let command_registry = host_handle.command_registry();
        Arc::new(Self {
            sandbox_enabled: agena_process::sandbox::enabled(),
            plugins: Vec::new(),
            plugins_by_id: HashMap::new(),
            tool_registry,
            command_registry,
            command_pipeline: Arc::new(crate::event_pipeline::PluginAroundPipeline::new()),
            tool_before_pipeline: Arc::new(
                crate::event_pipeline::PluginTransformBailPipeline::new(
                    crate::event_pipeline::PluginPipelineFailurePolicy::Abort,
                ),
            ),
            tool_after_pipeline: Arc::new(crate::event_pipeline::PluginTransformPipeline::new(
                crate::event_pipeline::PluginPipelineFailurePolicy::Abort,
            )),
            lifecycle: super::lifecycle_hooks::LifecycleHooks::empty(),
            statuses,
            logs,
            configured_plugins: BTreeMap::new(),
            activation_blocks: BTreeMap::new(),
            activation_epochs: BTreeMap::new(),
            reload_plan: Default::default(),
            profile_resolution: Default::default(),
            prefetched_manifests: BTreeMap::new(),
            service_bindings: BTreeMap::new(),
            timeouts: TimeoutsConfig::default(),
            _host_handle: host_handle,
            transferred_to_successor: Arc::new(tokio::sync::Mutex::new(Default::default())),
            shutdown_result: Default::default(),
            hook_runs: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    /// Returns `true` when no plugins are loaded in this host.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// Returns `true` if at least one loaded plugin subscribes to `hook`.
    pub fn has_subscription(&self, hook: HookSubscription) -> bool {
        self.plugins.iter().any(|plugin| plugin.subscribes(hook))
    }

    /// Returns the slice of all currently loaded plugins in activation order.
    pub fn plugins(&self) -> &[Arc<LoadedPlugin>] {
        &self.plugins
    }

    /// Host-only, explicitly pinned integration service call. It supplies no
    /// session/tool authority: an adapter cannot turn a polling lease into a
    /// filesystem/tool invocation in the owner's conversation. Plugin transport
    /// lifecycle, schema validation and bounded timeout remain unchanged.
    pub async fn invoke_integration_service(
        &self,
        provider: &str,
        method_name: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        let key: PluginKey = provider
            .parse()
            .map_err(|e| PluginError::invalid_params(format!("invalid provider: {e}")))?;
        let plugin = self
            .plugins_by_id
            .get(&key)
            .ok_or_else(|| PluginError::invalid_params("integration provider is not active"))?;
        let export = plugin
            .manifest
            .services
            .exports
            .iter()
            .find(|s| s.id == crate::sdk::integration::INTEGRATION_SERVICE && s.api_version == 1)
            .ok_or_else(|| {
                PluginError::invalid_params("provider does not export agena.integration API v1")
            })?;
        let contract = export
            .methods
            .iter()
            .find(|m| m.id == method_name)
            .ok_or_else(|| PluginError::invalid_params("integration method is not exported"))?;
        let webhook = method_name == "webhook"
            && matches!(provider, "agena.slack" | "agena.feishu" | "agena.whatsapp")
            && plugin.kind == "static";
        if !webhook && !matches!(method_name, "describe" | "poll" | "send") {
            return Err(PluginError::invalid_params(
                "unsupported integration operation",
            ));
        }
        contract
            .input
            .validate_value(&input)
            .map_err(|e| PluginError::invalid_params(format!("invalid adapter input: {e}")))?;
        let request = crate::sdk::PluginServiceInvokeInput {
            service: crate::sdk::integration::INTEGRATION_SERVICE.into(),
            api_version: 1,
            method: method_name.into(),
            input,
        };
        let params =
            serde_json::to_value(request).map_err(|e| PluginError::invalid_params_error(&e))?;
        let value = self
            .call_hook_with_default_context(
                plugin,
                crate::sdk::rpc::method::SERVICE_INVOKE,
                params,
                Duration::from_secs(if method_name == "describe" || webhook {
                    3
                } else {
                    20
                }),
            )
            .await
            .map_err(|e| PluginError::internal(format!("adapter transport failed: {e}")))?;
        if serde_json::to_vec(&value)
            .map_err(|e| PluginError::internal_error(&e))?
            .len()
            > 1024 * 1024
        {
            return Err(PluginError::internal("adapter output exceeds 1 MiB"));
        }
        contract
            .output
            .validate_value(&value)
            .map_err(|e| PluginError::internal(format!("invalid adapter output: {e}")))?;
        Ok(value)
    }

    /// Returns `(total_plugins, counts_by_transport_kind)` for all loaded plugins.
    pub fn plugin_summary(&self) -> (usize, BTreeMap<&'static str, usize>) {
        let mut by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
        for p in &self.plugins {
            *by_kind.entry(p.kind).or_insert(0) += 1;
        }
        (self.plugins.len(), by_kind)
    }

    /// Looks up a registered tool by its exact canonical name (`<ns>.<plugin>.<tool>`).
    pub fn lookup_tool(&self, canonical_name: &str) -> Option<RegisteredTool> {
        let scope = host_api::current_host_callback_context()
            .and_then(|context| context.session_id)
            .map(PluginScopeKey::session);
        self.lookup_tool_for_scope(canonical_name, scope.as_ref())
    }

    /// Resolve a model-facing tool name. Canonical registry keys are checked
    /// through the strict lookup path; compact `plugin.tool` aliases are
    /// resolved only when exactly one visible tool owns the alias.
    pub fn lookup_tool_for_name(&self, name: &str) -> Option<RegisteredTool> {
        let scope = host_api::current_host_callback_context()
            .and_then(|context| context.session_id)
            .map(PluginScopeKey::session);
        self.lookup_tool_for_name_scope(name, scope.as_ref())
    }

    /// Looks up a tool by canonical name or unambiguous compact alias within
    /// the specified `scope`.
    pub fn lookup_tool_for_name_scope(
        &self,
        name: &str,
        scope: Option<&PluginScopeKey>,
    ) -> Option<RegisteredTool> {
        if let Ok(key) = name.parse::<ToolKey>()
            && let Some(tool) = self.lookup_tool_by_key_for_scope(&key, scope)
        {
            return Some(tool);
        }

        let registry = plugin_tool_registry_read(&self.tool_registry, "look up compact tool name");
        let fallback = registry.lookup_tool_by_alias(name).ok()?;
        self._host_handle.scoped_tool_registry().resolve_alias(
            scope,
            name,
            fallback.map(|tool| (tool.tool_key(), tool)),
        )
    }

    /// Looks up a tool by exact `canonical_name` within `scope`, falling back
    /// to the global tool registry when no scoped override matches.
    pub fn lookup_tool_for_scope(
        &self,
        canonical_name: &str,
        scope: Option<&PluginScopeKey>,
    ) -> Option<RegisteredTool> {
        let key: ToolKey = match canonical_name.parse() {
            Ok(key) => key,
            Err(error) => {
                tracing::warn!(
                    canonical_name,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "parse canonical tool name for lookup",
                        &error,
                    ),
                    "plugin tool lookup rejected an invalid canonical name"
                );
                return None;
            }
        };
        self.lookup_tool_by_key_for_scope(&key, scope)
    }

    fn lookup_tool_by_key_for_scope(
        &self,
        key: &ToolKey,
        scope: Option<&PluginScopeKey>,
    ) -> Option<RegisteredTool> {
        if let Some(value) = self._host_handle.scoped_tool_registry().resolve(scope, key) {
            return Some(value.value);
        }
        plugin_tool_registry_read(&self.tool_registry, "look up plugin tool")
            .lookup_tool_by_key(key)
            .cloned()
    }

    /// Returns all globally registered plugin tools.
    pub fn registered_tools(&self) -> Vec<RegisteredTool> {
        let scope = host_api::current_host_callback_context()
            .and_then(|context| context.session_id)
            .map(PluginScopeKey::session);
        self.registered_tools_for_scope(scope.as_ref())
    }

    /// Returns all plugin tools visible in `scope`, merging scoped overrides
    /// over the global tool registry.
    pub fn registered_tools_for_scope(
        &self,
        scope: Option<&PluginScopeKey>,
    ) -> Vec<RegisteredTool> {
        let mut tools = plugin_tool_registry_read(&self.tool_registry, "list registered tools")
            .registered_tools()
            .map(|tool| (tool.tool_key().clone(), tool.clone()))
            .collect::<BTreeMap<_, _>>();
        for (key, value) in self._host_handle.scoped_tool_registry().visible(scope) {
            tools.insert(key, value.value);
        }
        tools.into_values().collect()
    }

    /// Captures a consistent snapshot of the tool registry and its generation.
    pub fn tool_registry_snapshot(&self) -> crate::registry::ToolRegistrySnapshot {
        let scope = host_api::current_host_callback_context()
            .and_then(|context| context.session_id)
            .map(PluginScopeKey::session);
        crate::registry::ToolRegistrySnapshot {
            generation: self.tool_registry_generation(),
            tools: self.registered_tools_for_scope(scope.as_ref()),
        }
    }

    /// Returns the current monotonic generation counter of the tool registry.
    pub fn tool_registry_generation(&self) -> u64 {
        plugin_tool_registry_read(&self.tool_registry, "read tool registry generation").generation()
    }

    /// Returns the shared `StatusRegistry` tracking runtime plugin health.
    pub fn status_registry(&self) -> Arc<crate::status::StatusRegistry> {
        Arc::clone(&self.statuses)
    }

    /// Returns the current `PluginStatus` for `plugin_id` (canonical string), if known.
    pub fn plugin_status(&self, plugin_id: &str) -> Option<crate::status::PluginStatus> {
        let plugin_key = parse_plugin_key_for_lookup(plugin_id, "read plugin status")?;
        self.statuses.get(&plugin_key)
    }

    /// Returns the current `PluginStatus` for `plugin_key`, if known.
    pub fn plugin_status_by_key(
        &self,
        plugin_id: &PluginKey,
    ) -> Option<crate::status::PluginStatus> {
        self.statuses.get(plugin_id)
    }

    /// Returns runtime status snapshots for all configured and loaded plugins.
    pub fn plugin_statuses(&self) -> Vec<crate::status::PluginStatus> {
        self.statuses.list()
    }

    /// Returns the shared `PluginLogStore` recording plugin and host diagnostics.
    pub fn log_store(&self) -> Arc<PluginLogStore> {
        Arc::clone(&self.logs)
    }

    /// Returns tool-registry change events recorded since `since_generation`.
    pub fn tool_registry_events_since(
        &self,
        after_generation: Option<u64>,
        limit: usize,
    ) -> Vec<ToolRegistryChangedEvent> {
        self._host_handle
            .tool_registry_events_since(after_generation, limit)
    }

    /// Appends a structured diagnostic log entry attributed to `plugin_id`.
    pub fn append_plugin_log(
        &self,
        plugin_id: impl Into<String>,
        level: impl Into<String>,
        source: impl Into<String>,
        message: impl Into<String>,
        fields: serde_json::Value,
    ) -> Option<PluginLogRecord> {
        let plugin_id = plugin_id.into();
        let plugin_key = parse_plugin_key_for_lookup(plugin_id.as_str(), "append plugin log")?;
        Some(
            self.logs
                .append(&plugin_key, level, source, message, fields),
        )
    }

    /// Queries recent plugin log entries, optionally filtered by `plugin_id`
    /// and bounded by `limit`.
    pub fn plugin_logs(
        &self,
        plugin_id: &str,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Vec<PluginLogRecord> {
        let Some(plugin_key) = plugin_id.parse().ok() else {
            return Vec::new();
        };
        self.logs.list(&plugin_key, after_seq, limit)
    }

    /// Builds a complete `PluginArchitectureCatalog` describing active
    /// profiles, reload decisions, plugins, dependencies, effects, pipelines,
    /// and scoped registrations.
    pub fn architecture_catalog(&self) -> PluginArchitectureCatalog {
        let mut plugins = Vec::new();
        let mut dependencies = Vec::new();
        let mut effects = Vec::new();

        for (plugin_id, configured) in &self.configured_plugins {
            let Ok(plugin_key) = plugin_id.parse::<PluginKey>() else {
                continue;
            };
            let Some(status) = self.plugin_status(plugin_id) else {
                continue;
            };
            let blocked =
                self.activation_blocks
                    .get(plugin_id)
                    .map(|block| PluginActivationDiagnostic {
                        code: block.code.to_string(),
                        message: block.message.clone(),
                        dependencies: block
                            .dependencies
                            .iter()
                            .filter_map(|dependency| dependency.parse().ok())
                            .collect(),
                    });
            let manifest = self.prefetched_manifests.get(plugin_id);
            plugins.push(PluginArchitectureNode {
                plugin_id: plugin_key.clone(),
                enabled: configured.enabled,
                status,
                activation_epoch: self
                    .activation_epochs
                    .get(plugin_id)
                    .map(|epoch| format!("{epoch:016x}")),
                blocked,
                service_exports: manifest
                    .map(|manifest| manifest.services.exports.clone())
                    .unwrap_or_default(),
                service_imports: manifest
                    .map(|manifest| manifest.services.imports.clone())
                    .unwrap_or_default(),
            });

            dependencies.extend(configured.activation.requires.iter().cloned().map(
                |provider_id| PluginDependencyEdge {
                    consumer_id: plugin_key.clone(),
                    provider_id,
                    kind: PluginDependencyKind::Explicit,
                    service_id: None,
                    api_version: None,
                },
            ));
            dependencies.extend(
                self.service_bindings
                    .iter()
                    .filter(|(key, _)| key.consumer == *plugin_id)
                    .filter_map(|(_, binding)| {
                        Some(PluginDependencyEdge {
                            consumer_id: plugin_key.clone(),
                            provider_id: parse_plugin_key_for_lookup(
                                binding.provider.as_str(),
                                "inspect plugin service dependency",
                            )?,
                            kind: if binding.optional {
                                PluginDependencyKind::OptionalService
                            } else {
                                PluginDependencyKind::RequiredService
                            },
                            service_id: Some(binding.service.clone()),
                            api_version: Some(binding.api_version),
                        })
                    }),
            );
            if let Some(scope) = self._host_handle.effect_scope_inspect(&plugin_key) {
                effects.extend(
                    scope
                        .effects
                        .into_iter()
                        .map(|effect| PluginArchitectureEffect {
                            plugin_id: plugin_key.clone(),
                            effect,
                        }),
                );
            }
        }

        plugins.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));
        dependencies.sort_by(|left, right| {
            left.consumer_id
                .cmp(&right.consumer_id)
                .then(left.provider_id.cmp(&right.provider_id))
                .then(left.service_id.cmp(&right.service_id))
        });
        dependencies.dedup();
        effects.sort_by(|left, right| {
            left.plugin_id
                .cmp(&right.plugin_id)
                .then(left.effect.id.cmp(&right.effect.id))
        });
        let mut pipelines = vec![
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "tool.before".to_string(),
                    mode: crate::event_pipeline::PluginEventMode::TransformBail,
                    durable: false,
                    scoped: true,
                },
                failure_policy: Some(crate::event_pipeline::PluginPipelineFailurePolicy::Abort),
                handlers: self.tool_before_pipeline.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "tool.after".to_string(),
                    mode: crate::event_pipeline::PluginEventMode::Transform,
                    durable: false,
                    scoped: true,
                },
                failure_policy: Some(crate::event_pipeline::PluginPipelineFailurePolicy::Abort),
                handlers: self.tool_after_pipeline.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "command.invoke".to_string(),
                    mode: crate::event_pipeline::PluginEventMode::Around,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.command_pipeline.inventory(),
            },
        ];
        pipelines.extend([
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "model.request.before".into(),
                    mode: crate::event_pipeline::PluginEventMode::Guard,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.model_before.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "model.request.after".into(),
                    mode: crate::event_pipeline::PluginEventMode::ParallelObserve,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.model_after.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "model.request.error".into(),
                    mode: crate::event_pipeline::PluginEventMode::Bail,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.model_error.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "compaction.before".into(),
                    mode: crate::event_pipeline::PluginEventMode::Guard,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.compaction_before.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "compaction.after".into(),
                    mode: crate::event_pipeline::PluginEventMode::ParallelObserve,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.compaction_after.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "subagent.start".into(),
                    mode: crate::event_pipeline::PluginEventMode::Guard,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.subagent_start.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "subagent.stop".into(),
                    mode: crate::event_pipeline::PluginEventMode::ParallelObserve,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.subagent_stop.inventory(),
            },
            PluginArchitecturePipeline {
                definition: crate::event_pipeline::PluginEventDefinition {
                    id: "permission.request".into(),
                    mode: crate::event_pipeline::PluginEventMode::Guard,
                    durable: false,
                    scoped: true,
                },
                failure_policy: None,
                handlers: self.lifecycle.permission_request.inventory(),
            },
        ]);
        PluginArchitectureCatalog {
            profiles: self.profile_resolution.clone(),
            reload: self.reload_plan.clone(),
            plugins,
            dependencies,
            effects,
            pipelines,
            tool_registrations: self._host_handle.scoped_tool_registry().inspect(),
            command_registrations: self.command_registry.inspect(),
        }
    }

    /// Builds a detailed `PluginInspect` snapshot for a single plugin by
    /// canonical `plugin_id`, or `None` if the plugin is neither configured
    /// nor loaded.
    pub fn plugin_inspect(&self, plugin_id: &str) -> Option<PluginInspect> {
        let status = self.plugin_status(plugin_id)?;
        let plugin_key = parse_plugin_key_for_lookup(plugin_id, "inspect plugin")?;
        let plugin = self.plugins_by_id.get(&plugin_key);
        let manifest = plugin
            .as_ref()
            .map(|plugin| plugin.manifest.clone())
            .or_else(|| self.prefetched_manifests.get(plugin_id).cloned());
        let authority = plugin.map(|plugin| plugin.authority_summary());
        let configured_plugin = self.configured_plugins.get(plugin_id).cloned().or_else(|| {
            plugin
                .as_ref()
                .map(|plugin| plugin.configured_plugin.clone())
        });
        let hooks = plugin
            .as_ref()
            .map(|plugin| match hook_registration_for_plugin(plugin) {
                Ok(registration) => vec![registration],
                Err(error) => {
                    tracing::error!(
                        plugin = %plugin.key(),
                        diagnostic = %error.diagnostic_message(),
                        "loaded plugin has invalid hook documentation",
                    );
                    Vec::new()
                }
            })
            .unwrap_or_default();
        let activation = configured_plugin.as_ref().map(|configured| {
            let blocked =
                self.activation_blocks
                    .get(plugin_id)
                    .map(|block| PluginActivationDiagnostic {
                        code: block.code.to_string(),
                        message: block.message.clone(),
                        dependencies: block
                            .dependencies
                            .iter()
                            .filter_map(|dependency| dependency.parse().ok())
                            .collect(),
                    });
            PluginActivationInspect {
                requires: configured.activation.requires.clone(),
                after: configured.activation.after.clone(),
                blocked,
            }
        });
        let services = manifest.as_ref().map(|manifest| {
            let imports = manifest
                .services
                .imports
                .iter()
                .cloned()
                .map(|declaration| {
                    let key = PluginServiceBindingKey {
                        consumer: plugin_id.to_string(),
                        service: declaration.id.clone(),
                        api_version: declaration.api_version,
                    };
                    let binding = self.service_bindings.get(&key);
                    let resolved_provider = binding.map(|binding| binding.provider.clone());
                    let methods = binding
                        .map(|binding| binding.methods.values().cloned().collect())
                        .unwrap_or_default();
                    let state = if resolved_provider.is_some() {
                        "bound"
                    } else if declaration.optional {
                        "unbound_optional"
                    } else if self
                        .activation_blocks
                        .get(plugin_id)
                        .is_some_and(|block| block.code.starts_with("service_"))
                    {
                        "blocked"
                    } else {
                        "unresolved"
                    };
                    PluginServiceImportInspect {
                        declaration,
                        resolved_provider,
                        methods,
                        state: state.to_string(),
                    }
                })
                .collect();
            PluginServiceInspect {
                exports: manifest.services.exports.clone(),
                imports,
            }
        });
        let effects = self._host_handle.effect_scope_inspect(&plugin_key);
        Some(PluginInspect {
            status,
            manifest,
            authority,
            hooks,
            configured_plugin,
            activation,
            services,
            effects,
        })
    }

    /// Native asynchronous `tool.before` dispatch.
    ///
    /// Handlers are registered once during Host construction, owned by their
    /// plugin effect scopes, and receive the latest transformed value. The
    /// first abort or transport/plugin error terminates later handlers.
    pub async fn dispatch_tool_before(
        &self,
        input: ToolBeforeInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ToolBeforeInput, PluginError> {
        if is_acp_session_id(input.session_id) {
            return Ok(input);
        }
        let report = self
            .tool_before_pipeline
            .dispatch(ToolBeforeDispatch {
                input,
                cancellation,
            })
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        match report.outcome {
            crate::event_pipeline::PluginTransformBailOutcome::Continue(dispatch) => {
                Ok(dispatch.input)
            }
            crate::event_pipeline::PluginTransformBailOutcome::Bail(ToolBeforeBail::Abort(
                reason,
            )) => Err(PluginError::internal(reason)),
            crate::event_pipeline::PluginTransformBailOutcome::Bail(ToolBeforeBail::Error(
                error,
            )) => Err(error),
        }
    }

    /// Native asynchronous `tool.after` dispatch for runtime request paths.
    pub async fn dispatch_tool_after(
        &self,
        input: ToolAfterInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ToolAfterInput, PluginError> {
        if is_acp_session_id(input.session_id) {
            return Ok(input);
        }
        let report = self
            .tool_after_pipeline
            .dispatch(ToolAfterDispatch {
                input,
                cancellation,
            })
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        Ok(report.value.input)
    }

    /// Invoke only the plugin that owns `registered_tool`. Rendering is a
    /// pure read-time projection; `None` means the plugin delegates to the
    /// host fallback chain.
    pub async fn render_tool(
        &self,
        registered_tool: &RegisteredTool,
        mut input: crate::sdk::ToolRenderInput,
    ) -> Result<Option<crate::sdk::ToolRenderOutput>, PluginError> {
        let plugin = self
            .plugins_by_id
            .get(registered_tool.plugin_key())
            .cloned()
            .ok_or_else(|| {
                PluginError::internal(format!(
                    "plugin `{}` not loaded",
                    registered_tool.plugin_full_name()
                ))
            })?;
        input.tool_name = registered_tool.tool_name().to_owned();
        let params = serde_json::to_value(&input)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let value = self
            .call_hook_with_default_context(
                &plugin,
                method::HOOK_TOOL_RENDER,
                params,
                self.timeouts.fast_or(Duration::from_secs(10)),
            )
            .await
            .map_err(transport_to_plugin_error)?;
        serde_json::from_value(value).map_err(|error| PluginError::invalid_params_error(&error))
    }

    /// Native asynchronous tool invocation. This is the canonical runtime
    /// entry point; cancellation and the per-tool deadline are polled by the
    /// same Tokio runtime that owns the transport.
    pub async fn invoke_tool(
        &self,
        registered_tool: &RegisteredTool,
        mut input: ToolInvokeInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ToolInvokeOutput, PluginError> {
        let (plugin, context) = self.prepare_tool_invocation(registered_tool, &mut input)?;
        let timeout = self.tool_invoke_timeout(registered_tool);
        let invoke = Box::pin(self._host_handle.run_in_authorized_callback_context(
            registered_tool.plugin_key(),
            context,
            dispatcher::invoke_tool_with_timeout(plugin, input, timeout),
        ));
        let mut output = await_transport_with_cancellation(cancellation, invoke)
            .await
            .map_err(transport_to_plugin_error)?;
        validate_tool_payload(registered_tool, &mut output.payload)?;
        Ok(output)
    }

    fn prepare_tool_invocation(
        &self,
        registered_tool: &RegisteredTool,
        input: &mut ToolInvokeInput,
    ) -> Result<(&LoadedPlugin, HostCallbackContext), PluginError> {
        registered_tool
            .validate_input(&input.input)
            .map_err(PluginError::invalid_params)?;
        let plugin = self
            .plugins_by_id
            .get(registered_tool.plugin_key())
            .ok_or_else(|| {
                PluginError::internal(format!(
                    "plugin `{}` not loaded",
                    registered_tool.plugin_full_name()
                ))
            })?;
        // Use the plugin's declared name even if the caller supplied an alias.
        input.tool_name = registered_tool.tool_name().to_owned();
        let mcp_app =
            host_api::mcp_app_request_binding(&registered_tool.plugin_full_name(), input)?;
        Ok((
            plugin,
            HostCallbackContext {
                mcp_app,
                caller: input.caller.clone(),
                session_id: Some(input.session_id),
                call_id: Some(input.call_id),
                workspace_root: Some(input.workspace_root.clone()),
                tool_name: Some(input.tool_name.clone()),
                ..Default::default()
            },
        ))
    }

    /// Registers an around-middleware handler on the command dispatch pipeline,
    /// owned by `plugin_id`'s active effect scope.
    pub fn register_command_middleware<F, Fut>(
        &self,
        owner_plugin_id: &str,
        priority: i32,
        label: impl Into<String>,
        handler: F,
    ) -> Result<crate::event_pipeline::PluginPipelineRegistration, PluginError>
    where
        F: Fn(
                CommandDispatch,
                crate::event_pipeline::PluginAroundNext<CommandDispatch, CommandResult, PluginError>,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: std::future::Future<Output = Result<CommandResult, PluginError>> + Send + 'static,
    {
        let owner: PluginKey = owner_plugin_id.parse().map_err(|error| {
            PluginError::invalid_params(format!("invalid middleware owner plugin id: {error}"))
        })?;
        let scope = self._host_handle.effect_scope(&owner).ok_or_else(|| {
            PluginError::not_implemented(format!(
                "plugin `{owner_plugin_id}` has no active effect scope"
            ))
        })?;
        self.command_pipeline
            .register(&scope, priority, label, handler)
            .map_err(|error| PluginError::internal_error(&error))
    }

    /// Invokes a plugin-declared slash command through the command middleware
    /// pipeline and delivers `command/invoke` to the owning plugin transport.
    pub async fn invoke_plugin_command_async(
        &self,
        plugin_id: &str,
        mut input: CommandInvokeInput,
    ) -> Result<CommandResult, PluginError> {
        let plugin_key: PluginKey = plugin_id
            .parse()
            .map_err(|err| PluginError::invalid_params(format!("invalid plugin id: {err}")))?;
        let plugin = self
            .plugins_by_id
            .get(&plugin_key)
            .cloned()
            .ok_or_else(|| {
                PluginError::not_implemented(format!("plugin `{plugin_id}` not loaded"))
            })?;
        if input.command_id.is_empty() {
            return Err(PluginError::invalid_params(
                "command_id must not be empty".to_string(),
            ));
        }
        let definition = self
            .resolve_command(plugin_id, input.command_id.as_str())
            .ok_or_else(|| {
                PluginError::not_implemented(format!(
                    "plugin `{plugin_id}` does not declare command `{}`",
                    input.command_id
                ))
            })?;
        if !matches!(&definition.target, crate::sdk::CommandTarget::Method { .. }) {
            return Err(PluginError::invalid_params(format!(
                "command `{}` is tool-backed and must execute through the Runtime command resolver",
                input.command_id
            )));
        }
        let input_is_empty = input.input.is_null()
            || input
                .input
                .as_object()
                .is_some_and(serde_json::Map::is_empty);
        input.input = if input_is_empty && !input.raw.trim().is_empty() {
            definition.input.parse_shorthand(input.raw.as_str())
        } else if input_is_empty {
            definition.input.default_value()
        } else {
            definition
                .input
                .validate_value(&input.input)
                .map(|()| input.input.clone())
        }
        .map_err(|error| PluginError::invalid_params_error(&error))?;

        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let contract = definition.input.clone();
        let skip_middleware = input.session_id.is_some_and(is_acp_session_id);
        let dispatch = CommandDispatch::new(plugin_key.clone(), input);
        let host_handle = Arc::clone(&self._host_handle);
        let invoke = move |dispatch: CommandDispatch| {
            let plugin = Arc::clone(&plugin);
            let contract = contract.clone();
            let host_handle = Arc::clone(&host_handle);
            async move {
                let plugin_key = dispatch.plugin_id().clone();
                let command_id = dispatch.command_id().to_string();
                let input = dispatch.into_input();
                contract
                    .validate_value(&input.input)
                    .map_err(|error| PluginError::invalid_params_error(&error))?;
                let session_id = input.session_id;
                let call_id = input.call_id;
                let workspace_root = input.workspace_root.clone();
                let params = serde_json::to_value(&input)
                    .map_err(|error| PluginError::invalid_params_error(&error))?;
                let value = host_handle
                    .run_in_authorized_callback_context(
                        &plugin_key,
                        HostCallbackContext {
                            session_id,
                            call_id,
                            workspace_root,
                            tool_name: None,
                            ..Default::default()
                        },
                        call_with_timeout(&plugin, method::COMMAND_INVOKE, params, timeout),
                    )
                    .await
                    .map_err(transport_to_plugin_error)?;
                let result: CommandResult = serde_json::from_value(value).map_err(|error| {
                    PluginError::invalid_params(format!(
                        "invalid command result for `{command_id}`: {error}"
                    ))
                })?;
                result.validate().map_err(|error| {
                    PluginError::invalid_params(format!(
                        "invalid command result for `{command_id}`: {error}"
                    ))
                })?;
                Ok(result)
            }
        };
        let result = if skip_middleware {
            invoke(dispatch).await
        } else {
            self.command_pipeline.dispatch(dispatch, invoke).await
        }?;
        result.validate().map_err(|error| {
            PluginError::invalid_params(format!(
                "command middleware produced an invalid result for `{}`: {error}",
                definition.id
            ))
        })?;
        Ok(result)
    }

    pub(super) fn tool_invoke_timeout(&self, registered_tool: &RegisteredTool) -> Duration {
        let base = self.timeouts.tool_invoke_or(Duration::from_secs(300));
        // Interactive and agent tools need long-lived budgets; these are
        // declared on the tool's tags, not static capabilities.
        let tags = registered_tool.effective_tags();
        if crate::sdk::ToolTag::is_interactive(&tags) || crate::sdk::ToolTag::is_agent(&tags) {
            return base.max(Duration::from_secs(60 * 60 * 24));
        }
        base
    }

    /// Invoke a tool as a stream using the configured tool execution budget.
    /// Transports without native streaming return the unary output as the
    /// terminal result.
    pub async fn invoke_tool_stream(
        &self,
        registered_tool: &RegisteredTool,
        input: ToolInvokeInput,
    ) -> Result<ToolInvokeStream, PluginError> {
        self.invoke_tool_stream_with_deadline(registered_tool, input, None)
            .await
    }

    /// One permission-aware plugin budget covers setup through terminal
    /// delivery. The optional caller deadline bounds the whole call, including
    /// permission review. A timeout during setup fails this call; a timeout
    /// after setup arrives on `end` and cancels the transport request.
    /// Dropping the setup future or the terminal receiver cancels the call.
    /// The chunk receiver can be dropped independently of the terminal result.
    pub async fn invoke_tool_stream_with_deadline(
        &self,
        registered_tool: &RegisteredTool,
        mut input: ToolInvokeInput,
        caller_deadline: Option<Instant>,
    ) -> Result<ToolInvokeStream, PluginError> {
        let (plugin, context) = self.prepare_tool_invocation(registered_tool, &mut input)?;
        let timeout = self.tool_invoke_timeout(registered_tool);
        let (context, callback_authority) = self
            ._host_handle
            .issue_callback_authority(registered_tool.plugin_key(), context);
        let (stream, deadline) = callback_authority
            .completion
            .completion
            .scope(host_api::run_in_isolated_host_callback_context(
                context.clone(),
                async {
                    let deadline = Deadline::new(timeout);
                    let stream = within_tool_stream_deadline(&deadline, caller_deadline, async {
                        plugin
                            .transport
                            .invoke_stream(input.clone())
                            .await
                            .map_err(transport_to_plugin_error)
                    })
                    .await?;
                    Ok::<_, PluginError>((stream, deadline))
                },
            ))
            .await?;
        if let Some(stream) = stream {
            let stream_id = stream.stream_id;
            let chunks = stream.chunks;
            let native_end = stream.end;
            let (mut end_tx, end_rx) = tokio::sync::oneshot::channel();
            let stream_id_for_task = stream_id.clone();
            let definition = registered_tool.clone();
            tokio::spawn(async move {
                // Keep callback authority until the transport reports a
                // terminal stream result; chunk consumers may stop earlier.
                let result = tokio::select! {
                    biased;
                    _ = end_tx.closed() => return,
                    result = host_api::run_in_isolated_host_callback_context(
                        context,
                        within_tool_stream_deadline(&deadline, caller_deadline, async move {
                            native_end.await.map_err(|error| PluginError::internal(format!(
                                "plugin stream ended without a terminal result: {error}"
                            )))?
                        }),
                    ) => result,
                };
                let result = result.and_then(|mut output| {
                    validate_tool_payload(&definition, &mut output.payload)?;
                    Ok(output)
                });
                drop(callback_authority);
                if end_tx.send(result).is_err() {
                    tracing::debug!(
                        stream_id = %stream_id_for_task,
                        "plugin transport stream terminal-result receiver was dropped"
                    );
                }
            });
            return Ok(ToolInvokeStream {
                stream_id,
                chunks,
                end: end_rx,
            });
        }

        let mut result = callback_authority
            .completion
            .completion
            .scope(host_api::run_in_isolated_host_callback_context(
                context,
                within_tool_stream_deadline(&deadline, caller_deadline, async {
                    plugin
                        .transport
                        .invoke_tool(input)
                        .await
                        .map_err(transport_to_plugin_error)
                }),
            ))
            .await?;
        validate_tool_payload(registered_tool, &mut result.payload)?;

        let (tx, rx) = tokio::sync::mpsc::channel::<ToolStreamChunk>(8);
        let (end_tx, end_rx) = tokio::sync::oneshot::channel();
        let stream_id = format!("emu-{}", uuid::Uuid::new_v4().simple());
        drop(tx);
        if end_tx
            .send(Ok(ToolStreamEnd::from_output(stream_id.clone(), result)))
            .is_err()
        {
            tracing::debug!(
                stream_id,
                "emulated plugin stream terminal-result receiver was dropped"
            );
        }
        Ok(ToolInvokeStream {
            stream_id,
            chunks: rx,
            end: end_rx,
        })
    }

    /// Dispatches `shell.env` hooks in activation order, accumulating
    /// environment variable patches for shell execution.
    pub async fn dispatch_shell_env(
        &self,
        input: ShellEnvInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ShellEnvPatch, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let mut set = std::collections::BTreeMap::new();
        let mut unset = Vec::new();
        for plugin in self.hook_plugins(input.session_id) {
            if !plugin.subscribes(HookSubscription::SHELL_ENV) {
                continue;
            }
            let params = serde_json::to_value(&input)?;
            let result = await_transport_with_cancellation(
                cancellation.clone(),
                self.call_session_hook(
                    plugin,
                    method::HOOK_SHELL_ENV,
                    params,
                    timeout,
                    input.session_id,
                ),
            )
            .await
            .map_err(transport_to_plugin_error)?;
            if matches!(&result, serde_json::Value::Null) {
                continue;
            }
            let patch: Option<ShellEnvPatch> = serde_json::from_value(result)
                .map_err(|error| PluginError::invalid_params_error(&error))?;
            if let Some(p) = patch {
                for (k, v) in p.set {
                    set.insert(k, v);
                }
                for k in p.unset {
                    set.remove(&k);
                    unset.push(k);
                }
            }
        }
        Ok(ShellEnvPatch { set, unset })
    }

    // -------------- async-only helpers for chat / permission etc. --------------

    /// Dispatches `chat.message` hooks in activation order, allowing plugins
    /// to inspect or transform chat message content and metadata.
    pub async fn dispatch_chat_message(
        &self,
        input: ChatMessageInput,
    ) -> Result<ChatMessageInput, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(30));
        let session_id = Some(input.session_id);
        let mut runs = Vec::new();
        let result = self
            .chain_patch_with_default_context::<ChatMessageInput, ChatMessagePatch, _>(
                method::HOOK_CHAT_MESSAGE,
                HookSubscription::CHAT_MESSAGE,
                timeout,
                input,
                |inp, patch| {
                    if let Some(m) = patch.message {
                        inp.message = m;
                    }
                    if patch.drop {
                        inp.message.content = serde_json::Value::Null;
                    }
                },
                session_id,
                &mut runs,
            )
            .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    /// Dispatches `chat.params` hooks to transform model request parameters.
    pub async fn dispatch_chat_params(
        &self,
        input: ChatParamsInput,
    ) -> Result<ChatParamsInput, PluginError> {
        self.dispatch_chat_params_cancellable(input, None).await
    }

    /// Dispatches `chat.params` hooks with cooperative `cancellation`.
    pub async fn dispatch_chat_params_cancellable(
        &self,
        input: ChatParamsInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ChatParamsInput, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(30));
        let session_id = input.session_id;
        let mut runs = Vec::new();
        let result = await_transport_with_cancellation(
            cancellation,
            self.chain_patch_with_default_context::<ChatParamsInput, ChatParamsPatch, _>(
                method::HOOK_CHAT_PARAMS,
                HookSubscription::CHAT_PARAMS,
                timeout,
                input,
                |inp, patch| {
                    if let Some(p) = patch.params {
                        merge_json(&mut inp.params, p);
                    }
                },
                session_id,
                &mut runs,
            ),
        )
        .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    /// Dispatches `chat.headers` hooks to transform outbound provider HTTP headers.
    pub async fn dispatch_chat_headers(
        &self,
        input: ChatHeadersInput,
    ) -> Result<ChatHeadersInput, PluginError> {
        self.dispatch_chat_headers_cancellable(input, None).await
    }

    /// Dispatches `chat.headers` hooks with cooperative `cancellation`.
    pub async fn dispatch_chat_headers_cancellable(
        &self,
        input: ChatHeadersInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<ChatHeadersInput, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(30));
        let session_id = Some(input.session_id);
        let mut runs = Vec::new();
        let result = await_transport_with_cancellation(
            cancellation,
            dispatcher::chain_patch_in_context::<ChatHeadersInput, ChatHeadersPatch, _, _>(
                self.hook_plugins(session_id),
                method::HOOK_CHAT_HEADERS,
                HookSubscription::CHAT_HEADERS,
                timeout,
                input,
                |inp, patch| {
                    for (k, v) in patch.set {
                        inp.headers.insert(k, v);
                    }
                    for k in patch.remove {
                        inp.headers.remove(&k);
                    }
                },
                |plugin, input| {
                    Some(HostCallbackContext {
                        plugin_id: Some(plugin.key().to_string()),
                        session_id: Some(input.session_id),
                        ..Default::default()
                    })
                },
                Some(&self._host_handle),
                session_id,
                &mut runs,
            ),
        )
        .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    /// Dispatches `chat.system.transform` hooks to inspect or augment the
    /// system prompt segments before model execution.
    pub async fn dispatch_chat_system_transform(
        &self,
        input: ChatSystemTransformInput,
    ) -> Result<ChatSystemTransformInput, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(30));
        let session_id = Some(input.session_id);
        let mut runs = Vec::new();
        let result = dispatcher::chain_patch_in_context::<
            ChatSystemTransformInput,
            ChatSystemTransformPatch,
            _,
            _,
        >(
            self.hook_plugins(session_id),
            method::HOOK_CHAT_SYSTEM_TRANSFORM,
            HookSubscription::CHAT_SYSTEM_TRANSFORM,
            timeout,
            input,
            |inp, patch| {
                if let Some(p) = patch.prepend {
                    inp.current_system = format!("{p}\n{}", inp.current_system);
                }
                if let Some(a) = patch.append {
                    inp.current_system = format!("{}\n{a}", inp.current_system);
                }
                if let Some(s) = patch.system {
                    inp.current_system = s;
                }
            },
            |plugin, input| {
                Some(HostCallbackContext {
                    plugin_id: Some(plugin.key().to_string()),
                    session_id: Some(input.session_id),
                    ..Default::default()
                })
            },
            Some(&self._host_handle),
            session_id,
            &mut runs,
        )
        .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    /// Broadcasts a `notification` event to all subscribed plugins.
    pub async fn broadcast_notification(&self, input: NotificationInput) {
        let timeout = Duration::from_secs(5);
        let mut notifications = Vec::new();
        for plugin in self.hook_plugins(input.session_id) {
            if !plugin.subscribes(HookSubscription::NOTIFICATION) {
                continue;
            }
            let input = input.clone();
            let plugin = plugin.clone();
            notifications.push(async move {
                let plugin_id = plugin.key();
                let params = match serde_json::to_value(&input) {
                    Ok(v) => v,
                    Err(error) => {
                        tracing::error!(
                            plugin_id = %plugin_id,
                            hook = method::HOOK_NOTIFICATION,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to serialize plugin notification hook payload",
                                &error,
                            ),
                            "plugin notification hook payload serialization failed"
                        );
                        return;
                    }
                };
                // One-way: `notify` returns when the frame is written, not
                // when the plugin finishes handling it. A callback authority
                // minted here would be revoked before the handler could use
                // it, so this hook deliberately carries no callback authority.
                match tokio::time::timeout(
                    timeout,
                    plugin.transport.notify(method::HOOK_NOTIFICATION, params),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method::HOOK_NOTIFICATION,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "plugin notification hook delivery failed",
                            &error,
                        ),
                        "best-effort plugin notification was not delivered"
                    ),
                    Err(error) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method::HOOK_NOTIFICATION,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "plugin notification hook timed out after 5 seconds",
                            &error,
                        ),
                        "best-effort plugin notification timed out"
                    ),
                }
            });
        }
        futures_util::future::join_all(notifications).await;
    }

    /// Dispatches `command.before` hooks before executing a slash command,
    /// allowing plugins to rewrite arguments, short-circuit with a response,
    /// or abort execution.
    pub async fn dispatch_command_before(
        &self,
        input: CommandBeforeInput,
    ) -> Result<CommandBeforeOutcome, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let session_id = input.session_id;
        let mut current = input;
        for plugin in self.hook_plugins(session_id) {
            if !plugin.subscribes(HookSubscription::COMMAND_BEFORE) {
                continue;
            }
            let plugin_id = plugin.key().to_string();
            let params = serde_json::to_value(&current)
                .map_err(|e| PluginError::invalid_params_error(&e))?;
            let context = HostCallbackContext {
                plugin_id: Some(plugin_id.clone()),
                session_id: current.session_id,
                call_id: current.call_id,
                workspace_root: current.workspace_root.clone(),
                ..HostCallbackContext::default()
            };
            let call = call_with_timeout(plugin, method::HOOK_COMMAND_BEFORE, params, timeout);
            let v = match self
                ._host_handle
                .run_in_authorized_callback_context(&plugin.key(), context, call)
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.push_hook_runs(vec![dispatcher::transport_failure_record(
                        "command.before",
                        &plugin_id,
                        session_id,
                        &err,
                    )]);
                    return Err(transport_to_plugin_error(err));
                }
            };
            if matches!(&v, serde_json::Value::Null) {
                // No-op run; not recorded as transcript activity.
                continue;
            }
            let resp: Option<CommandBeforeResponse> =
                serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))?;
            match resp {
                Some(CommandBeforeResponse::Abort { reason }) => {
                    self.push_hook_runs(vec![HookRunRecord::new(
                        "command.before",
                        &plugin_id,
                        session_id,
                        HookRunStatus::Applied,
                        format!("command.before hook aborted command: {reason}"),
                        Some(reason.clone()),
                    )]);
                    return Ok(CommandBeforeOutcome::Abort(reason));
                }
                Some(CommandBeforeResponse::Patch(p)) => {
                    self.push_hook_runs(vec![HookRunRecord::new(
                        "command.before",
                        &plugin_id,
                        session_id,
                        HookRunStatus::Applied,
                        "command.before hook ran",
                        None,
                    )]);
                    if let Some(c) = p.command {
                        current.command = c;
                    }
                    if let Some(a) = p.args {
                        current.args = a;
                    }
                    if let Some(c) = p.cwd {
                        current.cwd = c;
                    }
                    if let Some(env) = p.env {
                        for (k, v) in env {
                            current.env.insert(k, v);
                        }
                    }
                }
                None => {
                    // No-op run; not recorded as transcript activity.
                }
            }
        }
        Ok(CommandBeforeOutcome::Continue(current))
    }

    /// Dispatches `provider.list` hooks so plugins can filter or augment the
    /// discovered provider catalog.
    pub async fn dispatch_provider_list(
        &self,
        input: ProviderListInput,
    ) -> Result<ProviderListPatch, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let mut add = Vec::new();
        let mut remove = Vec::new();
        for plugin in &self.plugins {
            if !plugin.subscribes(HookSubscription::PROVIDER_LIST) {
                continue;
            }
            let plugin_id = plugin.key().to_string();
            let params =
                serde_json::to_value(&input).map_err(|e| PluginError::invalid_params_error(&e))?;
            let v = match self
                .call_hook_with_default_context(plugin, method::HOOK_PROVIDER_LIST, params, timeout)
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.push_hook_runs(vec![dispatcher::transport_failure_record(
                        "provider.list",
                        &plugin_id,
                        None,
                        &err,
                    )]);
                    return Err(transport_to_plugin_error(err));
                }
            };
            if matches!(&v, serde_json::Value::Null) {
                // No-op run; not recorded as transcript activity.
                continue;
            }
            let patch: Option<ProviderListPatch> =
                serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))?;
            if let Some(p) = patch {
                self.push_hook_runs(vec![HookRunRecord::new(
                    "provider.list",
                    &plugin_id,
                    None,
                    HookRunStatus::Applied,
                    "provider.list hook ran",
                    None,
                )]);
                add.extend(p.add);
                remove.extend(p.remove);
            }
        }
        Ok(ProviderListPatch { add, remove })
    }

    /// Dispatches `config` hooks so plugins can inspect or patch runtime
    /// configuration payloads.
    pub async fn dispatch_config(&self, input: ConfigInput) -> Result<ConfigInput, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let mut runs = Vec::new();
        let result = self
            .chain_patch_with_default_context::<ConfigInput, ConfigPatch, _>(
                method::HOOK_CONFIG,
                HookSubscription::CONFIG,
                timeout,
                input,
                |inp, patch| {
                    if let Some(m) = patch.merge {
                        merge_json(&mut inp.current, m);
                    }
                },
                None,
                &mut runs,
            )
            .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    // ── run lifecycle ──────────────────────────────────────────────────────

    /// Broadcasts `run.pre` to all subscribed plugins before an agent run starts.
    pub async fn broadcast_pre_run(&self, input: PreRunInput) {
        self.broadcast_lifecycle(
            method::HOOK_PRE_RUN,
            HookSubscription::PRE_RUN,
            input.session_id,
            input,
        )
        .await;
    }

    /// Broadcasts `run.post` to all subscribed plugins after an agent run finishes.
    pub async fn broadcast_post_run(&self, input: PostRunInput) {
        self.broadcast_lifecycle(
            method::HOOK_POST_RUN,
            HookSubscription::POST_RUN,
            input.session_id,
            input,
        )
        .await;
    }

    async fn broadcast_lifecycle<T>(
        &self,
        method: &'static str,
        subscription: HookSubscription,
        session_id: i64,
        input: T,
    ) where
        T: serde::Serialize + Clone + Send + 'static,
    {
        let timeout = Duration::from_secs(5);
        let mut notifications = Vec::new();
        for plugin in self.hook_plugins(Some(session_id)) {
            if !plugin.subscribes(subscription) {
                continue;
            }
            let input = input.clone();
            let plugin = plugin.clone();
            notifications.push(async move {
                let plugin_id = plugin.key();
                let params = match serde_json::to_value(&input) {
                    Ok(v) => v,
                    Err(error) => {
                        tracing::error!(
                            plugin_id = %plugin_id,
                            hook = method,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to serialize best-effort plugin hook payload",
                                &error,
                            ),
                            "best-effort plugin hook payload serialization failed"
                        );
                        return;
                    }
                };
                // One-way observer: `notify` completes when the frame is
                // written, so a callback authority minted for it would be
                // revoked before the handler ran. These hooks stay
                // observation-only until a bounded one-way authority exists.
                match tokio::time::timeout(timeout, plugin.transport.notify(method, params)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "best-effort plugin hook delivery failed",
                            &error,
                        ),
                        "best-effort plugin hook was not delivered"
                    ),
                    Err(error) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "best-effort plugin hook timed out after 5 seconds",
                            &error,
                        ),
                        "best-effort plugin hook timed out"
                    ),
                }
            });
        }
        futures_util::future::join_all(notifications).await;
    }

    // ── session.start ──────────────────────────────────────────────────────

    /// Dispatches `session.start` hooks when a session starts or resumes,
    /// returning accumulated session-start patches.
    pub async fn dispatch_session_start(
        &self,
        input: SessionStartInput,
    ) -> Result<SessionStartPatch, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(5));
        let session_id = Some(input.session_id);
        let mut additional_context: Option<String> = None;
        let mut initial_user_message = None;
        for plugin in self.hook_plugins(session_id) {
            if !plugin.subscribes(HookSubscription::SESSION_START) {
                continue;
            }
            let plugin_id = plugin.key().to_string();
            let params =
                serde_json::to_value(&input).map_err(|e| PluginError::invalid_params_error(&e))?;
            let v = match self
                .call_session_hook(
                    plugin,
                    method::HOOK_SESSION_START,
                    params,
                    timeout,
                    session_id,
                )
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.push_hook_runs(vec![dispatcher::transport_failure_record(
                        "session.start",
                        &plugin_id,
                        session_id,
                        &err,
                    )]);
                    return Err(transport_to_plugin_error(err));
                }
            };
            if matches!(&v, serde_json::Value::Null) {
                // No-op run; only effective runs (and failures) are recorded
                // as transcript activity.
                continue;
            }
            let patch: Option<SessionStartPatch> =
                serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))?;
            if let Some(p) = patch {
                self.push_hook_runs(vec![HookRunRecord::new(
                    "session.start",
                    &plugin_id,
                    session_id,
                    HookRunStatus::Applied,
                    "session.start hook ran",
                    None,
                )]);
                if let Some(ctx) = p.additional_context {
                    let existing = additional_context.get_or_insert_with(String::new);
                    if !existing.is_empty() {
                        existing.push('\n');
                    }
                    existing.push_str(&ctx);
                }
                if p.initial_user_message.is_some() {
                    initial_user_message = p.initial_user_message;
                }
            }
        }
        Ok(SessionStartPatch {
            additional_context,
            initial_user_message,
        })
    }

    // ── session.end ────────────────────────────────────────────────────────

    /// Broadcasts `session.end` to all subscribed plugins when a session closes.
    pub async fn broadcast_session_end(&self, input: SessionEndInput) {
        let timeout = Duration::from_secs(5);
        let mut notifications = Vec::new();
        for plugin in self.hook_plugins(Some(input.session_id)) {
            if !plugin.subscribes(HookSubscription::SESSION_END) {
                continue;
            }
            let input = input.clone();
            let plugin = plugin.clone();
            let host_handle = Arc::clone(&self._host_handle);
            notifications.push(async move {
                let params = match serde_json::to_value(&input) {
                    Ok(v) => v,
                    Err(error) => {
                        return HookRunRecord::new(
                            "session.end",
                            plugin.key().to_string(),
                            Some(input.session_id),
                            HookRunStatus::Failed,
                            "session.end hook input serialization failed",
                            Some(error.to_string()),
                        );
                    }
                };
                let context = HostCallbackContext {
                    plugin_id: Some(plugin.key().to_string()),
                    session_id: Some(input.session_id),
                    ..Default::default()
                };
                let notified = tokio::time::timeout(
                    timeout,
                    host_handle.run_in_authorized_callback_context(
                        &plugin.key(),
                        context,
                        plugin.transport.notify(method::HOOK_SESSION_END, params),
                    ),
                )
                .await;
                if notified.is_ok() {
                    HookRunRecord::new(
                        "session.end",
                        plugin.key().to_string(),
                        Some(input.session_id),
                        HookRunStatus::Applied,
                        "session.end hook notified",
                        None,
                    )
                } else {
                    HookRunRecord::new(
                        "session.end",
                        plugin.key().to_string(),
                        Some(input.session_id),
                        HookRunStatus::TimedOut,
                        "session.end hook timed out",
                        None,
                    )
                }
            });
        }
        let records = futures_util::future::join_all(notifications).await;
        self.push_hook_runs(records);
        let scope = PluginScopeKey::session(input.session_id);
        self._host_handle.dispose_tool_scope(&scope);
        self.command_registry.clear_scope_tree(&scope);
    }

    // ── prompt.submit ─────────────────────────────────────────────────

    /// Dispatches `user.prompt.submit` hooks before a user prompt enters the
    /// model loop.
    pub async fn dispatch_user_prompt_submit(
        &self,
        input: UserPromptSubmitInput,
    ) -> Result<UserPromptSubmitInput, PluginError> {
        self.dispatch_user_prompt_submit_cancellable(input, None)
            .await
    }

    /// Dispatches `user.prompt.submit` hooks with cooperative `cancellation`,
    /// allowing plugins to augment or block the submitted prompt.
    pub async fn dispatch_user_prompt_submit_cancellable(
        &self,
        input: UserPromptSubmitInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<UserPromptSubmitInput, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(5));
        let session_id = Some(input.session_id);
        let mut current = input;
        for plugin in self.hook_plugins(session_id) {
            if !plugin.subscribes(HookSubscription::USER_PROMPT_SUBMIT) {
                continue;
            }
            let plugin_id = plugin.key().to_string();
            let params = serde_json::to_value(&current)
                .map_err(|e| PluginError::invalid_params_error(&e))?;
            let v = match await_transport_with_cancellation(
                cancellation.clone(),
                self.call_session_hook(
                    plugin,
                    method::HOOK_USER_PROMPT_SUBMIT,
                    params,
                    timeout,
                    Some(current.session_id),
                ),
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.push_hook_runs(vec![dispatcher::transport_failure_record(
                        "prompt.submit",
                        &plugin_id,
                        session_id,
                        &err,
                    )]);
                    return Err(transport_to_plugin_error(err));
                }
            };
            if matches!(&v, serde_json::Value::Null) {
                // No-op run; only effective runs (block/rewrite) and failures
                // are recorded as transcript activity.
                continue;
            }
            let patch: Option<UserPromptSubmitPatch> =
                serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))?;
            if let Some(p) = patch {
                if let Some(r) = p.block_reason {
                    self.push_hook_runs(vec![HookRunRecord::new(
                        "prompt.submit",
                        &plugin_id,
                        session_id,
                        HookRunStatus::Applied,
                        format!("prompt.submit hook blocked prompt: {r}"),
                        Some(r.clone()),
                    )]);
                    return Err(PluginError::internal(format!("prompt blocked: {r}")));
                }
                self.push_hook_runs(vec![HookRunRecord::new(
                    "prompt.submit",
                    &plugin_id,
                    session_id,
                    HookRunStatus::Applied,
                    "prompt.submit hook ran",
                    None,
                )]);
                if let Some(text) = p.prompt {
                    current.prompt = text;
                }
                if let Some(ctx) = p.additional_context {
                    current.prompt.push('\n');
                    current.prompt.push_str(&ctx);
                }
            }
        }
        Ok(current)
    }

    // ── tool.failure ───────────────────────────────────────────────

    /// Broadcasts `tool.failure` to all subscribed plugins after a tool call fails.
    pub async fn broadcast_tool_failure(&self, input: ToolFailureInput) {
        let timeout = Duration::from_secs(5);
        let mut notifications = Vec::new();
        for plugin in self.hook_plugins(Some(input.session_id)) {
            if !plugin.subscribes(HookSubscription::TOOL_FAILURE) {
                continue;
            }
            let input = input.clone();
            let plugin = plugin.clone();
            notifications.push(async move {
                let plugin_id = plugin.key();
                let params = match serde_json::to_value(&input) {
                    Ok(v) => v,
                    Err(error) => {
                        tracing::error!(
                            plugin_id = %plugin_id,
                            hook = method::HOOK_TOOL_FAILURE,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to serialize plugin tool-failure hook payload",
                                &error,
                            ),
                            "plugin tool-failure hook payload serialization failed"
                        );
                        return;
                    }
                };
                match tokio::time::timeout(
                    timeout,
                    plugin.transport.notify(method::HOOK_TOOL_FAILURE, params),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method::HOOK_TOOL_FAILURE,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "plugin tool-failure hook delivery failed",
                            &error,
                        ),
                        "best-effort plugin tool-failure notification was not delivered"
                    ),
                    Err(error) => tracing::warn!(
                        plugin_id = %plugin_id,
                        hook = method::HOOK_TOOL_FAILURE,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "plugin tool-failure hook timed out after 5 seconds",
                            &error,
                        ),
                        "best-effort plugin tool-failure notification timed out"
                    ),
                }
            });
        }
        futures_util::future::join_all(notifications).await;
    }

    // ── tool.definition ────────────────────────────────────────────────────

    /// Dispatches `tool.definition` hooks for a single tool definition so
    /// plugins can adjust its schema or presentation metadata.
    pub async fn dispatch_tool_definition(
        &self,
        input: ToolDefinitionInput,
        session_id: Option<i64>,
        workspace_root: Option<String>,
    ) -> Result<ToolDefinitionInput, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(10));
        let mut runs = Vec::new();
        let result =
            dispatcher::chain_patch_in_context::<ToolDefinitionInput, ToolDefinitionPatch, _, _>(
                self.hook_plugins(session_id),
                method::HOOK_TOOL_DEFINITION,
                HookSubscription::TOOL_DEFINITION,
                timeout,
                input,
                |inp, patch| {
                    if let Some(summary) = patch.summary {
                        inp.summary = summary;
                    }
                    if patch.help.is_some() {
                        inp.help = patch.help;
                    }
                    if let Some(s) = patch.input_schema {
                        inp.input_schema = s;
                    }
                },
                |plugin, input| {
                    Some(tool_hook_context(
                        plugin,
                        input.tool_name(),
                        session_id,
                        None,
                        workspace_root.clone(),
                    ))
                },
                Some(&self._host_handle),
                None,
                &mut runs,
            )
            .await;
        // tool.definition runs once per registered tool per tool-request
        // computation; recording them as transcript activity would flood the
        // session with thousands of "no change" parts every turn. The chain
        // still applies its patches — only the runs are discarded, like
        // tool.after.
        let _ = runs;
        result.map_err(transport_to_plugin_error)
    }

    /// Apply `tool.definition` hooks to one registry snapshot while crossing
    /// the async boundary only once. Catalog consumers commonly need every
    /// definition together; entering a blocking runtime once per tool causes
    /// unnecessary scheduler churn and can exhaust the blocking pool when
    /// several catalog readers run concurrently.
    pub async fn dispatch_tool_definitions(
        &self,
        inputs: Vec<ToolDefinitionInput>,
        session_id: Option<i64>,
        workspace_root: Option<String>,
    ) -> Vec<Result<ToolDefinitionInput, PluginError>> {
        if self.hook_plugins(session_id).is_empty() {
            return inputs.into_iter().map(Ok).collect();
        }
        const CATALOG_DEADLINE: Duration = Duration::from_secs(5);
        let input_count = inputs.len();
        let dispatch = async {
            let mut outputs = Vec::with_capacity(input_count);
            for input in inputs {
                outputs.push(
                    self.dispatch_tool_definition(input, session_id, workspace_root.clone())
                        .await,
                );
            }
            outputs
        };
        match tokio::time::timeout(CATALOG_DEADLINE, dispatch).await {
            Ok(outputs) => outputs,
            Err(error) => (0..input_count)
                .map(|_| {
                    Err(PluginError::timeout_with_public_detail(
                        agena_failure::diagnostic::format_error_chain_with_context(
                            format!(
                                "tool.definition catalog pass for {input_count} inputs did not complete within {}ms",
                                CATALOG_DEADLINE.as_millis()
                            ),
                            &error,
                        ),
                        "Plugin tool definitions could not be loaded in time. Retry after the plugin finishes starting.",
                    ))
                })
                .collect(),
        }
    }

    // ── agent.stop ─────────────────────────────────────────────────────────

    /// Dispatches `agent.stop` hooks to determine whether any plugin wants to
    /// block stopping and inject a continuation prompt.
    pub async fn dispatch_agent_stop(
        &self,
        input: AgentStopInput,
    ) -> Result<AgentStopPatch, PluginError> {
        Ok(self
            .dispatch_agent_stop_cancellable(input, None)
            .await?
            .patch)
    }

    /// Dispatches `agent.stop` hooks with cooperative `cancellation`,
    /// returning the aggregated `AgentStopDispatch` outcome and per-plugin runs.
    pub async fn dispatch_agent_stop_cancellable(
        &self,
        input: AgentStopInput,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<AgentStopDispatch, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(30));
        let mut continue_with_message = None;
        let mut reason = None;
        let mut runs = Vec::new();
        // The notifications plugin observes the final stop decision to update
        // terminal activity. Run it after decision hooks so a continuation
        // cannot briefly project an idle title.
        let mut stop_plugins = self
            .hook_plugins(Some(input.session_id))
            .iter()
            .collect::<Vec<_>>();
        stop_plugins.sort_by_key(|plugin| plugin.key().to_string() == "agena.notifications");
        for plugin in stop_plugins {
            if !plugin.subscribes(HookSubscription::AGENT_STOP) {
                continue;
            }
            let plugin_id = plugin.key().to_string();
            let params =
                serde_json::to_value(&input).map_err(|e| PluginError::invalid_params_error(&e))?;
            let context = HostCallbackContext {
                session_id: Some(input.session_id),
                ..Default::default()
            };
            let v = match await_transport_with_cancellation(
                cancellation.clone(),
                self._host_handle.run_in_authorized_callback_context(
                    &plugin.key(),
                    context,
                    call_with_timeout(plugin, method::HOOK_AGENT_STOP, params, timeout),
                ),
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    // One plugin's hook failure must not hide the other hooks'
                    // decisions (for example the workflow plan autorun
                    // continuation) nor the run's hook activity. Record the
                    // failure as an observed run and keep dispatching. A
                    // cancelled run still aborts immediately.
                    if cancellation
                        .as_ref()
                        .is_some_and(|token| token.is_cancelled())
                    {
                        return Err(transport_to_plugin_error(err));
                    }
                    tracing::warn!(
                        target: "agena_plugin_host::agent_stop",
                        plugin = %plugin_id,
                        error = %err,
                        "agent.stop hook failed; continuing to remaining plugins"
                    );
                    self.push_hook_runs(vec![dispatcher::transport_failure_record(
                        "agent.stop",
                        &plugin_id,
                        Some(input.session_id),
                        &err,
                    )]);
                    runs.push(AgentStopHookRun {
                        plugin_id,
                        hook: "agent.stop".to_string(),
                        continue_with_message: None,
                        reason: Some(format!("hook failed: {err}")),
                    });
                    continue;
                }
            };
            if matches!(&v, serde_json::Value::Null) {
                // No continuation: the run is a no-op and is not recorded as
                // transcript activity. The dispatch still notes it for the
                // AgentStop aggregation.
                runs.push(AgentStopHookRun::ran(plugin_id, "agent.stop"));
                continue;
            }
            let patch: Option<AgentStopPatch> =
                serde_json::from_value(v).map_err(|e| PluginError::invalid_params_error(&e))?;
            if let Some(p) = patch {
                let has_effect = p.continue_with_message.is_some() || p.reason.is_some();
                if has_effect {
                    let (summary, detail) = match (&p.continue_with_message, &p.reason) {
                        (Some(_), Some(reason)) => (
                            format!("agent.stop hook blocked stop: {reason}"),
                            p.continue_with_message.clone().or_else(|| p.reason.clone()),
                        ),
                        (Some(_), None) => (
                            "agent.stop hook blocked stop".to_string(),
                            p.continue_with_message.clone(),
                        ),
                        (None, Some(reason)) => (
                            format!("agent.stop hook ran: {reason}"),
                            Some(reason.clone()),
                        ),
                        (None, None) => unreachable!("covered by has_effect"),
                    };
                    self.push_hook_runs(vec![
                        HookRunRecord::new(
                            "agent.stop",
                            &plugin_id,
                            Some(input.session_id),
                            HookRunStatus::Applied,
                            summary,
                            detail,
                        )
                        .with_message(p.continue_with_message.clone()),
                    ]);
                }
                runs.push(AgentStopHookRun {
                    plugin_id,
                    hook: "agent.stop".to_string(),
                    continue_with_message: p.continue_with_message.clone(),
                    reason: p.reason.clone(),
                });
                if p.continue_with_message.is_some() {
                    continue_with_message = p.continue_with_message;
                    reason = p.reason;
                    // First plugin that wants to block stop wins.
                    break;
                }
            } else {
                // A deserialized `None` patch is a no-op (no continuation);
                // not recorded as transcript activity.
                runs.push(AgentStopHookRun::ran(plugin_id, "agent.stop"));
            }
        }
        Ok(AgentStopDispatch {
            patch: AgentStopPatch {
                continue_with_message,
                reason,
            },
            runs,
        })
    }

    // ── agent.cancel ───────────────────────────────────────────────────────

    /// Notify plugins that a user cancellation was accepted for an active
    /// execution. Cancellation itself has already been requested before this
    /// method is called, so hook failures are deliberately best-effort and
    /// never change the cancellation result.
    pub async fn dispatch_agent_cancel(&self, input: AgentCancelInput) {
        let timeout = self.timeouts.fast_or(Duration::from_secs(5));
        for plugin in self.hook_plugins(Some(input.session_id)) {
            if !plugin.subscribes(HookSubscription::AGENT_CANCEL) {
                continue;
            }

            let plugin_id = plugin.key().to_string();
            let params = match serde_json::to_value(&input) {
                Ok(params) => params,
                Err(error) => {
                    tracing::warn!(
                        target: "agena_plugin_host::agent_cancel",
                        plugin = %plugin_id,
                        error = %error,
                        "failed to serialize agent.cancel input"
                    );
                    continue;
                }
            };
            let context = HostCallbackContext {
                session_id: Some(input.session_id),
                ..Default::default()
            };

            if let Err(error) = self
                ._host_handle
                .run_in_authorized_callback_context(
                    &plugin.key(),
                    context,
                    call_with_timeout(plugin, method::HOOK_AGENT_CANCEL, params, timeout),
                )
                .await
            {
                tracing::warn!(
                    target: "agena_plugin_host::agent_cancel",
                    plugin = %plugin_id,
                    session_id = input.session_id,
                    execution_id = %input.execution_id,
                    error = %error,
                    "agent.cancel hook failed; cancellation continues"
                );
            }
        }
    }

    // ── shell.after ──────────────────────────────────────────────

    /// Dispatches `command.after` hooks after a command completes, allowing
    /// plugins to patch the command output.
    pub async fn dispatch_command_after(
        &self,
        input: CommandAfterInput,
    ) -> Result<CommandAfterInput, PluginError> {
        let timeout = self.timeouts.fast_or(Duration::from_secs(5));
        let session_id = input.session_id;
        let mut runs = Vec::new();
        let result =
            dispatcher::chain_patch_in_context::<CommandAfterInput, CommandAfterPatch, _, _>(
                self.hook_plugins(session_id),
                method::HOOK_COMMAND_AFTER,
                HookSubscription::COMMAND_AFTER,
                timeout,
                input,
                |inp, patch| {
                    if let Some(s) = patch.stdout {
                        inp.stdout = s;
                    }
                    if let Some(s) = patch.stderr {
                        inp.stderr = s;
                    }
                    if patch.exit_code.is_some() {
                        inp.exit_code = patch.exit_code;
                    }
                },
                |plugin, input| {
                    Some(HostCallbackContext {
                        plugin_id: Some(plugin.key().to_string()),
                        session_id: input.session_id,
                        ..HostCallbackContext::default()
                    })
                },
                Some(&self._host_handle),
                session_id,
                &mut runs,
            )
            .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    // ── chat.messages ────────────────────────────────────────────

    /// Dispatches `chat.messages.transform` hooks to inspect or transform the
    /// outbound conversation message list.
    pub async fn dispatch_chat_messages_transform(
        &self,
        input: ChatMessagesTransformInput,
    ) -> Result<ChatMessagesTransformInput, PluginError> {
        let timeout = self.timeouts.chat_or(Duration::from_secs(60));
        let session_id = Some(input.session_id);
        let mut runs = Vec::new();
        let result = dispatcher::chain_patch_in_context::<
            ChatMessagesTransformInput,
            ChatMessagesTransformPatch,
            _,
            _,
        >(
            self.hook_plugins(session_id),
            method::HOOK_CHAT_MESSAGES_TRANSFORM,
            HookSubscription::CHAT_MESSAGES_TRANSFORM,
            timeout,
            input,
            |inp, patch| {
                if let Some(msgs) = patch.messages {
                    inp.messages = msgs;
                }
            },
            |plugin, input| {
                // Recall and other input hooks must query the same session
                // policy and workspace as the pending model request. No tool-call
                // authority is implied by a model-input transformation.
                Some(HostCallbackContext {
                    plugin_id: Some(plugin.key().to_string()),
                    session_id: Some(input.session_id),
                    workspace_root: input.workspace_root.clone().filter(|root| !root.is_empty()),
                    ..Default::default()
                })
            },
            Some(&self._host_handle),
            session_id,
            &mut runs,
        )
        .await;
        self.push_hook_runs(runs);
        result.map_err(transport_to_plugin_error)
    }

    /// Async shutdown — sends `meta/shutdown` and closes every transport.
    /// Plugins whose transport has been transferred to a successor host during
    /// hot-reload keep running; this host still disposes its old registrations.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_report().await;
    }

    /// Send meta/shutdown and dispose every generation-owned effect once.
    /// Concurrent callers share a cached report; cancelling a caller does not
    /// cancel the owned operation or repeat the plugin shutdown callback.
    pub async fn shutdown_report(&self) -> super::PluginShutdownReport {
        use super::{PluginShutdownFailure, PluginShutdownReport};
        use futures_util::FutureExt;

        let mut receiver = {
            let mut cached = self
                .shutdown_result
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(receiver) = cached.as_ref() {
                receiver.clone()
            } else {
                let (sender, receiver) = tokio::sync::watch::channel(None);
                *cached = Some(receiver.clone());
                let plugins = self.plugins.clone();
                let transferred = self.transferred_to_successor.clone();
                let host = self._host_handle.clone();
                let logs = self.logs.clone();
                let statuses = self.statuses.clone();
                let work = async move {
                    let transferred = transferred.lock().await.clone();
                    let mut report = PluginShutdownReport::default();
                    for plugin in plugins {
                        let plugin_id = plugin.key();
                        let moved = transferred.contains(&plugin_id);
                        if !moved {
                            let close = std::panic::AssertUnwindSafe(shutdown_transport(
                                Arc::clone(&plugin.transport),
                            ))
                            .catch_unwind()
                            .await;
                            let message = match close {
                                Ok(Ok(())) => None,
                                Ok(Err(error)) => Some(
                                    agena_failure::diagnostic::format_error_chain_with_context(
                                        "plugin shutdown did not reach quiescence",
                                        &error,
                                    ),
                                ),
                                Err(_) => Some("plugin transport shutdown panicked".to_owned()),
                            };
                            if let Some(message) = message {
                                logs.append(
                                    &plugin_id,
                                    "error",
                                    "shutdown",
                                    message.clone(),
                                    serde_json::Value::Null,
                                );
                                report.failures.push(PluginShutdownFailure {
                                    plugin_id: plugin_id.to_string(),
                                    stage: "transport".into(),
                                    message,
                                });
                            }
                        }
                        // Read the scope's cached result, not a bounded log ring
                        // which may already have evicted a disposal error.
                        let scope = host.effect_scope(&plugin_id);
                        let disposed = std::panic::AssertUnwindSafe(async {
                            host.dispose_plugin_resources(&plugin_id).await;
                            if let Some(scope) = scope {
                                scope.dispose().await.errors
                            } else {
                                Vec::new()
                            }
                        })
                        .catch_unwind()
                        .await;
                        let errors = match disposed {
                            Ok(errors) => errors,
                            Err(_) => vec!["plugin effect cleanup panicked".to_owned()],
                        };
                        report.failures.extend(errors.into_iter().map(|message| {
                            PluginShutdownFailure {
                                plugin_id: plugin_id.to_string(),
                                stage: "effects".into(),
                                message,
                            }
                        }));
                        if !moved {
                            statuses.record_stopped(&plugin_id);
                        }
                    }
                    report
                };
                match tokio::runtime::Handle::try_current() {
                    Ok(executor) => {
                        executor.spawn(async move {
                            let report = std::panic::AssertUnwindSafe(work)
                                .catch_unwind()
                                .await
                                .unwrap_or_else(|_| PluginShutdownReport {
                                    failures: vec![PluginShutdownFailure {
                                        plugin_id: "<host>".into(),
                                        stage: "shutdown_task".into(),
                                        message: "plugin shutdown task panicked".into(),
                                    }],
                                });
                            if !report.is_success() {
                                tracing::error!(%report, "plugin host shutdown failed");
                            }
                            sender.send_replace(Some(report));
                        });
                    }
                    Err(error) => {
                        sender.send_replace(Some(PluginShutdownReport {
                            failures: vec![PluginShutdownFailure {
                                plugin_id: "<host>".into(),
                                stage: "shutdown_task".into(),
                                message: format!(
                                    "plugin shutdown requires a Tokio executor: {error}"
                                ),
                            }],
                        }));
                    }
                }
                receiver
            }
        };
        loop {
            let report = receiver.borrow_and_update().clone();
            if let Some(report) = report {
                return report;
            }
            if receiver.changed().await.is_err() {
                return PluginShutdownReport {
                    failures: vec![PluginShutdownFailure {
                        plugin_id: "<host>".into(),
                        stage: "shutdown_task".into(),
                        message: "plugin shutdown owner ended without a result".into(),
                    }],
                };
            }
        }
    }

    /// Direct access to the host-side bidirectional router. Used by HTTP
    /// callback routes and bidirectional stdio transports.
    pub fn host_handle(&self) -> Arc<HostHandle> {
        Arc::clone(&self._host_handle)
    }

    /// Returns all active declarative UI display contributions published by plugins.
    pub fn display_contributions(&self) -> Vec<HostDisplayContribution> {
        self.surface_catalog().terminal.display
    }

    /// Returns all theme palettes registered by loaded plugins.
    pub fn theme_palettes(&self) -> Vec<HostThemePalette> {
        self.surface_catalog().terminal.themes
    }

    /// Plugin-emitted notifications through the unified `host.notify` entry
    /// Bounded recent queue; structured attention events carry stable IDs for
    /// frontend consumption and request resolution.
    pub fn host_notifications(&self) -> Vec<HostNotification> {
        self._host_handle.host_notifications()
    }

    /// Returns the merged global catalog of all plugin-declared slash commands.
    pub fn command_catalog(&self) -> Vec<CommandCatalogItem> {
        let mut commands = self
            .command_registry
            .visible(None)
            .into_values()
            .map(|entry| entry.value)
            .collect::<Vec<_>>();
        sort_command_catalog(&mut commands);
        commands
    }

    /// Returns the slash-command catalog visible within `scope`.
    pub fn command_catalog_for_scope(&self, scope: &PluginScopeKey) -> Vec<CommandCatalogItem> {
        let mut commands = self
            .command_registry
            .visible(Some(scope))
            .into_values()
            .map(|entry| entry.value)
            .collect::<Vec<_>>();
        sort_command_catalog(&mut commands);
        commands
    }

    /// Declares a hierarchical command registry scope under an optional `parent`.
    pub fn declare_command_scope(
        &self,
        scope: PluginScopeKey,
        parent: Option<PluginScopeKey>,
    ) -> Result<bool, String> {
        match parent {
            Some(parent) => {
                let changed = self.command_registry.parent(&scope).as_ref() != Some(&parent);
                self.command_registry
                    .set_parent(scope, parent)
                    .map_err(|error| {
                        agena_failure::diagnostic::format_error_chain_with_context(
                            "failed to declare the plugin command scope parent",
                            &error,
                        )
                    })?;
                Ok(changed)
            }
            None => Ok(self.command_registry.clear_parent(&scope).is_some()),
        }
    }

    /// Removes a previously declared command scope and its scoped overrides.
    pub fn remove_command_scope(&self, scope: &PluginScopeKey) -> Result<bool, String> {
        Ok(self.command_registry.clear_parent(scope).is_some())
    }

    /// Builds the aggregated `PluginSurfaceCatalog` of web pages, terminal
    /// panes, commands, display contributions, and themes across all plugins.
    pub fn surface_catalog(&self) -> PluginSurfaceCatalog {
        let mut display_by_key = BTreeMap::<(PluginKey, String), HostDisplayContribution>::new();
        // Theme IDs are scoped by plugin in the manifest. Keep the owner in
        // the catalog key so two plugins cannot silently overwrite one
        // another while building the aggregate UI catalog.
        let mut themes_by_key = BTreeMap::<(PluginKey, String), HostThemePalette>::new();
        let commands = self.command_catalog();

        for plugin in &self.plugins {
            // Declarative manifest display contributions (Phase 6). Dynamic
            // runtime contributions arrive through the host-handle channel.
            for contribution in &plugin.manifest.surface.display {
                let resolved = HostDisplayContribution {
                    plugin_id: plugin.key(),
                    contribution: contribution.clone(),
                };
                display_by_key.insert(
                    (resolved.plugin_id.clone(), resolved.contribution.id.clone()),
                    resolved,
                );
            }

            for theme in &plugin.manifest.surface.terminal.themes {
                themes_by_key.insert(
                    (plugin.key(), theme.id.clone()),
                    HostThemePalette {
                        id: theme.id.clone(),
                        plugin_id: plugin.key(),
                        display_name: theme.display_name.clone(),
                        colors: theme.colors.clone(),
                    },
                );
            }
        }

        for contribution in self._host_handle.display_list_response() {
            display_by_key.insert(
                (
                    contribution.plugin_id.clone(),
                    contribution.contribution.id.clone(),
                ),
                contribution,
            );
        }
        for theme in self._host_handle.theme_list_response().themes {
            themes_by_key.insert((theme.plugin_id.clone(), theme.id.clone()), theme);
        }

        let mut display = display_by_key.into_values().collect::<Vec<_>>();
        display.sort_by(|a, b| {
            b.contribution
                .priority
                .cmp(&a.contribution.priority)
                .then_with(|| a.plugin_id.cmp(&b.plugin_id))
                .then_with(|| a.contribution.id.cmp(&b.contribution.id))
        });
        let themes = themes_by_key.into_values().collect::<Vec<_>>();

        PluginSurfaceCatalog {
            commands,
            terminal: PluginTerminalSurfaceCatalog { display, themes },
            web_pages: self.web_page_catalog(),
        }
    }

    /// Resolves a command definition by `plugin_id` and `command_id` from the
    /// global command catalog.
    pub fn resolve_command(&self, plugin_id: &str, command_id: &str) -> Option<CommandDefinition> {
        let plugin_key = parse_plugin_key_for_lookup(plugin_id, "resolve plugin command")?;
        let name = command_registry_name(&plugin_key, command_id);
        self.command_registry
            .resolve(None, &name)
            .map(|entry| entry.value.command)
    }

    /// Resolves a command definition by `plugin_id` and `command_id` within `scope`.
    pub fn resolve_command_for_scope(
        &self,
        scope: &PluginScopeKey,
        plugin_id: &str,
        command_id: &str,
    ) -> Result<Option<CommandDefinition>, String> {
        let plugin_key: PluginKey = plugin_id
            .parse()
            .map_err(|error| format!("invalid plugin id `{plugin_id}`: {error}"))?;
        let name = command_registry_name(&plugin_key, command_id);
        Ok(self
            .command_registry
            .resolve(Some(scope), &name)
            .map(|entry| entry.value.command))
    }

    /// Resolves a plugin's local tool name to its `RegisteredTool` entry.
    pub fn resolve_registered_tool_for_plugin_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
    ) -> Option<RegisteredTool> {
        let plugin_key: PluginKey = match plugin_id.parse() {
            Ok(plugin_key) => plugin_key,
            Err(error) => {
                tracing::warn!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "parse plugin id while resolving registered tool",
                        &error,
                    ),
                    "registered plugin tool lookup rejected an invalid plugin id"
                );
                return None;
            }
        };
        let registry = match self.tool_registry.read() {
            Ok(registry) => registry,
            Err(error) => {
                tracing::error!(
                    operation = "resolve registered plugin tool",
                    error = %error,
                    "recovering poisoned plugin tool-registry lock"
                );
                error.into_inner()
            }
        };
        registry
            .lookup_for_plugin(&plugin_key, tool_name)
            .cloned()
            .or_else(|| {
                let tool_key: ToolKey = match tool_name.parse() {
                    Ok(tool_key) => tool_key,
                    Err(error) => {
                        tracing::debug!(
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "parse canonical tool name during registered-tool fallback",
                                &error,
                            ),
                            "registered plugin tool fallback skipped a non-canonical tool name"
                        );
                        return None;
                    }
                };
                (tool_key.plugin() == &plugin_key)
                    .then(|| registry.lookup_tool_by_key(&tool_key).cloned())
                    .flatten()
            })
    }

    /// Queue observed hook runs for later transcript recording.
    pub fn push_hook_runs(&self, runs: Vec<HookRunRecord>) {
        push_hook_runs_into(&self.hook_runs, runs);
    }

    /// Take every queued hook run attributed to `session_id`, plus runs
    /// recorded without a session (which the current session operation
    /// claims). Runs belonging to other sessions stay queued for their own
    /// consumption.
    pub fn drain_hook_runs(&self, session_id: i64) -> Vec<HookRunRecord> {
        let mut pending = match self.hook_runs.lock() {
            Ok(pending) => pending,
            Err(error) => {
                tracing::error!(
                    diagnostic = %error,
                    "plugin hook-run queue lock was poisoned; recovering queued hook diagnostics"
                );
                error.into_inner()
            }
        };
        let mut taken = Vec::new();
        let mut remaining = Vec::new();
        for run in pending.drain(..) {
            match run.session_id {
                Some(sid) if sid == session_id => taken.push(run),
                Some(_) => remaining.push(run),
                None => taken.push(run),
            }
        }
        *pending = remaining;
        taken
    }
}

async fn await_transport_with_cancellation<T, F>(
    cancellation: Option<tokio_util::sync::CancellationToken>,
    future: F,
) -> Result<T, TransportError>
where
    F: std::future::Future<Output = Result<T, TransportError>>,
{
    match cancellation {
        Some(cancellation) => tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(TransportError::Cancelled),
            result = future => result,
        },
        None => future.await,
    }
}

fn validate_tool_payload(
    definition: &RegisteredTool,
    payload: &mut Option<serde_json::Value>,
) -> Result<(), PluginError> {
    // Keep the optional payload's wire semantics for existing callers.
    if matches!(payload, Some(serde_json::Value::Null)) {
        *payload = None;
    }
    definition
        .validate_output(payload.as_ref())
        .map_err(crate::schema::output_contract_error)
}

async fn within_tool_stream_deadline<T>(
    deadline: &Deadline,
    caller_deadline: Option<Instant>,
    future: impl std::future::Future<Output = Result<T, PluginError>>,
) -> Result<T, PluginError> {
    let caller_elapsed = async move {
        match caller_deadline {
            Some(at) if at > Instant::now() => tokio::time::sleep_until(at).await,
            Some(_) => (),
            None => std::future::pending().await,
        }
    };
    let plugin_timeout = || {
        PluginError::from_kind(
            PluginErrorKind::Timeout,
            "plugin tool stream exceeded its execution budget",
        )
    };
    tokio::select! {
        biased;
        _ = caller_elapsed => Err(PluginError::from_kind(PluginErrorKind::Timeout, "plugin tool stream exceeded the caller's deadline")),
        result = async {
            if deadline.remaining().is_zero() {
                return Err(plugin_timeout());
            }
            deadline.run(future).await.map_err(|_| plugin_timeout())?
        } => result,
    }
}
use super::{
    AgentCancelInput, AgentStopDispatch, AgentStopHookRun, AgentStopInput, AgentStopPatch, Arc,
    BTreeMap, ChatHeadersInput, ChatHeadersPatch, ChatMessageInput, ChatMessagePatch,
    ChatMessagesTransformInput, ChatMessagesTransformPatch, ChatParamsInput, ChatParamsPatch,
    ChatSystemTransformInput, ChatSystemTransformPatch, CommandAfterInput, CommandAfterPatch,
    CommandBeforeInput, CommandBeforeOutcome, CommandBeforeResponse, CommandCatalogItem,
    CommandDefinition, CommandDispatch, CommandInvokeInput, CommandResult, ConfigInput,
    ConfigPatch, Duration, HashMap, HookRunRecord, HookRunStatus, HookSubscription,
    HostCallbackContext, HostDisplayContribution, HostHandle, HostNotification, HostThemePalette,
    LoadedPlugin, NoopHostClient, NotificationInput, PluginActivationDiagnostic,
    PluginActivationInspect, PluginArchitectureCatalog, PluginArchitectureEffect,
    PluginArchitectureNode, PluginArchitecturePipeline, PluginDependencyEdge, PluginDependencyKind,
    PluginError, PluginHost, PluginInspect, PluginKey, PluginLogRecord, PluginLogStore,
    PluginScopeKey, PluginServiceBindingKey, PluginServiceImportInspect, PluginServiceInspect,
    PluginSurfaceCatalog, PluginTerminalSurfaceCatalog, PluginToolRegistry, PostRunInput,
    PreRunInput, ProviderListInput, ProviderListPatch, RegisteredTool, RwLock, SessionEndInput,
    SessionStartInput, SessionStartPatch, ShellEnvInput, ShellEnvPatch, TimeoutsConfig,
    ToolAfterDispatch, ToolAfterInput, ToolBeforeBail, ToolBeforeDispatch, ToolBeforeInput,
    ToolDefinitionInput, ToolDefinitionPatch, ToolFailureInput, ToolInvokeInput, ToolInvokeOutput,
    ToolInvokeStream, ToolKey, ToolRegistryChangedEvent, ToolStreamChunk, ToolStreamEnd,
    TransportError, UserPromptSubmitInput, UserPromptSubmitPatch, call_with_timeout,
    command_registry_name, dispatcher, hook_registration_for_plugin, host_api, merge_json, method,
    push_hook_runs_into, shutdown_transport, sort_command_catalog, tool_hook_context,
    transport_to_plugin_error,
};
