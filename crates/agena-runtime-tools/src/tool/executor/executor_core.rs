impl ToolExecutor {
    pub fn new(
        workspace_root: impl Into<PathBuf>,
        principal: ExecutionPrincipal,
        plugins: Arc<PluginHost>,
        scheduler: Option<Arc<agena_scheduler::Scheduler>>,
        lsp_registry: Option<Arc<agena_lsp::LspRegistry>>,
    ) -> Self {
        Self {
            read_path_authorizer: None,
            path_effect_authorizer: None,
            dispatch_tool_after: true,
            session_relation_kind: agena_domain::SessionRelationKind::Root,
            cordis_agent_permission: None,
            session_kind: agena_domain::SessionKind::default(),
            conversation: None,
            workspace_root: workspace_root.into(),
            permission_workspace_root: None,
            global: false,
            session_id: None,
            imported_shells: None,
            claude_instruction_settings: None,
            claude_skill_config_directory: None,
            principal,
            sandbox_enabled: true,
            configured_sandbox_enabled: true,
            configured_resource_guard: true,
            sandbox_persisted_rules: Arc::new(Vec::new()),
            allowed_tool_names: None,
            model_id: None,
            cloud_tool_adapter_gate: None,
            media_input_binder: None,
            plugin_scope: None,
            definition_catalog: None,
            monitor_registry: crate::default_monitor_registry(),
            plugins,
            scheduler,
            lsp_registry,
            mcp_manager: None,
            cancellation_token: None,
            permission_inspector: None,
            channel_authority: None,
            channel_verifier: None,
        }
    }

    /// Called from blocking discovery workers before descending or opening a
    /// concrete child; directory preflight does not override child rules.
    pub fn with_read_path_authorizer(
        mut self,
        check: Arc<super::super::ReadPathAuthorizer>,
    ) -> Self {
        self.read_path_authorizer = Some(check);
        self
    }

    /// Recheck resolved effects on a blocking worker immediately before use.
    /// A path retargeted since preflight must pass this call's authority again.
    pub fn with_path_effect_authorizer(
        mut self,
        check: Arc<super::super::PathEffectAuthorizer>,
    ) -> Self {
        self.path_effect_authorizer = Some(check);
        self
    }

    /// The caller already owns a tool hook. Nested verification tools still
    /// validate and execute normally, without dispatching another tool hook.
    pub fn without_tool_after_hooks(mut self) -> Self {
        self.dispatch_tool_after = false;
        self
    }

    pub fn with_claude_skill_config_directory(mut self, directory: Arc<str>) -> Self {
        self.claude_skill_config_directory = Some(directory);
        self
    }

    pub fn scheduler(&self) -> Option<&Arc<agena_scheduler::Scheduler>> {
        self.scheduler.as_ref()
    }

    /// Select isolation for this trusted invocation without changing other
    /// executors or the process-wide default. Permission checks still apply.
    pub fn with_sandbox_enabled(mut self, enabled: bool) -> Self {
        self.sandbox_enabled = enabled;
        self
    }

    pub fn sandbox_enabled(&self) -> bool {
        self.sandbox_enabled && self.configured_sandbox_enabled && agena_process::sandbox::enabled()
    }

    /// Configuration is independent of the trusted invocation override used
    /// by inbound MCP requests. A settings refresh cannot undo that override.
    pub fn with_execution_settings(mut self, sandbox_enabled: bool, resource_guard: bool) -> Self {
        self.configured_sandbox_enabled = sandbox_enabled;
        self.configured_resource_guard = resource_guard;
        self
    }

    /// Resource declarations and command hints share one preflight guard. It
    /// applies only when this invocation actually runs without native isolation.
    pub fn resource_guard_enabled(&self) -> bool {
        !self.sandbox_enabled() && self.configured_resource_guard
    }

    pub fn lsp_registry(&self) -> Option<&Arc<agena_lsp::LspRegistry>> {
        self.lsp_registry.as_ref()
    }

    pub fn is_global(&self) -> bool {
        self.global
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn permission_workspace_root(&self) -> &Path {
        self.permission_workspace_root.as_deref().unwrap_or(&self.workspace_root)
    }

    fn scope_session_principal<C: crate::ToolSessionContext + ?Sized>(
        &self,
        session_context: &C,
    ) -> Self {
        let mut scoped = self.clone();
        // Persisted decisions belong to an invocation's owning session and
        // must never be inherited when selecting another session scope.
        scoped.sandbox_persisted_rules = Arc::new(Vec::new());
        scoped.read_path_authorizer = None;
        scoped.path_effect_authorizer = None;
        scoped.claude_skill_config_directory = None;
        scoped.session_relation_kind = session_context.relation_kind();
        scoped.cordis_agent_permission = None;
        scoped.session_kind = session_context.session_kind();
        scoped.conversation = session_context.conversation().cloned();
        scoped.plugin_scope = session_context
            .session_id()
            .map(agena_plugin_host::PluginScopeKey::session);
        scoped.global = session_context.is_global();
        scoped.session_id = session_context.session_id();
        if scoped.global {
            scoped.workspace_root = PathBuf::new();
            scoped.permission_workspace_root = None;
        } else if let Some(root) = session_context.effective_workspace_root() {
            if let Some(cwd) = session_context.working_directory() {
                scoped.permission_workspace_root = Some(root.to_path_buf());
                scoped.workspace_root = cwd.to_path_buf();
            } else {
                scoped.workspace_root = root.to_path_buf();
                scoped.permission_workspace_root = None;
            }
        }
        scoped.channel_authority = session_context.channel_authority().cloned();
        scoped.channel_verifier = session_context.channel_verifier();
        if scoped
            .channel_authority
            .as_ref()
            .is_some_and(|authority| authority.permission_complete)
        {
            // A complete profile supplies its own exact rules. The source
            // session's restrictions are applied below as separate ceilings.
            scoped.principal.tool_policy =
                crate::permission::ToolPermissionPolicy::new(agena_domain::PermissionMode::Deny);
        }
        if !session_context.effective_permission().is_empty() {
            scoped.principal = scoped
                .principal
                .clone()
                .apply_permission_config_or_self(session_context.effective_permission());
        }
        scoped
            .principal
            .permission_policy
            .set_additional_working_directories(if scoped.global {
                &[]
            } else {
                session_context.additional_working_directories()
            });
        if !session_context.permission_ceiling().is_empty() {
            scoped.principal = scoped
                .principal
                .clone()
                .apply_permission_ceiling_or_self(session_context.permission_ceiling());
        }
        for ceiling in session_context.permission_ceiling_layers() {
            scoped.principal = scoped
                .principal
                .clone()
                .apply_permission_ceiling_or_self(ceiling);
        }
        if let Some(authority) = &scoped.channel_authority
            && !authority.source_admin
        {
            scoped.principal = scoped
                .principal
                .clone()
                .apply_permission_ceiling_or_self(&authority.permission_fence());
        }
        scoped.definition_catalog = None;
        scoped
    }

    /// Scope a concrete resource check to the live principal without loading
    /// tool definitions. This executor has no tools available for invocation.
    pub fn for_session_resource_context<C: crate::ToolSessionContext + ?Sized>(
        &self,
        session_context: &C,
    ) -> Self {
        let mut scoped = self.scope_session_principal(session_context);
        scoped.allowed_tool_names = Some(Default::default());
        scoped.definition_catalog = Some(Arc::new(Vec::new()));
        if let Some(model_id) = session_context.selected_model() {
            scoped.model_id = Some(model_id.to_owned());
        }
        scoped
    }

    /// Build a session-scoped executor and await definition hooks on the owning runtime.
    pub async fn for_session_context_async<C: crate::ToolSessionContext + ?Sized>(
        &self,
        session_context: &C,
    ) -> Self {
        let scoped = self.scope_session_principal(session_context);
        let definition_catalog = scoped
            .registered_tools_with_definition_overrides_async()
            .await;
        scoped.with_session_tool_catalog(session_context, definition_catalog)
    }

    /// Check one declared tool's permissions under the session principal
    /// without running definition hooks.
    pub fn for_session_tool_permission<C: crate::ToolSessionContext + ?Sized>(
        &self,
        session_context: &C,
        invocation: &ToolInvocation,
    ) -> Self {
        let scoped = self.scope_session_principal(session_context);
        let catalog = scoped
            .invocation_definition(invocation)
            .into_iter()
            .collect();
        scoped.with_session_tool_catalog(session_context, catalog)
    }

    fn with_session_tool_catalog<C: crate::ToolSessionContext + ?Sized>(
        mut self,
        session_context: &C,
        definition_catalog: Vec<RegisteredTool>,
    ) -> Self {
        let denied = session_context.capability_denied_tool_names();
        let allowlist = session_context.profile_tool_allowlist();
        if !denied.is_empty() || allowlist.is_some() {
            let allowed_tools = definition_catalog
                .iter()
                .filter_map(|entry| {
                    let name = entry.canonical_name();
                    (allowlist.is_none_or(|tools| tools.contains(&name))
                        && !denied.iter().any(|name| {
                            crate::tool::registered_tool_matches_name(entry, name.as_str())
                        }))
                    .then_some(name)
                })
                .collect::<std::collections::HashSet<_>>();
            match self.allowed_tool_names.as_mut() {
                Some(existing) => existing.retain(|name| allowed_tools.contains(name)),
                None => self.allowed_tool_names = Some(allowed_tools),
            }
        }
        if let Some(model_id) = session_context.selected_model() {
            self.model_id = Some(model_id.to_owned());
        }
        self.definition_catalog = Some(Arc::new(definition_catalog));
        self
    }

    /// Attach the execution-wide cancellation signal to every tool reached
    /// through this scoped executor, including execution tools reached through
    /// `tools_call`. Cloning an executor preserves the signal.
    pub fn with_cancellation_token(
        mut self,
        cancellation_token: Option<tokio_util::sync::CancellationToken>,
    ) -> Self {
        self.cancellation_token = cancellation_token;
        self
    }

    pub(super) async fn verify_channel_access(&self) -> Result<(), ToolError> {
        if let Some(authority) = &self.channel_authority {
            self.channel_verifier
                .as_ref()
                .ok_or_else(|| {
                    ToolError::invalid_input("channel authorization is unavailable; access denied")
                })?
                .authorize(authority)
                .await
                .map_err(ToolError::invalid_input)?;
        }
        Ok(())
    }

    pub fn with_permission_inspector(
        mut self,
        inspector: Option<Arc<dyn crate::tool::ExecutionPermissionInspector>>,
    ) -> Self {
        self.permission_inspector = inspector;
        self
    }

    /// Install an explicit background-process registry. The default registry
    /// is created lazily from the current tokio handle; runtimes that want to
    /// observe shell processes (for example the background-activity service)
    /// pass a registry built with a [`crate::MonitorListener`].
    pub fn with_monitor_registry(mut self, registry: Arc<dyn crate::MonitorService>) -> Self {
        self.monitor_registry = Some(registry);
        self
    }

    pub(crate) fn cancellation_token(&self) -> Option<&tokio_util::sync::CancellationToken> {
        self.cancellation_token.as_ref()
    }

    pub(crate) fn ensure_not_cancelled(&self) -> Result<(), ToolError> {
        if self
            .cancellation_token
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
        {
            return Err(ToolError::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn plugin_error_or_cancelled(
        &self,
        error: agena_plugin_host::sdk::PluginError,
    ) -> ToolError {
        if self
            .cancellation_token
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
        {
            ToolError::Cancelled
        } else {
            match error.kind {
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied => {
                    decode_plugin_diagnostic_data(
                        &error,
                        &["/denial", "/details/denial"],
                        "policy denial",
                    )
                    .map(|denial| ToolError::PolicyDenied(Box::new(denial)))
                    .unwrap_or_else(|| ToolError::from_plugin_error(error))
                }
                agena_plugin_host::sdk::PluginErrorKind::UserDeclined => {
                    decode_plugin_diagnostic_data(
                        &error,
                        &["/decline", "/details/decline"],
                        "user decline",
                    )
                    .map(|decline| ToolError::UserDeclined(Box::new(decline)))
                    .unwrap_or_else(|| ToolError::from_plugin_error(error))
                }
                agena_plugin_host::sdk::PluginErrorKind::CapabilityUnavailable => {
                    decode_plugin_diagnostic_data(
                        &error,
                        &["/unavailable"],
                        "capability unavailability",
                    )
                    .map(|unavailable| ToolError::CapabilityUnavailable(Box::new(unavailable)))
                    .unwrap_or_else(|| ToolError::from_plugin_error(error))
                }
                agena_plugin_host::sdk::PluginErrorKind::ToolUnavailable => {
                    decode_plugin_diagnostic_data(&error, &["/unavailable"], "tool unavailability")
                        .map(|unavailable| ToolError::ToolUnavailable(Box::new(unavailable)))
                        .unwrap_or_else(|| ToolError::from_plugin_error(error))
                }
                _ => ToolError::from_plugin_error(error),
            }
        }
    }

    pub fn principal(&self) -> &ExecutionPrincipal {
        &self.principal
    }

    /// Whether the compiled static policy already approves a whole path class
    /// outright.
    ///
    /// This is what the automatic-approval prompt needs: two of its bullets
    /// promise the model that writes into the system temporary directory or the
    /// managed project-state directory need no thought, and that promise is
    /// only true while the policy really does approve that class. The classes
    /// are ordinary `path.rules` entries now, so the question "is this class a
    /// free pass?" is answered by asking the policy itself - the same policy
    /// the executor enforces - rather than by re-reading the config, which is
    /// what keeps the prompt from drifting out of step with what actually
    /// happens.
    pub fn path_class_prompt_flags(&self) -> agena_domain::PathClassPromptFlags {
        let policy = &self.principal.permission_policy;
        let workspace_root = self.permission_workspace_root();
        let allowed = |target: &Path| {
            matches!(
                policy.check_access(agena_domain::AccessKind::Write, workspace_root, target),
                PermissionDecision::Allow
            )
        };
        agena_domain::PathClassPromptFlags {
            temp_paths_allowed: allowed(&std::env::temp_dir()),
            internal_paths_allowed: !self.is_global()
                && allowed(&crate::project_state_dir(workspace_root)),
        }
    }

    /// Compile `config`'s permission policy into this executor's principal.
    ///
    /// This mirrors the permission compilation that
    /// `for_session_context_async` performs for a session's effective config,
    /// and exists so a test can install defaults the same way production does.
    pub fn with_permission_config(mut self, config: &agena_domain::PermissionConfig) -> Self {
        self.principal = self
            .principal
            .clone()
            .apply_permission_config_or_self(config);
        self
    }

    pub fn monitor_registry(&self) -> Option<&Arc<dyn MonitorService>> {
        self.monitor_registry.as_ref()
    }

    pub fn plugin_manager(&self) -> &Arc<PluginHost> {
        &self.plugins
    }

    pub fn plugin_is_enabled(&self, plugin: &agena_plugin_host::sdk::PluginKey) -> bool {
        self.principal.plugin_is_enabled(plugin)
    }

    pub async fn agent_plugin_provided_skills(&self) -> Vec<agena_plugin_host::AgentPluginSkill> {
        if self.is_global() {
            return Vec::new();
        }
        self.plugins
            .agent_plugin_provided_skills(
                self.workspace_root(),
                self.session_id,
                |key| self.plugin_is_enabled(key),
            )
            .await
    }

    pub fn builtin_tool_set(&self) -> BuiltinToolSet {
        BuiltinToolSet::for_model(self.model_id.as_deref())
    }

    pub(crate) fn registered_tools_with_definition_overrides(&self) -> Vec<RegisteredTool> {
        if let Some(catalog) = self.definition_catalog.as_ref() {
            return self.with_resource_mode_help(catalog.as_ref().clone());
        }
        let mut tools = self
            .plugins
            .registered_tools_for_scope(self.plugin_scope.as_ref())
            .into_iter()
            .collect::<Vec<_>>();

        tools.sort_by(|left, right| {
            left.canonical_name()
                .cmp(&right.canonical_name())
                .then_with(|| left.summary_text().cmp(&right.summary_text()))
        });

        // Async session construction populates `definition_catalog` after
        // running `tool.definition` hooks. A bare executor has no async
        // context and therefore exposes the immutable manifest snapshot here;
        // it must never enter a runtime through a synchronous hook bridge.
        self.with_resource_mode_help(tools)
    }

    /// Build the definition-patched catalog without crossing the sync/async
    /// boundary. This is the canonical catalog path for Tokio request code.
    pub(crate) async fn registered_tools_with_definition_overrides_async(
        &self,
    ) -> Vec<RegisteredTool> {
        if let Some(catalog) = self.definition_catalog.as_ref() {
            return self.with_resource_mode_help(catalog.as_ref().clone());
        }
        let mut tools = self.registered_tools_with_definition_overrides();

        if self.global && self.session_id.is_none() {
            return tools;
        }
        if !self.plugins.is_empty() {
            let inputs = tools
                .iter()
                .map(|entry| PluginToolDefinitionInput {
                    tool: entry.tool_key().clone(),
                    summary: tool_summary(entry),
                    help: entry.definition().docs.help.clone(),
                    input_schema: entry.input_schema(),
                    hidden: false,
                })
                .collect::<Vec<_>>();
            let workspace_root = (!self.global && self.session_id.is_some())
                .then(|| self.workspace_root.to_string_lossy().into_owned());
            let patched = self
                .plugins
                .dispatch_tool_definitions_for_enabled(
                    inputs,
                    self.session_id,
                    workspace_root,
                    |plugin| self.plugin_is_enabled(plugin),
                )
                .await;
            tools = apply_definition_overrides(tools, patched);
        }

        self.with_resource_mode_help(tools)
    }

    pub(crate) fn available_registered_tools(&self) -> Vec<RegisteredTool> {
        self.filter_tool_catalog(self.registered_tools_with_definition_overrides())
    }

    pub(crate) async fn available_registered_tools_async(&self) -> Vec<RegisteredTool> {
        self.filter_tool_catalog(
            self.registered_tools_with_definition_overrides_async()
                .await,
        )
    }

    fn filter_tool_catalog(&self, tools: Vec<RegisteredTool>) -> Vec<RegisteredTool> {
        let tool_set = self.builtin_tool_set();
        let uses_profile = self
            .channel_authority
            .as_ref()
            .is_some_and(|authority| authority.uses_profile_tool_permissions());
        tools
            .into_iter()
            .filter(|entry| {
                tool_set.is_tool_enabled(entry)
                    && self.tool_is_within_capability(entry)
                    && (!uses_profile || self.tool_is_discoverable_under_permission(entry))
            })
            .collect()
    }

    /// Whether this tool may be offered to the executor's conversation kind.
    ///
    /// Applicability is the declaration's own statement about which
    /// conversations it serves. This is checked before permission rules.
    pub(crate) fn tool_applies_to_session(&self, entry: &RegisteredTool) -> bool {
        entry.definition().applies_to.contains(self.session_kind)
    }

    /// Only a scoped Cordis coordination callback may check a native agent
    /// tool's policy without the native entry point's child restriction.
    pub fn for_cordis_agent_permission(mut self, operation: &'static str) -> Self {
        debug_assert!(matches!(operation, "spawn" | "cancel"));
        self.cordis_agent_permission = Some(operation);
        self
    }

    pub(crate) fn tool_is_within_capability(&self, entry: &RegisteredTool) -> bool {
        if !self.tool_applies_to_session(entry) || !self.plugin_is_enabled(entry.plugin_key()) {
            return false;
        }
        if self.channel_authority.as_ref().is_some_and(|authority| {
            !authority.allows_tool(
                &entry.canonical_name(),
                chrono::Utc::now().timestamp_millis(),
            )
        }) {
            return false;
        }

        // Derive role restrictions from live session identity so existing agents
        // are covered without copying parent-only restrictions into user forks.
        // Interactive terminals and browsers remain eligible.
        let identity = (entry.namespace(), entry.plugin_name(), entry.tool_name());
        if self.session_relation_kind.is_subagent()
            && (matches!(
                identity,
                ("agena", "interaction", "ask" | "notify")
                    | ("agena", "plan", "set" | "review" | "phase" | "clear")
                    | ("agena", "bot", "profile")
                    | (
                        "agena",
                        "team",
                        "create"
                            | "spawn"
                            | "assign"
                            | "shutdown"
                            | "worktree_diff"
                            | "worktree_integrate"
                            | "worktree_discard"
                    )
            ) || matches!(identity, ("agena", "agent", "spawn" | "followup" | "cancel"))
                && self.cordis_agent_permission != Some(entry.tool_name()))
        {
            return false;
        }
        (!self
            .conversation
            .as_ref()
            .is_some_and(|context| context.is_read_only())
            || agena_plugin_host::sdk::ToolTag::is_read_only(&entry.effective_tags()))
            && self
                .allowed_tool_names
                .as_ref()
                .is_none_or(|allowed| allowed.contains(entry.canonical_name().as_str()))
    }

    pub fn conversation_instruction(&self) -> Option<String> {
        self.conversation
            .as_ref()
            .map(|context| context.instruction())
    }

    pub fn session_relation_kind(&self) -> agena_domain::SessionRelationKind {
        self.session_relation_kind
    }

    pub async fn detailed_tools_async(&self) -> Vec<RegisteredTool> {
        self.available_registered_tools_async().await
    }

    /// Return the session's execution-tool catalog. Protocol functions are
    /// owned by a separate runtime registry and cannot appear here.
    pub async fn detailed_execution_tools_async(&self) -> Vec<crate::tool::ExecutionTool> {
        self.detailed_tools_async()
            .await
            .into_iter()
            .map(crate::tool::ExecutionTool::from_registered_tool)
            .collect()
    }

    pub fn available_execution_tools(&self) -> Vec<crate::tool::ExecutionTool> {
        self.available_registered_tools()
            .into_iter()
            .map(crate::tool::ExecutionTool::from_registered_tool)
            .collect()
    }

    pub async fn available_execution_tools_async(&self) -> Vec<crate::tool::ExecutionTool> {
        self.available_registered_tools_async()
            .await
            .into_iter()
            .map(crate::tool::ExecutionTool::from_registered_tool)
            .collect()
    }

    pub(crate) fn suggested_tool_names(&self, requested: &str) -> Vec<String> {
        let tools = self
            .available_registered_tools()
            .into_iter()
            .map(crate::tool::ExecutionTool::from_registered_tool)
            .collect::<Vec<_>>();
        let mut candidates = crate::tool::execution_tool_names(&tools);
        candidates.sort();
        candidates.dedup();
        suggest_tool_names(requested, candidates, 1)
    }

    pub(crate) fn unknown_tool_error(&self, requested: &str) -> ToolError {
        let suggestions = self.suggested_tool_names(requested);
        if suggestions.is_empty() {
            ToolError::ToolUnavailable(Box::new(agena_domain::ToolUnavailableResult {
                tool_name: requested.to_string(),
                reason: format!("tool '{requested}' is not registered"),
                suggestions,
                source: "tool_registry".to_string(),
                retryable: false,
            }))
        } else {
            unknown_tool_hint(requested, suggestions)
        }
    }
}

use super::{
    Arc, BuiltinToolSet, ExecutionPrincipal, MonitorService, Path, PathBuf, PermissionDecision,
    PluginHost, PluginToolDefinitionInput, RegisteredTool, ToolError, ToolExecutor, ToolInvocation,
    suggest_tool_names, tool_summary, unknown_tool_hint,
};
use agena_plugin_host::PluginError;

fn decode_plugin_diagnostic_data<T: serde::de::DeserializeOwned>(
    error: &PluginError,
    pointers: &[&str],
    label: &'static str,
) -> Option<T> {
    let data = error.diagnostic.data.as_ref()?;
    let value = pointers.iter().find_map(|pointer| data.pointer(pointer))?;
    match serde_json::from_value(value.clone()) {
        Ok(value) => Some(value),
        Err(decode_error) => {
            tracing::error!(
                diagnostic_kind = label,
                plugin_diagnostic = %error.diagnostic.message,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    format!("decode plugin {label} diagnostic data"),
                    &decode_error,
                ),
                "plugin diagnostic data was malformed; preserving the original plugin failure"
            );
            None
        }
    }
}

fn apply_definition_overrides(
    tools: Vec<RegisteredTool>,
    patched: Vec<Result<PluginToolDefinitionInput, PluginError>>,
) -> Vec<RegisteredTool> {
    const MAX_INDIVIDUAL_WARNINGS: usize = 3;
    let mut failure_count = 0usize;
    let tools = tools
        .into_iter()
        .zip(patched)
        .filter_map(|(entry, patched)| match patched {
            Ok(patched) => {
                if patched.hidden {
                    return None;
                }
                let mut definition = entry.definition().clone();
                definition.docs.summary = Some(patched.summary);
                definition.docs.help = patched.help;
                definition.contract.input_schema = patched.input_schema;
                match entry.with_definition(definition) {
                    Ok(patched) => Some(patched),
                    Err(error) => {
                        tracing::warn!(tool = %entry.canonical_name(), %error, "invalid tool.definition contract; keeping original");
                        Some(entry)
                    }
                }
            }
            Err(err) => {
                failure_count += 1;
                if failure_count <= MAX_INDIVIDUAL_WARNINGS {
                    tracing::warn!(
                        target: "agena_plugin_host::tool_definition",
                        tool = %entry.canonical_name(),
                        "tool.definition hook failed (keeping original): {err}"
                    );
                }
                Some(entry)
            }
        })
        .collect();
    if failure_count > MAX_INDIVIDUAL_WARNINGS {
        tracing::warn!(
            target: "agena_plugin_host::tool_definition",
            failures = failure_count,
            suppressed = failure_count - MAX_INDIVIDUAL_WARNINGS,
            "additional tool.definition failures suppressed; original definitions were kept"
        );
    }
    tools
}
