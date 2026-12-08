pub(super) fn recover_mutex<'a, T>(
    lock: &'a std::sync::Mutex<T>,
    label: &'static str,
) -> std::sync::MutexGuard<'a, T> {
    lock.lock().unwrap_or_else(|error| {
        tracing::error!(diagnostic = %error, %label, "recovering a poisoned plugin-host mutex");
        error.into_inner()
    })
}

pub(super) fn recover_read<'a, T>(
    lock: &'a std::sync::RwLock<T>,
    label: &'static str,
) -> std::sync::RwLockReadGuard<'a, T> {
    lock.read().unwrap_or_else(|error| {
        tracing::error!(diagnostic = %error, %label, "recovering a poisoned plugin-host read lock");
        error.into_inner()
    })
}

pub(super) fn recover_write<'a, T>(
    lock: &'a std::sync::RwLock<T>,
    label: &'static str,
) -> std::sync::RwLockWriteGuard<'a, T> {
    lock.write().unwrap_or_else(|error| {
        tracing::error!(diagnostic = %error, %label, "recovering a poisoned plugin-host write lock");
        error.into_inner()
    })
}

fn host_unavailable_error(context: &str, error: &(dyn std::error::Error + 'static)) -> PluginError {
    let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(context, error);
    tracing::error!(
        operation = context,
        diagnostic,
        "plugin host operation failed"
    );
    PluginError::from_kind_with_public_detail(
        PluginErrorKind::HostUnavailable,
        diagnostic,
        "The plugin host could not complete the operation. Restart the runtime and try again.",
    )
}

pub(super) struct CallbackAuthorityLease {
    authorities: Arc<Mutex<HashMap<String, CallbackAuthorityRecord>>>,
    token: String,
    pub(super) completion: super::call_completion::CallCompletionLease,
}

impl Drop for CallbackAuthorityLease {
    fn drop(&mut self) {
        let authority =
            recover_mutex(&self.authorities, "callback authority registry").remove(&self.token);
        if let Some(authority) = authority {
            // Revocation also stops callbacks already admitted with this
            // authority, including nested tool and service invocations.
            authority.cancellation.cancel();
        }
    }
}

impl HostHandle {
    /// Creates a `HostHandle` wrapping `inner` with fresh, isolated registries.
    pub fn new(inner: Arc<dyn HostClient>) -> Self {
        Self::new_with_registry(
            inner,
            Arc::new(RwLock::new(PluginToolRegistry::new())),
            Arc::new(RwLock::new(HashMap::new())),
        )
    }

    /// Creates a `HostHandle` backed by `inner` and a shared `PluginToolRegistry`.
    pub fn new_with_registry(
        inner: Arc<dyn HostClient>,
        tool_registry: Arc<RwLock<PluginToolRegistry>>,
        plugin_indices: Arc<RwLock<HashMap<PluginKey, usize>>>,
    ) -> Self {
        Self::new_with_components(
            inner,
            tool_registry,
            plugin_indices,
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(crate::status::StatusRegistry::new()),
            Arc::new(PluginLogStore::default()),
            None,
        )
    }

    /// Creates a `HostHandle` wired to explicitly supplied registries, status
    /// store, log store, and optional HTTP callback base URL.
    pub fn new_with_components(
        inner: Arc<dyn HostClient>,
        tool_registry: Arc<RwLock<PluginToolRegistry>>,
        plugin_indices: Arc<RwLock<HashMap<PluginKey, usize>>>,
        plugin_names: Arc<RwLock<HashMap<PluginKey, String>>>,
        statuses: Arc<crate::status::StatusRegistry>,
        logs: Arc<PluginLogStore>,
        callback_base_url: Option<String>,
    ) -> Self {
        Self {
            inner: tokio::sync::RwLock::new(inner),

            tokens: tokio::sync::Mutex::new(HashMap::new()),
            callback_routes: Arc::new(super::callback_rpc::CallbackRoutes::default()),
            callback_base_url,
            tool_registry,
            scoped_tools: Arc::new(ScopedRegistry::with_aliases(
                crate::registry::compact_tool_call_name,
            )),
            command_registry: Arc::new(ScopedRegistry::new()),
            command_generation: Arc::new(AtomicU64::new(0)),
            plugin_indices,
            plugin_names,
            hook_catalog: super::contribution_registry::ContributionRegistry::new(
                "plugin hook catalog",
            ),
            tool_registry_events: Arc::new(RwLock::new(VecDeque::new())),
            tool_registry_event_listener: Arc::new(RwLock::new(None)),
            statuses,
            logs,
            display: super::contribution_registry::ContributionRegistry::new(
                "plugin display registry",
            ),
            host_notifications: Arc::new(RwLock::new(std::collections::VecDeque::new())),
            themes: super::contribution_registry::ContributionRegistry::new(
                "plugin theme registry",
            ),
            quotas: Arc::new(crate::quota::QuotaRegistry::default()),
            plugin_transports: super::contribution_registry::ContributionRegistry::new(
                "plugin transport registry",
            ),
            service_bindings: tokio::sync::RwLock::new(BTreeMap::new()),
            effect_scopes: RwLock::new(HashMap::new()),
            callback_authorities: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Registers manifest-declared tools, commands, and web/terminal surfaces
    /// inside `plugin_id`'s active effect scope so they are disposed on unload.
    pub fn own_manifest_resources(
        &self,
        plugin_id: &PluginKey,
        manifest: &crate::sdk::PluginManifest,
    ) -> Result<(), PluginError> {
        let effect_scope = self.ensure_effect_scope(plugin_id);
        let _lease = effect_scope
            .lease()
            .map_err(|error| host_unavailable_error("own manifest resources", &error))?;
        self.own_manifest_tools(
            &effect_scope,
            manifest,
            &mut recover_write(&self.tool_registry, "plugin tool registry"),
        )?;
        for command in &manifest.commands {
            self.ensure_command_name_available(plugin_id, None, command)?;
            let registry_name = command_registry_name(plugin_id, command.id.as_str());
            let item = CommandCatalogItem {
                plugin_id: plugin_id.clone(),
                accepts_empty_input: command.input.default_value().is_ok(),
                default_input: command
                    .input
                    .default_value()
                    .unwrap_or(serde_json::Value::Null),
                command: command.clone(),
            };
            self.command_registry
                .register_with_effect_kind(
                    &effect_scope,
                    None,
                    registry_name,
                    item,
                    "host.command",
                    command.id.clone(),
                )
                .map_err(|error| host_unavailable_error("register a manifest command", &error))?;
        }
        if !manifest.commands.is_empty() {
            self.bump_command_generation();
        }
        for export in &manifest.services.exports {
            self.replace_effect_sync(
                plugin_id,
                "service.export",
                format!("{}@v{}", export.id, export.api_version),
                || Ok(()),
            )?;
        }
        for import in &manifest.services.imports {
            self.replace_effect_sync(
                plugin_id,
                "service.import",
                format!("{}@v{}", import.id, import.api_version),
                || Ok(()),
            )?;
        }
        for contribution in &manifest.surface.display {
            self.replace_effect_sync(
                plugin_id,
                "host.manifest.display",
                contribution.id.clone(),
                || Ok(()),
            )?;
        }
        for theme in &manifest.surface.terminal.themes {
            self.replace_effect_sync(
                plugin_id,
                "host.manifest.theme",
                theme.id.clone(),
                || Ok(()),
            )?;
        }
        Ok(())
    }

    /// Returns the shared `QuotaRegistry` enforced on plugin callbacks.
    pub fn quota_registry(&self) -> Arc<crate::quota::QuotaRegistry> {
        Arc::clone(&self.quotas)
    }

    /// Returns the scoped command registry shared with `PluginHost`.
    pub fn command_registry(&self) -> Arc<ScopedRegistry<String, CommandCatalogItem>> {
        Arc::clone(&self.command_registry)
    }

    /// Returns the scoped tool registry shared with `PluginHost`.
    pub fn scoped_tool_registry(&self) -> Arc<ScopedRegistry<ToolKey, RegisteredTool>> {
        Arc::clone(&self.scoped_tools)
    }

    pub(super) fn dispose_tool_scope(&self, scope: &PluginScopeKey) {
        for removed in self.scoped_tools.clear_scope_tree(scope) {
            let tool = removed.value;
            let generation =
                recover_write(&self.tool_registry, "plugin tool registry").touch_generation();
            self.record_tool_registry_event(ToolRegistryChangedEvent {
                kind: ToolRegistryChangeKind::Removed,
                generation,
                timestamp_ms: unix_timestamp_ms(),
                plugin: tool.plugin_key().clone(),
                tool_key: tool.tool_key().clone(),
                scope: match removed.layer {
                    crate::scoped_registry::ScopedRegistryLayer::Scope { scope } => {
                        Some(scope.to_string())
                    }
                    crate::scoped_registry::ScopedRegistryLayer::Global => None,
                },
                tool: Some(tool.definition().clone()),
            });
        }
    }

    /// Installs a configured `QuotaRegistry` before plugins are initialized.
    pub fn install_quota_registry(&mut self, registry: Arc<crate::quota::QuotaRegistry>) {
        self.quotas = registry;
    }

    /// Starts a fresh `PluginEffectScope` generation for `plugin_id` and
    /// records it as the active scope.
    pub fn begin_plugin_instance(&self, plugin_id: PluginKey) -> Arc<PluginEffectScope> {
        let scope = PluginEffectScope::new(plugin_id.clone());
        recover_write(&self.effect_scopes, "plugin effect scope registry")
            .insert(plugin_id, Arc::clone(&scope));
        scope
    }

    fn ensure_effect_scope(&self, plugin_id: &PluginKey) -> Arc<PluginEffectScope> {
        if let Some(scope) = self.callback_effect_owner(plugin_id) {
            return scope;
        }
        let mut scopes = recover_write(&self.effect_scopes, "plugin effect scope registry");
        Arc::clone(
            scopes
                .entry(plugin_id.clone())
                .or_insert_with(|| PluginEffectScope::new(plugin_id.clone())),
        )
    }

    /// Returns `true` when `scope` is still the current active effect scope
    /// registered for `plugin_id`.
    pub fn is_current_effect_scope(
        &self,
        plugin_id: &PluginKey,
        scope: &Arc<PluginEffectScope>,
    ) -> bool {
        recover_read(&self.effect_scopes, "plugin effect scope registry")
            .get(plugin_id)
            .is_some_and(|current| Arc::ptr_eq(current, scope))
    }

    /// Returns the current active `PluginEffectScope` for `plugin_id`, if any.
    pub fn effect_scope(&self, plugin_id: &PluginKey) -> Option<Arc<PluginEffectScope>> {
        recover_read(&self.effect_scopes, "plugin effect scope registry")
            .get(plugin_id)
            .cloned()
    }

    /// Returns an inspection snapshot of `plugin_id`'s active effect scope.
    pub fn effect_scope_inspect(&self, plugin_id: &PluginKey) -> Option<PluginEffectScopeInspect> {
        recover_read(&self.effect_scopes, "plugin effect scope registry")
            .get(plugin_id)
            .map(|scope| scope.inspect())
    }

    fn replace_effect_sync<F>(
        &self,
        plugin_id: &PluginKey,
        kind: &'static str,
        label: String,
        disposer: F,
    ) -> Result<(), PluginError>
    where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        let scope = self.ensure_effect_scope(plugin_id);
        scope
            .replace_sync(kind, label, disposer)
            .map(|_| ())
            .map_err(|error| host_unavailable_error("own a synchronous plugin effect", &error))
    }

    /// Register a plugin transport so the handle can route streaming events.
    pub async fn register_plugin_transport(
        &self,
        plugin_id: PluginKey,
        transport: Arc<dyn PluginTransport>,
    ) -> Result<(), PluginError> {
        let owner = self.ensure_effect_scope(&plugin_id);
        self.plugin_transports
            .insert(&owner, "host.transport", "primary".into(), transport)
            .map_err(|error| host_unavailable_error("register a plugin transport", &error))
    }

    /// Installs the resolved inter-plugin service bindings table.
    pub async fn install_service_bindings(
        &self,
        bindings: BTreeMap<PluginServiceBindingKey, PluginServiceBinding>,
    ) {
        *self.service_bindings.write().await = bindings;
    }

    /// Returns a clone of the currently installed inter-plugin service bindings.
    pub async fn service_bindings(
        &self,
    ) -> BTreeMap<PluginServiceBindingKey, PluginServiceBinding> {
        self.service_bindings.read().await.clone()
    }

    /// Run one Host→Plugin call with a short-lived opaque callback authority.
    /// Plugin callbacks may echo this token only while the originating future
    /// is alive; the trusted context is reconstructed host-side and the token
    /// is revoked synchronously when this call exits.
    pub(crate) async fn run_in_authorized_callback_context<F, T>(
        &self,
        plugin_id: &PluginKey,
        context: HostCallbackContext,
        future: F,
    ) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let (context, lease) = self.issue_callback_authority(plugin_id, context);
        lease
            .completion
            .completion
            .scope(host_api::run_in_isolated_host_callback_context(
                context, future,
            ))
            .await
    }

    pub(super) fn issue_callback_authority(
        &self,
        plugin_id: &PluginKey,
        mut context: HostCallbackContext,
    ) -> (HostCallbackContext, CallbackAuthorityLease) {
        context.sandbox_enabled = context.sandbox_enabled.or_else(|| {
            host_api::current_host_callback_context().and_then(|context| context.sandbox_enabled)
        });
        let generation = self
            .effect_scope(plugin_id)
            .map(|scope| scope.generation())
            .unwrap_or_else(|| {
                tracing::error!(
                    plugin = %plugin_id,
                    "issuing a callback authority without an active plugin effect generation"
                );
                0
            });
        context.plugin_id = Some(plugin_id.to_string());
        context.authority_token = None;
        let completion = super::call_completion::CallCompletionLease::for_outbound_call();
        let token = format!("ctx-{}", uuid::Uuid::new_v4().simple());
        recover_mutex(
            &self.callback_authorities,
            "plugin callback authority registry",
        )
        .insert(
            token.clone(),
            CallbackAuthorityRecord {
                plugin_id: plugin_id.clone(),
                generation,
                context: context.clone(),
                completion: completion.completion.clone(),
                cancellation: tokio_util::sync::CancellationToken::new(),
            },
        );
        context.authority_token = Some(token.clone());
        (
            context,
            CallbackAuthorityLease {
                authorities: Arc::clone(&self.callback_authorities),
                token,
                completion,
            },
        )
    }

    pub(super) fn validated_callback_context(
        &self,
        attributed_plugin_id: Option<String>,
        context: Option<HostCallbackContext>,
    ) -> Result<HostCallbackContext, PluginError> {
        let plugin_key = attributed_plugin_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(str::parse::<PluginKey>)
            .transpose()
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let plugin_only = HostCallbackContext {
            plugin_id: attributed_plugin_id.clone(),
            ..HostCallbackContext::default()
        };
        let Some(context) = context else {
            return Ok(plugin_only);
        };
        let privileged = context.session_id.is_some()
            || context.call_id.is_some()
            || context.workspace_root.is_some()
            || context.tool_name.is_some()
            || context.caller.is_some();
        let Some(token) = context.authority_token.as_deref() else {
            if privileged {
                return Err(PluginError::from_kind(
                    PluginErrorKind::PolicyDenied,
                    "plugin callback supplied privileged context without a host authority token",
                ));
            }
            return Ok(plugin_only);
        };
        let record = recover_mutex(
            &self.callback_authorities,
            "plugin callback authority registry",
        )
        .get(token)
        .cloned()
        .ok_or_else(|| {
            PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "plugin callback authority token is unknown or expired",
            )
        })?;
        let Some(plugin_key) = plugin_key else {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "privileged plugin callback requires transport-attributed plugin identity",
            ));
        };
        if record.plugin_id != plugin_key {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "plugin callback authority token belongs to a different plugin",
            ));
        }
        if context.session_id != record.context.session_id
            || context.call_id != record.context.call_id
            || context.workspace_root != record.context.workspace_root
            || context.tool_name != record.context.tool_name
            || context
                .caller
                .as_ref()
                .is_some_and(|caller| Some(caller) != record.context.caller.as_ref())
        {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "plugin callback context does not match its host authority token",
            ));
        }
        let current_generation = self
            .effect_scope(&plugin_key)
            .map(|scope| scope.generation())
            .ok_or_else(|| {
                PluginError::from_kind(
                    PluginErrorKind::PolicyDenied,
                    "plugin callback authority has no active effect generation",
                )
            })?;
        if current_generation != record.generation {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "plugin callback authority belongs to a stale plugin generation",
            ));
        }
        let mut trusted = record.context;
        trusted.plugin_id = Some(plugin_key.to_string());
        trusted.authority_token = Some(token.to_string());
        Ok(trusted)
    }

    /// Routes an inter-plugin `service/invoke` callback from `consumer_id` to
    /// the bound provider plugin after validating contract and permissions.
    pub async fn invoke_service_for_plugin(
        &self,
        consumer: &str,
        request: PluginServiceInvokeInput,
        context: Option<HostCallbackContext>,
    ) -> Result<PluginServiceInvokeOutput, PluginError> {
        let context = self.validated_callback_context(Some(consumer.to_string()), context)?;
        let completion_context = context.clone();
        self.run_in_callback_completion(&completion_context, async move {
            request
                .validate()
                .map_err(|error| PluginError::invalid_params_error(&error))?;
            let key = PluginServiceBindingKey {
                consumer: consumer.to_string(),
                service: request.service.clone(),
                api_version: request.api_version,
            };
            let binding = self
                .service_bindings
                .read()
                .await
                .get(&key)
                .cloned()
                .ok_or_else(|| {
                    PluginError::invalid_params(format!(
                        "plugin `{consumer}` did not resolve service `{}` API v{}",
                        request.service, request.api_version
                    ))
                })?;
            let method_contract =
                binding
                    .methods
                    .get(&request.method)
                    .cloned()
                    .ok_or_else(|| {
                        PluginError::invalid_params(format!(
                            "service `{}` API v{} does not declare method `{}`",
                            request.service, request.api_version, request.method
                        ))
                    })?;
            method_contract
                .input
                .validate_value(&request.input)
                .map_err(|error| {
                    PluginError::invalid_params(format!(
                        "service `{}@v{}::{}` input is invalid: {error}",
                        request.service, request.api_version, request.method
                    ))
                })?;
            let provider_key: PluginKey = binding.provider.parse().map_err(|error| {
                PluginError::internal(format!(
                    "resolved service provider `{}` is invalid: {error}",
                    binding.provider
                ))
            })?;
            let transport = self
                .plugin_transports
                .get(&provider_key, "primary")
                .ok_or_else(|| {
                    PluginError::from_kind(
                        PluginErrorKind::HostUnavailable,
                        format!(
                            "service provider `{}` is not active for `{}` API v{}",
                            binding.provider, request.service, request.api_version
                        ),
                    )
                })?;
            let params = serde_json::to_value(&request)
                .map_err(|error| PluginError::invalid_params_error(&error))?;
            let call = self.run_in_authorized_callback_context(
                &provider_key,
                context,
                transport.dispatch(method::SERVICE_INVOKE, params),
            );
            let value =
                crate::sdk::permission_wait::timeout(std::time::Duration::from_secs(30), call)
                    .await
                    .map_err(|_| {
                        PluginError::internal(format!(
                            "service `{}` API v{} invocation timed out",
                            request.service, request.api_version
                        ))
                    })?
                    .map_err(transport_to_plugin_error)?;
            method_contract
                .output
                .validate_value(&value)
                .map_err(|error| {
                    PluginError::internal(format!(
                        "service provider `{}` returned invalid output for `{}@v{}::{}`: {error}",
                        binding.provider, request.service, request.api_version, request.method
                    ))
                })?;
            Ok(PluginServiceInvokeOutput {
                provider: binding.provider,
                output: value,
            })
        })
        .await
    }

    /// Attempts to ingest a streaming tool-output event emitted by `plugin_id`;
    /// returns `Ok(true)` if handled as a stream event or `Ok(false)` otherwise.
    pub async fn ingest_stream_event_for_plugin(
        &self,
        plugin_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<bool, PluginError> {
        let Some(plugin_key) = plugin_id.parse().ok() else {
            return Ok(false);
        };
        let transport = self.plugin_transports.get(&plugin_key, "primary");
        let Some(transport) = transport else {
            return Ok(false);
        };
        if matches!(
            method,
            method::TOOL_STREAM_CHUNK | method::TOOL_STREAM_END | method::TOOL_STREAM_ERROR
        ) {
            let context = self.validated_callback_context(
                Some(plugin_id.to_owned()),
                callback_context_from_params(&params)?,
            )?;
            if context.authority_token.is_none() {
                return Err(PluginError::from_kind(
                    PluginErrorKind::PolicyDenied,
                    "plugin stream callback requires an originating host authority",
                ));
            }
            return host_api::run_in_isolated_host_callback_context(
                context,
                transport.ingest_stream_event(method, params),
            )
            .await
            .map_err(transport_to_plugin_error);
        }
        transport
            .ingest_stream_event(method, params)
            .await
            .map_err(transport_to_plugin_error)
    }

    /// Returns the shared `StatusRegistry` owned by this host handle.
    pub fn status_registry(&self) -> Arc<crate::status::StatusRegistry> {
        Arc::clone(&self.statuses)
    }

    /// Returns the shared `PluginLogStore` owned by this host handle.
    pub fn log_store(&self) -> Arc<PluginLogStore> {
        Arc::clone(&self.logs)
    }

    /// Records the manifest hook catalog for a loaded plugin.
    pub fn set_plugin_hook_catalog(
        &self,
        registration: HostHookRegistration,
    ) -> Result<(), PluginError> {
        let owner = self.ensure_effect_scope(&registration.plugin_id);
        self.hook_catalog
            .insert(&owner, "host.hooks", "manifest".into(), registration)
            .map_err(|error| host_unavailable_error("register a plugin hook catalog", &error))
    }

    /// Installs or clears a listener invoked whenever the tool registry changes.
    pub fn set_tool_registry_event_listener(&self, listener: Option<ToolRegistryEventListener>) {
        *recover_write(
            &self.tool_registry_event_listener,
            "tool registry event listener",
        ) = listener;
    }

    /// Returns the most recent tool-registry change event, if any.
    pub fn latest_tool_registry_event(&self) -> Option<ToolRegistryChangedEvent> {
        recover_read(&self.tool_registry_events, "tool registry events")
            .back()
            .cloned()
    }

    fn latest_visible_tool_registry_event(
        &self,
        scope: Option<&PluginScopeKey>,
    ) -> Option<ToolRegistryChangedEvent> {
        recover_read(&self.tool_registry_events, "tool registry events")
            .iter()
            .rev()
            .find(|event| tool_registry_event_visible_in_scope(event, scope))
            .cloned()
    }

    /// Returns all buffered tool-registry change events after `since_generation`.
    pub fn tool_registry_events_since(
        &self,
        after_generation: Option<u64>,
        limit: usize,
    ) -> Vec<ToolRegistryChangedEvent> {
        let limit = limit.clamp(1, 500);
        recover_read(&self.tool_registry_events, "tool registry events")
            .iter()
            .filter(|event| {
                after_generation
                    .map(|generation| event.generation > generation)
                    .unwrap_or(true)
            })
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    pub(super) fn record_tool_registry_event(&self, event: ToolRegistryChangedEvent) {
        let listener = recover_read(
            &self.tool_registry_event_listener,
            "tool registry event listener",
        )
        .clone();
        let mut events = recover_write(&self.tool_registry_events, "tool registry events");
        events.push_back(event.clone());
        while events.len() > 256 {
            events.pop_front();
        }
        drop(events);
        if let Some(listener) = listener {
            listener(event);
        }
    }

    /// Appends a structured log record for `plugin_id` to the host log store.
    pub fn append_plugin_log(
        &self,
        plugin_id: impl Into<String>,
        level: impl Into<String>,
        source: impl Into<String>,
        message: impl Into<String>,
        fields: serde_json::Value,
    ) -> Option<PluginLogRecord> {
        let plugin_id = plugin_id.into();
        let plugin_key = match plugin_id.parse() {
            Ok(plugin_key) => plugin_key,
            Err(error) => {
                tracing::warn!(
                    plugin_id,
                    diagnostic = %error,
                    "plugin log record was rejected because the plugin id is invalid"
                );
                return None;
            }
        };
        Some(
            self.logs
                .append(&plugin_key, level, source, message, fields),
        )
    }

    /// Queries recent log records, optionally filtered by `plugin_id` and
    /// capped at `limit`.
    pub fn plugin_logs(
        &self,
        plugin_id: &str,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Vec<PluginLogRecord> {
        let plugin_key = match plugin_id.parse() {
            Ok(plugin_key) => plugin_key,
            Err(error) => {
                tracing::warn!(
                    plugin_id,
                    diagnostic = %error,
                    "plugin logs could not be listed because the plugin id is invalid"
                );
                return Vec::new();
            }
        };
        self.logs.list(&plugin_key, after_seq, limit)
    }

    /// Replace the underlying [`HostClient`] live (used after the runtime is
    /// constructed and we can install the real implementation).
    pub async fn install_client(&self, client: Arc<dyn HostClient>) {
        *self.inner.write().await = client;
    }

    /// Associates a plugin's canonical `PluginKey` with its short manifest name.
    pub fn set_plugin_manifest_name(&self, plugin_id: PluginKey, plugin_name: impl Into<String>) {
        recover_write(&self.plugin_names, "plugin name registry")
            .insert(plugin_id, plugin_name.into());
    }

    /// Remove every in-memory contribution made while a plugin was
    /// initializing. Exact scope identity prevents an older generation from
    /// deleting registrations created by a newer instance with the same id.
    pub async fn rollback_failed_plugin_for_scope(
        &self,
        plugin_id: &PluginKey,
        scope: &Arc<PluginEffectScope>,
    ) {
        self.dispose_plugin_resources_for_scope(plugin_id, scope)
            .await;
    }

    /// Rolls back resources owned by `plugin_id`'s current effect scope after
    /// a failed preparation or initialization step.
    pub async fn rollback_failed_plugin(&self, plugin_id: &PluginKey) {
        self.dispose_plugin_resources(plugin_id).await;
    }

    /// Idempotently release the exact effect scope associated with one plugin
    /// generation. Plugin-wide fallback cleanup runs only when that scope is
    /// still the current generation after asynchronous disposal completes.
    pub async fn dispose_plugin_resources_for_scope(
        &self,
        plugin_id: &PluginKey,
        scope: &Arc<PluginEffectScope>,
    ) {
        let report = scope.dispose().await;
        for error in report.errors {
            self.logs.append(
                plugin_id,
                "error",
                "effects",
                format!(
                    "plugin effect disposal failed for generation {}: {error}",
                    scope.generation()
                ),
                serde_json::json!({ "generation": scope.generation() }),
            );
        }
        // Acquire every asynchronous lock before checking the current owner.
        // Keep the generation read lock through the synchronous cleanup so
        // begin_plugin_instance cannot publish a successor midway through it.
        let mut tokens = self.tokens.lock().await;
        let mut bindings = self.service_bindings.write().await;
        let scopes = recover_read(&self.effect_scopes, "plugin effect scope registry");
        if !scopes
            .get(plugin_id)
            .is_some_and(|current| Arc::ptr_eq(current, scope))
        {
            return;
        }
        if let Some(token) = tokens.remove(plugin_id) {
            self.callback_routes.remove(&token);
        }
        self.plugin_transports.remove_plugin(plugin_id);
        bindings.retain(|key, binding| {
            key.consumer != plugin_id.to_string() && binding.provider != plugin_id.to_string()
        });
        recover_write(&self.plugin_indices, "plugin index registry").remove(plugin_id);
        recover_write(&self.plugin_names, "plugin name registry").remove(plugin_id);
        self.hook_catalog.remove_plugin(plugin_id);
        recover_write(&self.tool_registry, "plugin tool registry").remove_plugin(plugin_id);
        recover_write(&self.tool_registry_events, "tool registry events")
            .retain(|event| &event.plugin != plugin_id);
        self.display.remove_plugin(plugin_id);
        self.themes.remove_plugin(plugin_id);
        recover_write(&self.host_notifications, "plugin host notification queue")
            .retain(|notification| notification.plugin_id != plugin_id.to_string());
        self.quotas.remove_plugin(plugin_id);
    }

    /// Disposes all resources belonging to `plugin_id`'s current effect scope.
    pub async fn dispose_plugin_resources(&self, plugin_id: &PluginKey) {
        let scope = self.effect_scope(plugin_id);
        if let Some(scope) = scope {
            self.dispose_plugin_resources_for_scope(plugin_id, &scope)
                .await;
        }
    }

    /// Returns the full HTTP callback endpoint URL for `plugin_id`, if
    /// `callback_base_url` is configured.
    pub fn callback_url(&self, plugin_id: &str) -> Option<String> {
        self.callback_base_url
            .as_ref()
            .map(|base| format!("{}/plugin-rpc/{}", base.trim_end_matches('/'), plugin_id))
    }

    /// Returns a `HostClient` scoped to `plugin_id`'s current effect scope.
    pub fn scoped_host_client(
        self: &Arc<Self>,
        plugin_id: impl Into<String>,
    ) -> Arc<dyn HostClient> {
        let plugin_id = plugin_id.into();
        let plugin_key: PluginKey = plugin_id
            .parse()
            .expect("scoped host client requires a validated plugin id");
        let effect_scope = self.ensure_effect_scope(&plugin_key);
        self.scoped_host_client_for_scope(plugin_id, effect_scope)
    }

    /// Returns a `HostClient` pinned to an explicit `scope` for `plugin_id`.
    pub fn scoped_host_client_for_scope(
        self: &Arc<Self>,
        plugin_id: impl Into<String>,
        effect_scope: Arc<PluginEffectScope>,
    ) -> Arc<dyn HostClient> {
        let plugin_id = plugin_id.into();
        let plugin_key: PluginKey = plugin_id
            .parse()
            .expect("scoped host client requires a validated plugin id");
        debug_assert_eq!(effect_scope.plugin_id(), &plugin_key);
        debug_assert!(self.is_current_effect_scope(&plugin_key, &effect_scope));
        Arc::new(ScopedHostClient {
            handle: Arc::clone(self),
            plugin_id,
            plugin_key,
            effect_scope,
        })
    }

    /// Builds the bidirectional stdio callback handler closure for `plugin_id`.
    pub fn host_handler_for(
        self: &Arc<Self>,
        plugin_id: impl Into<String>,
    ) -> crate::transport::stdio::HostHandler {
        let this = Arc::downgrade(self);
        let plugin_id = plugin_id.into();
        Arc::new(move |method: String, params: serde_json::Value| {
            let this = this.clone();
            let plugin_id = plugin_id.clone();
            Box::pin(async move {
                let this = this
                    .upgrade()
                    .ok_or_else(|| host_unavailable("plugin host has been dropped"))?;
                this.handle_call_for_plugin(plugin_id.to_string().as_str(), &method, params)
                    .await
            })
        })
    }

    /// Dispatches a host callback RPC `method` with `params` without an
    /// explicit plugin identity override.
    pub async fn handle_call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        self.handle_call_for_plugin("", method, params).await
    }

    /// Dispatches a host callback RPC `method` with `params` attributed to
    /// `plugin_id`, enforcing quotas, scope leases, and callback authority.
    pub async fn handle_call_for_plugin(
        &self,
        plugin_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        let plugin_id = (!plugin_id.is_empty()).then(|| plugin_id.to_string());
        let callback_context = self.validated_callback_context(
            plugin_id.clone(),
            callback_context_from_params(&params)?,
        )?;
        // Per-plugin quota guard. Skipped for callbacks that aren't tied to
        // any plugin (i.e. handle_call without a plugin_id) since those
        // can't be attributed to a quota bucket.
        let _quota_guard = match plugin_id.as_deref() {
            Some(pid) => {
                let plugin_key: PluginKey = pid.parse().map_err(|err| {
                    PluginError::internal(format_args!("invalid plugin id `{pid}`: {err}"))
                        .with_hook(method)
                        .with_plugin(pid)
                })?;
                Some(self.quotas.acquire(&plugin_key).map_err(|err| {
                    PluginError::internal(err)
                        .with_hook(method)
                        .with_plugin(pid)
                })?)
            }
            None => None,
        };
        let completion_context = callback_context.clone();
        self.run_in_callback_completion(
            &completion_context,
            host_api::run_in_isolated_host_callback_context(callback_context, async {
                let inner = self.inner.read().await.clone();
                match method {
                    method::HOST_LOG => {
                        let p: HostLogParams = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.log(p.level, p.message, p.fields),
                        )
                        .await;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_EVENT_PUBLISH => {
                        let env: EventEnvelope = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.publish_event(env),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_EVENT_SUBSCRIBE => {
                        let p: HostSubscribeParams = parse(params)?;
                        let sub: EventSubscription = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.subscribe_events(p.filter),
                        )
                        .await?;
                        Ok(serde_json::json!({ "subscription_id": sub.id }))
                    }
                    method::HOST_EVENT_UNSUBSCRIBE => {
                        let p: HostUnsubscribeParams = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.unsubscribe_events(p.subscription_id),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_CONFIG_READ => {
                        let p: HostConfigReadParams = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.read_config(p.path),
                        )
                        .await
                    }
                    method::HOST_PERMISSION_CHECK_PATH => {
                        let p: HostRequestParams<crate::sdk::host_api::PathPermissionQuery> =
                            parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.check_path_permission(p.request),
                        )
                        .await?;
                        serde_json::to_value(out).map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PERMISSION_CHECK_NETWORK => {
                        let p: HostPermissionCheckNetworkParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.check_network_permission(p.target),
                        )
                        .await?;
                        serde_json::to_value(out).map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PERMISSION_CHECK_RESOLVED_NETWORK => {
                        #[derive(serde::Deserialize)]
                        struct Params {
                            original: String,
                            resolved: String,
                        }
                        let p: Params = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.check_resolved_network_permission(p.original, p.resolved),
                        )
                        .await?;
                        serde_json::to_value(out).map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PERMISSION_REQUIRE_PATH => {
                        let p: HostRequestParams<crate::sdk::host_api::PathPermissionQuery> =
                            parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            crate::sdk::permission_wait::waiting(
                                inner.require_path_permission(p.request),
                            ),
                        )
                        .await?;
                        Ok(serde_json::Value::Null)
                    }
                    method::HOST_PERMISSION_REQUIRE_NETWORK => {
                        let p: HostPermissionCheckNetworkParams = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            crate::sdk::permission_wait::waiting(
                                inner.require_network_permission(p.target),
                            ),
                        )
                        .await?;
                        Ok(serde_json::Value::Null)
                    }
                    method::HOST_CONFIG_RELOAD_REQUEST => {
                        let _p: HostConfigReloadParams = parse(params)?;
                        let out = inner.request_config_reload().await?;
                        serde_json::to_value(out).map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_CONFIG_RELOAD_STATUS => {
                        let p: super::HostConfigReloadStatusParams = parse(params)?;
                        let out = inner.config_reload_status(p.request).await?;
                        serde_json::to_value(out).map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TOOL_INVOKE => {
                        let p: HostInvokeToolParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.invoke_tool(p.tool, p.input),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_SERVICE_INVOKE => {
                        let p: HostRequestParams<PluginServiceInvokeInput> = parse(params)?;
                        let consumer = plugin_id.as_deref().ok_or_else(|| {
                            PluginError::invalid_params(
                                "service invocation requires an attributed consumer plugin",
                            )
                        })?;
                        let out = self
                            .invoke_service_for_plugin(
                                consumer,
                                p.request,
                                host_api::current_host_callback_context(),
                            )
                            .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_ASK_USER => {
                        let p: HostRequestParams<AskUserRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.ask_user(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_SESSION_OP => {
                        let p: HostRequestParams<crate::sdk::host_api::SessionOp> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.session_op(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_SESSION_STREAM => {
                        let p: HostRequestParams<HostSessionStreamRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.session_stream(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_WORKSPACE_QUERY => {
                        let p: HostRequestParams<HostWorkspaceQueryRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.workspace_query(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_COMPANION_CONTEXT => {
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.companion_context(),
                        )
                        .await
                    }
                    method::HOST_COMPANION_OPERATION => {
                        let p: HostRequestParams<crate::sdk::host_api::CompanionRequest> =
                            parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.companion_operation(p.request),
                        )
                        .await
                    }
                    method::HOST_MANAGE_INTEGRATIONS => {
                        let p: HostRequestParams<crate::sdk::host_api::IntegrationRequest> =
                            parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.manage_integrations(p.request),
                        )
                        .await
                    }
                    method::HOST_BOT_CONTEXT => {
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.bot_context(),
                        )
                        .await
                    }
                    method::HOST_BOT_OPERATION => {
                        let p: HostRequestParams<crate::sdk::host_api::BotRequest> = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.bot_operation(p.request),
                        )
                        .await
                    }
                    method::HOST_AGENT_SPAWN => {
                        let p: HostRequestParams<AgentSpawnRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.spawn_agent(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_AGENT_MESSAGE => {
                        let p: HostRequestParams<AgentMessageRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.message_agent(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_AGENT_WAIT => {
                        let p: HostRequestParams<AgentWaitRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.wait_agent(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_AGENT_FOLLOWUP => {
                        let p: HostRequestParams<AgentMessageRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.followup_agent(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_AGENT_CANCEL => {
                        let p: HostRequestParams<AgentTargetRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.cancel_agent(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TEAM_OPERATION => {
                        let p: HostRequestParams<crate::sdk::host_api::AgentTeamOperation> =
                            parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.team_operation(p.request),
                        )
                        .await
                    }
                    method::HOST_TOOL_LIST => {
                        let _p: HostListToolsParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.list_tools(),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_CONTEXT_STATUS => {
                        let p: HostRequestParams<HostContextStatusRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.get_context_status(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_IMAGE_EXECUTE => {
                        let p: HostRequestParams<HostImageExecuteRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.image_execute(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_COMMAND_REGISTRY_REGISTER => {
                        let p: HostRequestParams<HostCommandRegisterRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("command.registry.register requires plugin id")
                        })?;
                        let response =
                            self.command_upsert_for_plugin(&plugin_id, p.request.command)?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_COMMAND_REGISTRY_UPDATE => {
                        let p: HostRequestParams<HostCommandUpdateRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("command.registry.update requires plugin id")
                        })?;
                        let response =
                            self.command_upsert_for_plugin(&plugin_id, p.request.command)?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_COMMAND_REGISTRY_REMOVE => {
                        let p: HostRequestParams<HostCommandRemoveRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("command.registry.remove requires plugin id")
                        })?;
                        let response = self.command_remove_for_plugin(&plugin_id, &p.request.id)?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_COMMAND_REGISTRY_LIST => {
                        let response = self.registered_command_list_response()?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TOOL_REGISTRY_REGISTER => {
                        let p: HostRequestParams<HostToolRegisterRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("tool.registry.register requires plugin id")
                        })?;
                        let response = self.tool_upsert_for_plugin(&plugin_id, p.request.tool)?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TOOL_REGISTRY_UPDATE => {
                        let p: HostRequestParams<HostToolUpdateRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("tool.registry.update requires plugin id")
                        })?;
                        let response = self.tool_upsert_for_plugin(&plugin_id, p.request.tool)?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TOOL_REGISTRY_REMOVE => {
                        let p: HostRequestParams<HostToolRemoveRequest> = parse(params)?;
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("tool.registry.remove requires plugin id")
                        })?;
                        let response = self.tool_remove_for_plugin(
                            &plugin_id,
                            &p.request.name,
                            p.request.by_model_name,
                        )?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_TOOL_REGISTRY_LIST => {
                        let response = self.registered_tool_list_response()?;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_STORAGE_GET => {
                        let p: HostRequestParams<HostStorageGetRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.storage_get(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_STORAGE_SET => {
                        let p: HostRequestParams<HostStorageSetRequest> = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.storage_set(p.request),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_STORAGE_DELETE => {
                        let p: HostRequestParams<HostStorageDeleteRequest> = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.storage_delete(p.request),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_STORAGE_LIST => {
                        let p: HostStorageListParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.storage_list(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_SECRET_GET => {
                        let p: HostRequestParams<HostSecretGetRequest> = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.secret_get(p.request),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_SECRET_SET => {
                        let p: HostRequestParams<HostSecretSetRequest> = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.secret_set(p.request),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_SECRET_DELETE => {
                        let p: HostRequestParams<HostSecretDeleteRequest> = parse(params)?;
                        host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.secret_delete(p.request),
                        )
                        .await?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_SECRET_LIST => {
                        let _p: HostSecretListParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.secret_list(),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PLUGIN_STATUS_LIST => {
                        let response = self.plugin_status_list_response();
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PLUGIN_LIST => {
                        // Plugin discovery is metadata only: it names loaded
                        // plugins and their tools, and never grants a caller
                        // authority over them.
                        serde_json::to_value(self.plugin_list_response())
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_PLUGIN_STATUS_GET => {
                        let p: HostRequestParams<HostPluginStatusGetRequest> = parse(params)?;
                        let response = self.plugin_status_get_response(&p.request.plugin_id);
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_LSP_LIST_SERVERS => {
                        let _p: HostLspListServersParams = parse(params)?;
                        let out = host_api::run_in_host_callback_context(
                            scoped_context(plugin_id, None),
                            inner.lsp_list_servers(),
                        )
                        .await?;
                        serde_json::to_value(&out)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_HOOK_LIST => {
                        let response = self.hook_list_response().await;
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_UI_DISPLAY_CONTRIBUTE => {
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("ui.display.contribute requires plugin id")
                        })?;
                        let p: HostRequestParams<HostDisplayContributeRequest> = parse(params)?;
                        self.display_contribute(&plugin_id, p.request)?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_UI_DISPLAY_REMOVE => {
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("ui.display.remove requires plugin id")
                        })?;
                        let p: HostRequestParams<HostDisplayRemoveRequest> = parse(params)?;
                        let removed = self.display_remove(&plugin_id, &p.request.contribution_id);
                        serde_json::to_value(&HostDisplayRemoveResponse { removed })
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_NOTIFY => {
                        let plugin_id = plugin_id
                            .ok_or_else(|| host_unavailable("notify requires plugin id"))?;
                        let p: HostRequestParams<PluginNotifyRequest> = parse(params)?;
                        self.push_host_notification(&plugin_id, p.request);
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_UI_THEME_REGISTER => {
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("ui.theme.register requires plugin id")
                        })?;
                        let p: HostRequestParams<HostThemeRegisterRequest> = parse(params)?;
                        self.theme_register(&plugin_id, p.request)?;
                        Ok(serde_json::Value::Object(Default::default()))
                    }
                    method::HOST_UI_THEME_LIST => {
                        let response = self.theme_list_response();
                        serde_json::to_value(&response)
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    method::HOST_UI_THEME_REMOVE => {
                        let plugin_id = plugin_id.ok_or_else(|| {
                            host_unavailable("ui.theme.remove requires plugin id")
                        })?;
                        let p: HostRequestParams<HostThemeRemoveRequest> = parse(params)?;
                        let removed = self.theme_remove(&plugin_id, &p.request.id);
                        serde_json::to_value(&HostThemeRemoveResponse { removed })
                            .map_err(|e| PluginError::invalid_params_error(&e))
                    }
                    other => Err(PluginError::not_implemented(other)),
                }
            }),
        )
        .await
    }

    fn own_global_tool(
        &self,
        owner: &Arc<PluginEffectScope>,
        key: &ToolKey,
        kind: &'static str,
    ) -> Result<crate::registration_owner::RegistrationOwner, PluginError> {
        let registry = Arc::downgrade(&self.tool_registry);
        let cleanup_key = key.clone();
        crate::registration_owner::RegistrationOwner::new(
            owner,
            kind,
            key.name().to_string(),
            move |id| {
                if let Some(registry) = registry.upgrade() {
                    recover_write(&registry, "plugin tool registry disposer")
                        .remove_exact(&cleanup_key, &id);
                }
                Ok(())
            },
        )
        .map_err(|error| host_unavailable_error("own a plugin tool registration", &error))
    }

    pub(super) fn own_manifest_tools(
        &self,
        owner: &Arc<PluginEffectScope>,
        manifest: &crate::sdk::PluginManifest,
        registry: &mut PluginToolRegistry,
    ) -> Result<(), PluginError> {
        for definition in &manifest.tools {
            let key = ToolKey::new(owner.plugin_id().clone(), definition.name.clone())?;
            // Init and live handoff may already have replaced a default. Its
            // current process owner must retain the replacement's ownership.
            if registry.lookup_tool_by_key(&key).is_some() && !registry.has_owner(&key) {
                let ownership = self.own_global_tool(owner, &key, "host.manifest.tools")?;
                registry.assign_owner(key, ownership);
            }
        }
        Ok(())
    }

    /// Refuse a command whose spellings would make one name ambiguous.
    ///
    /// Two declarations may share `/name` only when the session kinds they
    /// serve do not overlap: `/new` may exist once for projects and once for
    /// Bots, but not twice for projects. Registration answers this, so a
    /// client never has to pick between two candidates in one conversation.
    fn ensure_command_name_available(
        &self,
        plugin_id: &PluginKey,
        scope: Option<&PluginScopeKey>,
        definition: &crate::sdk::CommandDefinition,
    ) -> Result<(), PluginError> {
        let own_key = command_registry_name(plugin_id, definition.id.as_str());
        for (key, entry) in self.command_registry.visible(scope) {
            if key == own_key {
                continue;
            }
            let other = &entry.value;
            let Some(name) = definition.conflicting_name(&other.command) else {
                continue;
            };
            return Err(PluginError::invalid_params(format!(
                "command `/{name}` is already declared by `{}/{}` for an overlapping session kind",
                other.plugin_id, other.command.id
            )));
        }
        Ok(())
    }

    pub(super) fn command_upsert_for_plugin(
        &self,
        plugin_id: &str,
        definition: crate::sdk::CommandDefinition,
    ) -> Result<HostCommandMutationResponse, PluginError> {
        let plugin_key: PluginKey = plugin_id.parse()?;
        let registered =
            recover_read(&self.plugin_indices, "plugin index registry").contains_key(&plugin_key);
        if !registered {
            return Err(host_unavailable(format!(
                "plugin `{plugin_id}` is not registered"
            )));
        }
        definition.validate().map_err(PluginError::invalid_params)?;
        let scope = current_tool_scope();
        self.ensure_command_name_available(&plugin_key, scope.as_ref(), &definition)?;
        let owner = self.ensure_effect_scope(&plugin_key);
        let _lease = owner
            .lease()
            .map_err(|error| host_unavailable_error("register a plugin command", &error))?;
        let registry_name = command_registry_name(&plugin_key, definition.id.as_str());
        let item = CommandCatalogItem {
            plugin_id: plugin_key.clone(),
            accepts_empty_input: definition.input.default_value().is_ok(),
            default_input: definition
                .input
                .default_value()
                .unwrap_or(serde_json::Value::Null),
            command: definition.clone(),
        };
        self.command_registry
            .register_with_effect_kind(
                &owner,
                scope,
                registry_name,
                item,
                "host.command",
                definition.id.clone(),
            )
            .map_err(|error| host_unavailable_error("register a plugin command", &error))?;
        Ok(HostCommandMutationResponse {
            generation: self.bump_command_generation(),
            command: Some(definition),
        })
    }

    pub(super) fn command_remove_for_plugin(
        &self,
        plugin_id: &str,
        command_id: &str,
    ) -> Result<HostCommandMutationResponse, PluginError> {
        let plugin_key: PluginKey = plugin_id.parse()?;
        let owner = self.effect_scope(&plugin_key).ok_or_else(|| {
            host_unavailable(format!("plugin `{plugin_id}` has no active effect scope"))
        })?;
        let registry_name = command_registry_name(&plugin_key, command_id);
        let commands = self.command_registry();
        let mut removed = None;
        if let Some(scope) = current_tool_scope() {
            removed = commands
                .remove_owned(&owner, Some(&scope), &registry_name)
                .map(|entry| entry.value.command);
        }
        if removed.is_none() {
            removed = commands
                .remove_owned(&owner, None, &registry_name)
                .map(|entry| entry.value.command);
        }
        let generation = if removed.is_some() {
            self.bump_command_generation()
        } else {
            self.command_generation()
        };
        Ok(HostCommandMutationResponse {
            generation,
            command: removed,
        })
    }

    fn command_generation(&self) -> u64 {
        self.command_generation.load(Relaxed)
    }

    fn bump_command_generation(&self) -> u64 {
        self.command_generation.fetch_add(1, Relaxed) + 1
    }

    pub(super) fn registered_command_list_response(
        &self,
    ) -> Result<HostRegisteredCommandListResponse, PluginError> {
        let scope = current_tool_scope();
        let registry = self.command_registry();
        let mut items = registry
            .visible(scope.as_ref())
            .into_values()
            .map(|entry| entry.value)
            .collect::<Vec<_>>();
        sort_command_catalog(&mut items);
        let commands = items.into_iter().map(|item| item.command).collect();
        Ok(HostRegisteredCommandListResponse {
            generation: self.command_generation(),
            commands,
        })
    }

    pub(super) fn tool_upsert_for_plugin(
        &self,
        plugin_id: &str,
        definition: crate::sdk::ToolDefinition,
    ) -> Result<HostToolMutationResponse, PluginError> {
        let plugin_key: PluginKey = plugin_id.parse()?;
        let registered =
            recover_read(&self.plugin_indices, "plugin index registry").contains_key(&plugin_key);
        if !registered {
            return Err(host_unavailable(format!(
                "plugin `{plugin_id}` is not registered"
            )));
        }
        let tool = RegisteredTool::new(plugin_key.clone(), definition)
            .map_err(PluginError::invalid_params)?;
        let tool_key = tool.tool_key().clone();
        let plugin_tool_name = tool.tool_name().to_string();
        let owner = self.ensure_effect_scope(&plugin_key);
        let _lease = owner
            .lease()
            .map_err(|error| host_unavailable_error("register a plugin tool", &error))?;
        let scope = current_tool_scope();

        if let Some(scope) = scope {
            let owner = self
                .callback_effect_owner(&plugin_key)
                .or_else(|| self.effect_scope(&plugin_key))
                .ok_or_else(|| {
                    host_unavailable(format!("plugin `{plugin_id}` has no active effect scope"))
                })?;
            let existed = self.scoped_tools.resolve(Some(&scope), &tool_key).is_some()
                || recover_read(&self.tool_registry, "plugin tool registry")
                    .lookup_tool_by_key(&tool_key)
                    .is_some();
            self.scoped_tools
                .replace_owned(
                    &owner,
                    Some(scope.clone()),
                    tool_key.clone(),
                    tool.clone(),
                    "host.tool",
                    format!("{scope}:{plugin_tool_name}"),
                )
                .map_err(|error| PluginError::internal_error(&error))?;
            let generation =
                recover_write(&self.tool_registry, "plugin tool registry").touch_generation();
            let event = ToolRegistryChangedEvent {
                kind: if existed {
                    ToolRegistryChangeKind::Updated
                } else {
                    ToolRegistryChangeKind::Registered
                },
                generation,
                timestamp_ms: unix_timestamp_ms(),
                plugin: plugin_key,
                tool_key,
                scope: Some(scope.to_string()),
                tool: Some(tool.definition().clone()),
            };
            self.record_tool_registry_event(event.clone());
            return Ok(HostToolMutationResponse {
                generation,
                model_name: Some(tool.canonical_name()),
                tool: Some(tool.into_definition()),
                event: Some(event),
            });
        }

        let mut tool_registry = recover_write(&self.tool_registry, "plugin tool registry");
        let kind = if tool_registry.lookup_tool_by_key(&tool_key).is_some() {
            ToolRegistryChangeKind::Updated
        } else {
            ToolRegistryChangeKind::Registered
        };
        let ownership = self.own_global_tool(&owner, &tool_key, "host.tool")?;
        let tool = tool_registry.upsert_owned(tool, ownership);
        let event = ToolRegistryChangedEvent {
            kind,
            generation: tool_registry.generation(),
            timestamp_ms: unix_timestamp_ms(),
            plugin: tool.plugin_key().clone(),
            tool_key: tool.tool_key().clone(),
            scope: None,
            tool: Some(tool.definition().clone()),
        };
        let generation = tool_registry.generation();
        drop(tool_registry);
        self.record_tool_registry_event(event.clone());
        Ok(HostToolMutationResponse {
            generation,
            model_name: Some(tool.canonical_name()),
            tool: Some(tool.into_definition()),
            event: Some(event),
        })
    }

    pub(super) fn tool_remove_for_plugin(
        &self,
        plugin_id: &str,
        name: &str,
        by_model_name: bool,
    ) -> Result<HostToolMutationResponse, PluginError> {
        let plugin_key: PluginKey = plugin_id.parse()?;
        let tool_key = if by_model_name {
            let tool_key: ToolKey = name.parse()?;
            if tool_key.plugin() != &plugin_key {
                return Err(host_unavailable(format!(
                    "tool `{name}` does not belong to plugin `{plugin_id}`"
                )));
            }
            tool_key
        } else {
            ToolKey::new(plugin_key.clone(), name.to_string())?
        };
        let tool_name = tool_key.name().to_string();

        if let Some(scope) = current_tool_scope() {
            let owner = self
                .callback_effect_owner(&plugin_key)
                .or_else(|| self.effect_scope(&plugin_key))
                .ok_or_else(|| {
                    host_unavailable(format!("plugin `{plugin_id}` has no active effect scope"))
                })?;
            let removed = self
                .scoped_tools
                .remove_owned(&owner, Some(&scope), &tool_key)
                .map(|entry| entry.value);
            let fallback = recover_read(&self.tool_registry, "plugin tool registry")
                .lookup_tool_by_key(&tool_key)
                .cloned();
            let generation = if removed.is_some() {
                recover_write(&self.tool_registry, "plugin tool registry").touch_generation()
            } else {
                recover_read(&self.tool_registry, "plugin tool registry").generation()
            };
            let event = removed.as_ref().map(|tool| ToolRegistryChangedEvent {
                kind: if fallback.is_some() {
                    ToolRegistryChangeKind::Updated
                } else {
                    ToolRegistryChangeKind::Removed
                },
                generation,
                timestamp_ms: unix_timestamp_ms(),
                plugin: tool.plugin_key().clone(),
                tool_key: tool.tool_key().clone(),
                scope: Some(scope.to_string()),
                tool: Some(fallback.as_ref().unwrap_or(tool).definition().clone()),
            });
            if let Some(event) = event.as_ref() {
                self.record_tool_registry_event(event.clone());
            }
            return Ok(HostToolMutationResponse {
                generation,
                model_name: removed.as_ref().map(RegisteredTool::canonical_name),
                tool: removed.map(|tool| tool.into_definition()),
                event,
            });
        }

        let mut tool_registry = recover_write(&self.tool_registry, "plugin tool registry");
        let removed = tool_registry.remove_from_plugin(&plugin_key, tool_name.as_str());
        let generation = tool_registry.generation();
        let event = removed.as_ref().map(|tool| ToolRegistryChangedEvent {
            kind: ToolRegistryChangeKind::Removed,
            generation,
            timestamp_ms: unix_timestamp_ms(),
            plugin: tool.plugin_key().clone(),
            tool_key: tool.tool_key().clone(),
            scope: None,
            tool: Some(tool.definition().clone()),
        });
        drop(tool_registry);
        if let Some(event) = event.as_ref() {
            self.record_tool_registry_event(event.clone());
        }
        Ok(HostToolMutationResponse {
            generation,
            model_name: removed.as_ref().map(RegisteredTool::canonical_name),
            tool: removed.map(|tool| tool.into_definition()),
            event,
        })
    }

    pub(super) fn registered_tool_list_response(
        &self,
    ) -> Result<HostRegisteredToolListResponse, PluginError> {
        let scope = current_tool_scope();
        let registry = recover_read(&self.tool_registry, "plugin tool registry");
        let generation = registry.generation();
        let mut visible = registry
            .registered_tools()
            .map(|tool| (tool.tool_key().clone(), tool.clone()))
            .collect::<BTreeMap<_, _>>();
        drop(registry);
        for (key, entry) in self.scoped_tools.visible(scope.as_ref()) {
            visible.insert(key, entry.value);
        }
        let tools = visible
            .into_values()
            .map(|tool| HostRegisteredToolDescriptor {
                plugin: tool.plugin_key().clone(),
                tool_key: tool.tool_key().clone(),
                tool: tool.definition().clone(),
            })
            .collect();
        Ok(HostRegisteredToolListResponse {
            generation,
            tools,
            last_event: self.latest_visible_tool_registry_event(scope.as_ref()),
        })
    }

    pub(super) fn plugin_status_list_response(&self) -> HostPluginStatusListResponse {
        HostPluginStatusListResponse {
            statuses: self
                .statuses
                .list()
                .into_iter()
                .map(host_status_from)
                .collect(),
        }
    }

    /// Build the plugin-discovery inventory from the shared plugin registry.
    /// The host_handle does not own the loaded-plugin set directly, so it
    /// reads the plugin names map plus tool registry: plugin_id, version,
    /// summary, tags, and per-plugin tool count are projected here. Plugins
    /// load their own descriptor through the scoped client, which the
    /// host_handle fills from the connection registry.
    pub(super) fn plugin_list_response(&self) -> crate::sdk::HostPluginListResponse {
        let mut plugins = BTreeMap::<String, crate::sdk::HostPluginDescriptor>::new();
        let names = recover_read(&self.plugin_names, "plugin name registry");
        for key in names.keys() {
            plugins
                .entry(key.to_string())
                .or_insert_with(|| crate::sdk::HostPluginDescriptor {
                    plugin_id: key.clone(),
                    summary: None,
                    version: String::new(),
                    tags: Vec::new(),
                    tools: Vec::new(),
                });
        }
        drop(names);
        let registry = recover_read(&self.tool_registry, "plugin tool registry");
        for tool in registry.registered_tools_owned() {
            if let Some(descriptor) = plugins.get_mut(&tool.plugin_key().to_string()) {
                if !(tool.namespace() == "agena" && tool.plugin_name() == "tools") {
                    descriptor.tools.push(tool.canonical_name());
                }
                for tag in &tool.definition().tags {
                    let label = tag.to_string();
                    if !descriptor.tags.contains(&label) {
                        descriptor.tags.push(label);
                    }
                }
            }
        }
        for descriptor in plugins.values_mut() {
            descriptor.tools.sort();
            descriptor.tools.dedup();
        }
        crate::sdk::HostPluginListResponse {
            plugins: plugins.into_values().collect(),
        }
    }

    pub(super) fn plugin_status_get_response(
        &self,
        plugin_id: &PluginKey,
    ) -> HostPluginStatusGetResponse {
        HostPluginStatusGetResponse {
            status: self.statuses.get(plugin_id).map(host_status_from),
        }
    }

    pub(super) async fn hook_list_response(&self) -> HostHookListResponse {
        let hooks = self.hook_catalog.values();
        HostHookListResponse { hooks }
    }

    pub(super) fn display_contribute(
        &self,
        plugin_id: &str,
        req: HostDisplayContributeRequest,
    ) -> Result<(), PluginError> {
        let plugin_id = plugin_id.parse::<PluginKey>()?;
        let owner = self.ensure_effect_scope(&plugin_id);
        self.display
            .insert_if_changed(
                &owner,
                "host.display",
                req.contribution.id.clone(),
                HostDisplayContribution {
                    plugin_id,
                    contribution: req.contribution,
                },
            )
            .map_err(|error| host_unavailable_error("register a display contribution", &error))
    }

    pub(super) fn display_remove(&self, plugin_id: &str, contribution_id: &str) -> bool {
        let Ok(plugin_id) = plugin_id.parse::<PluginKey>() else {
            return false;
        };
        self.display.remove(&plugin_id, contribution_id)
    }

    /// Record a plugin notification intent through the unified `host.notify`
    /// entry. The bounded queue preserves pending requests preferentially so
    /// a late frontend can recover unanswered questions without unbounded growth.
    pub(super) fn push_host_notification(&self, plugin_id: &str, req: PluginNotifyRequest) {
        const HOST_NOTIFICATION_QUEUE_LIMIT: usize = 512;
        let Ok(plugin_id) = plugin_id.parse::<PluginKey>() else {
            return;
        };
        let mut guard = recover_write(&self.host_notifications, "plugin host notification queue");
        let notification = HostNotification {
            attention: req.attention,
            plugin_id: plugin_id.to_string(),
            title: req.title,
            body: req.body,
            severity: req.severity,
            session_id: req.session_id,
            actions: req.actions,
        };
        // Stable event identities let a resolved question replace its pending
        // intent, and prevent recovery/reload from creating duplicate alerts.
        if let Some(event) = &notification.attention
            && let Some(existing) = guard.iter_mut().find(|existing| {
                existing.plugin_id == notification.plugin_id
                    && existing
                        .attention
                        .as_ref()
                        .is_some_and(|old| old.id == event.id)
            })
        {
            // A predecessor replay during reload must never resurrect an
            // already answered request with the same stable event identity.
            if existing.attention.as_ref().is_some_and(|old| old.resolved) && !event.resolved {
                return;
            }
            *existing = notification;
            return;
        }
        guard.push_back(notification);
        while guard.len() > HOST_NOTIFICATION_QUEUE_LIMIT {
            let index = guard
                .iter()
                .position(|item| {
                    item.attention
                        .as_ref()
                        .is_none_or(|event| !event.kind.is_request() || event.resolved)
                })
                .unwrap_or(0);
            guard.remove(index);
        }
    }

    /// Snapshot of the recent plugin notifications (newest last). Frontends
    /// dedupe/consume by `plugin_id:severity:body`.
    pub fn host_notifications(&self) -> Vec<HostNotification> {
        recover_read(&self.host_notifications, "plugin host notification queue")
            .iter()
            .cloned()
            .collect()
    }

    /// Returns the current list of active plugin display contributions.
    pub fn display_list_response(&self) -> Vec<HostDisplayContribution> {
        let mut contributions = self.display.values();
        contributions.sort_by(|a, b| {
            b.contribution
                .priority
                .cmp(&a.contribution.priority)
                .then_with(|| a.plugin_id.cmp(&b.plugin_id))
                .then_with(|| a.contribution.id.cmp(&b.contribution.id))
        });
        contributions
    }

    pub(super) fn theme_register(
        &self,
        plugin_id: &str,
        req: HostThemeRegisterRequest,
    ) -> Result<(), PluginError> {
        let plugin_id = plugin_id.parse::<PluginKey>()?;
        if req.id.trim().is_empty() || req.id.trim() != req.id {
            return Err(PluginError::invalid_params(
                "theme id must be non-empty and must not contain leading or trailing whitespace",
            ));
        }
        let owner = self.ensure_effect_scope(&plugin_id);
        self.themes
            .insert(
                &owner,
                "host.theme",
                req.id.clone(),
                HostThemePalette {
                    id: req.id,
                    plugin_id,
                    display_name: req.display_name,
                    colors: req.colors,
                },
            )
            .map_err(|error| host_unavailable_error("register a theme", &error))
    }

    pub(super) fn theme_remove(&self, plugin_id: &str, id: &str) -> bool {
        let Ok(plugin_id) = plugin_id.parse::<PluginKey>() else {
            return false;
        };
        self.themes.remove(&plugin_id, id)
    }

    /// Returns the current list of registered plugin theme palettes.
    pub fn theme_list_response(&self) -> HostThemeListResponse {
        let themes = self.themes.values();
        HostThemeListResponse { themes }
    }
}
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{
    AgentMessageRequest, AgentSpawnRequest, AgentTargetRequest, AgentWaitRequest, Arc,
    AskUserRequest, BTreeMap, CallbackAuthorityRecord, CommandCatalogItem, EventEnvelope,
    EventSubscription, HashMap, HostCallbackContext, HostClient, HostCommandMutationResponse,
    HostCommandRegisterRequest, HostCommandRemoveRequest, HostCommandUpdateRequest,
    HostConfigReadParams, HostConfigReloadParams, HostContextStatusRequest,
    HostDisplayContributeRequest, HostDisplayContribution, HostDisplayRemoveRequest,
    HostDisplayRemoveResponse, HostHandle, HostHookListResponse, HostHookRegistration,
    HostImageExecuteRequest, HostInvokeToolParams, HostListToolsParams, HostLogParams,
    HostLspListServersParams, HostNotification, HostPermissionCheckNetworkParams,
    HostPluginStatusGetRequest, HostPluginStatusGetResponse, HostPluginStatusListResponse,
    HostRegisteredCommandListResponse, HostRegisteredToolDescriptor,
    HostRegisteredToolListResponse, HostRequestParams, HostSecretDeleteRequest,
    HostSecretGetRequest, HostSecretListParams, HostSecretSetRequest, HostSessionStreamRequest,
    HostStorageDeleteRequest, HostStorageGetRequest, HostStorageListParams, HostStorageSetRequest,
    HostSubscribeParams, HostThemeListResponse, HostThemePalette, HostThemeRegisterRequest,
    HostThemeRemoveRequest, HostThemeRemoveResponse, HostToolMutationResponse,
    HostToolRegisterRequest, HostToolRemoveRequest, HostToolUpdateRequest, HostUnsubscribeParams,
    HostWorkspaceQueryRequest, Mutex, PluginEffectScope, PluginEffectScopeInspect, PluginError,
    PluginErrorKind, PluginKey, PluginLogRecord, PluginLogStore, PluginNotifyRequest,
    PluginScopeKey, PluginServiceBinding, PluginServiceBindingKey, PluginServiceInvokeInput,
    PluginServiceInvokeOutput, PluginToolRegistry, PluginTransport, RegisteredTool, RwLock,
    ScopedHostClient, ScopedRegistry, ToolKey, ToolRegistryChangeKind, ToolRegistryChangedEvent,
    ToolRegistryEventListener, VecDeque, callback_context_from_params, command_registry_name,
    current_tool_scope, host_api, host_status_from, host_unavailable, method, parse,
    scoped_context, sort_command_catalog, tool_registry_event_visible_in_scope,
    transport_to_plugin_error, unix_timestamp_ms,
};
