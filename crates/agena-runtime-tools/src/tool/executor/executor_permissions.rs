impl ToolExecutor {
    pub(crate) fn invocation_definition(
        &self,
        invocation: &ToolInvocation,
    ) -> Option<RegisteredTool> {
        self.plugin_invocation_definition(&PluginInvocation::from_tool_invocation(invocation))
    }

    pub(crate) fn plugin_invocation_definition(
        &self,
        invocation: &PluginInvocation,
    ) -> Option<RegisteredTool> {
        // Resolve identity against the complete registry, not the capability-
        // filtered catalog. The caller must be able to distinguish a tool that
        // does not exist (`ToolUnavailable`) from a registered tool excluded by
        // the current execution context (`CapabilityUnavailable`).
        unique_registered_tool_match(
            self.registered_tools_with_definition_overrides(),
            invocation.tool_name.as_str(),
        )
    }

    pub(crate) fn invocation_streaming_mode(
        &self,
        invocation: &ToolInvocation,
    ) -> Option<SdkToolStreamingMode> {
        self.invocation_definition(invocation)
            .map(|entry| entry.definition().runtime.streaming)
    }

    /// Declared plugin streams need the streaming entry point even when the
    /// model returns them in a batch with buffered tools.
    pub fn invocation_requires_streaming(&self, invocation: &ToolInvocation) -> bool {
        matches!(
            self.invocation_streaming_mode(invocation),
            Some(SdkToolStreamingMode::Streaming)
        )
    }

    pub(super) fn require_plugin_enabled(&self, tool: &RegisteredTool) -> Result<(), ToolError> {
        let plugin = tool.plugin_key();
        if self.plugin_is_enabled(plugin) {
            return Ok(());
        }
        Err(ToolError::CapabilityUnavailable(Box::new(
            agena_domain::CapabilityUnavailableResult {
                capability: "plugin_access".into(),
                tool_name: Some(tool.canonical_name()),
                reason: format!(
                    "plugin '{plugin}' is disabled by the current permission configuration"
                ),
                source: agena_domain::CapabilitySourceKind::RuntimeConfiguration,
                retryable: false,
            },
        )))
    }

    pub(crate) fn authorize_invocation(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<(String, PermissionDecision), ToolError> {
        let tool_name = invocation_name(invocation);
        let definition = self
            .invocation_definition(invocation)
            .ok_or_else(|| self.unknown_tool_error(tool_name.as_str()))?;
        self.require_plugin_enabled(&definition)?;
        if !self.tool_applies_to_session(&definition) {
            return Err(ToolError::CapabilityUnavailable(Box::new(
                agena_domain::CapabilityUnavailableResult {
                    capability: "tool_execution".to_string(),
                    tool_name: Some(tool_name.clone()),
                    reason: format!(
                        "tool '{tool_name}' is not available in a {} session",
                        self.session_kind.as_str()
                    ),
                    source: agena_domain::CapabilitySourceKind::AgentProfile,
                    retryable: false,
                },
            )));
        }
        if !self.tool_is_within_capability(&definition) {
            return Err(ToolError::CapabilityUnavailable(Box::new(
                agena_domain::CapabilityUnavailableResult {
                    capability: "tool_execution".to_string(),
                    tool_name: Some(tool_name.clone()),
                    reason: format!(
                        "tool '{tool_name}' is outside the current session tool capability set"
                    ),
                    source: agena_domain::CapabilitySourceKind::AgentProfile,
                    retryable: false,
                },
            )));
        }
        if let Some(authority) = &self.channel_authority
            && definition.canonical_name() == "agena.mcp.tools.call"
        {
            let input = serde_json::Value::from(invocation.input.clone());
            let server = input
                .get("server")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let remote_tool = input
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if !authority.allows_mcp_tool(
                server,
                remote_tool,
                chrono::Utc::now().timestamp_millis(),
            ) {
                return Err(ToolError::CapabilityUnavailable(Box::new(agena_domain::CapabilityUnavailableResult {
                    capability:"channel_mcp_tool".into(),tool_name:Some(tool_name.clone()),
                    reason:"MCP server/tool pair is outside this channel member's explicit allowlist".into(),
                    source:agena_domain::CapabilitySourceKind::AgentProfile,retryable:false,
                })));
            }
        }
        let command = shell_command_from_invocation(invocation);
        let names = self.tool_permission_names(&definition);
        let tool_name = if definition.claude_mod_tool_name().is_some() {
            definition.canonical_name()
        } else {
            tool_name
        };
        Ok((
            tool_name,
            self.principal.authorize_tool_names(
                &names.iter().map(String::as_str).collect::<Vec<_>>(),
                command.as_deref(),
                &definition.effective_tags(),
            ),
        ))
    }

    pub(super) fn tool_is_discoverable_under_permission(&self, entry: &RegisteredTool) -> bool {
        let names = self.tool_permission_names(entry);
        self.principal.tool_is_discoverable(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
            &entry.effective_tags(),
        )
    }

    fn tool_permission_names(&self, entry: &RegisteredTool) -> Vec<String> {
        let canonical = entry.canonical_name();
        let compact = crate::tool::compact_tool_call_name(&canonical);
        let mut names = vec![canonical];
        if compact != names[0] {
            names.push(compact);
        }
        let short = entry.tool_name();
        let unambiguous = |tools: &[RegisteredTool]| {
            tools
                .iter()
                .filter(|tool| tool.tool_name() == short)
                .take(2)
                .count()
                == 1
        };
        if !names.iter().any(|name| name == short)
            && self.definition_catalog.as_deref().map_or_else(
                || unambiguous(&self.registered_tools_with_definition_overrides()),
                |catalog| unambiguous(catalog),
            )
        {
            names.push(short.to_owned());
        }
        names
    }

    /// Record the path and network effects of the host's *own* builtin tools.
    ///
    /// This is not the deleted declaration surface coming back: nothing here is
    /// read from a plugin manifest. `ToolPayloadInput` is the host's own typed
    /// payload for the tools the executor itself dispatches (see
    /// `ToolPayloadInput::from_executor_backed_invocation`), so resolving its
    /// path arguments is the host reading its own arguments — which is exactly
    /// the ownership boundary the inversion kept. A tool with a real plugin
    /// handler has no payload and therefore contributes nothing here.
    pub(crate) fn collect_builtin_effect_checks(
        &self,
        checks: &mut Vec<ToolPermissionCheck>,
        resolution: &agena_plugin_host::registry::RegisteredTool,
        invocation: &ToolInvocation,
    ) -> Result<(), ToolError> {
        if let Some(plan) = crate::sandbox_worker::plan(self, resolution, invocation)? {
            for path in &plan.reads {
                self.push_path_checks(checks, AccessKind::Read, path);
            }
            for path in &plan.writes {
                self.push_path_checks(checks, AccessKind::Write, path);
            }
            return Ok(());
        }
        if resolution.namespace() == "agena"
            && resolution.plugin_name() == "fs"
            && resolution.tool_name() == "read_media"
        {
            let input = crate::part::ReadMediaInput::parse_input(serde_json::Value::from(
                invocation.input.clone(),
            ))
            .map_err(|error| self.plugin_error_or_cancelled(error))?;
            let folder = input.folder.as_deref();
            if self.is_global()
                && !std::path::Path::new(&input.path).is_absolute()
                && !has_folder(folder)
            {
                return Err(ToolError::invalid_input(
                    "global sessions require an explicit absolute path",
                ));
            }
            let target = self.resolve_target_path_in_folder(&input.path, folder);
            self.push_path_checks(checks, AccessKind::Read, target.as_path());
            return Ok(());
        }
        let Some(payload) =
            ToolPayloadInput::from_executor_backed_invocation(resolution, invocation)
        else {
            return Ok(());
        };
        let payload = payload.map_err(|error| ToolError::invalid_input_error(&error))?;
        if self.is_global() {
            // A relative path is acceptable in a global session only when the
            // call names an absolute base folder for it. Everything else keeps
            // requiring the caller to be explicit, because a Bot has no
            // project root that could give the path a meaning.
            let require_path =
                |path: Option<&str>, folder: Option<&str>| -> Result<(), ToolError> {
                    if path.is_some_and(|value| {
                        !value.trim().is_empty() && std::path::Path::new(value).is_absolute()
                    }) || has_folder(folder)
                    {
                        Ok(())
                    } else {
                        Err(ToolError::invalid_input(
                            "global sessions require an explicit absolute path",
                        ))
                    }
                };
            match &payload {
                ToolPayloadInput::Read(input) => {
                    require_path(Some(&input.file_path), input.folder.as_deref())?
                }
                ToolPayloadInput::Glob(input) => {
                    require_path(input.path.as_deref(), input.folder.as_deref())?
                }
                ToolPayloadInput::Grep(input) => {
                    require_path(input.path.as_deref(), input.folder.as_deref())?
                }
                ToolPayloadInput::ApplyPatch(input) => {
                    for path in crate::tool::apply_patch::planned_paths(&input.patch)? {
                        require_path(Some(&path), input.folder.as_deref())?;
                    }
                }
                ToolPayloadInput::LspStart(input) => {
                    require_path(Some(input.file_path.trim()), input.folder.as_deref())?;
                }
                ToolPayloadInput::LspDefinition(input) => require_path(
                    Some(&input.position.file_path),
                    input.position.folder.as_deref(),
                )?,
                ToolPayloadInput::LspReferences(input) => require_path(
                    Some(&input.position.file_path),
                    input.position.folder.as_deref(),
                )?,
                ToolPayloadInput::LspHover(input) => require_path(
                    Some(&input.position.file_path),
                    input.position.folder.as_deref(),
                )?,
                ToolPayloadInput::LspDiagnostics(input) => {
                    require_path(Some(&input.file_path), input.folder.as_deref())?
                }
                ToolPayloadInput::LspImplementation(input) => {
                    require_path(Some(input.file_path.trim()), input.folder.as_deref())?;
                }
                ToolPayloadInput::LspSymbols(input) => {
                    require_path(
                        Some(input.file.file_path.trim()),
                        input.file.folder.as_deref(),
                    )?;
                }
                ToolPayloadInput::LspDiagnosticsMany(input) => {
                    crate::tool::lsp::validate_diagnostic_paths(&input.file_paths)?;
                    for path in &input.file_paths {
                        require_path(Some(path.trim()), input.folder.as_deref())?;
                    }
                }
                ToolPayloadInput::Shell(input) => {
                    if let Some((_, command)) = input.launch_command() {
                        crate::tool::shell_tools::resolve_workdir_in_folder(
                            self,
                            command.workdir.as_deref(),
                            command.folder.as_deref(),
                        )?;
                    }
                }
                _ => {}
            }
        }
        match payload {
            ToolPayloadInput::Read(input) => {
                let folder = input.folder.as_deref();
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.file_path.as_str(),
                    folder,
                );
            }
            ToolPayloadInput::Glob(input) => {
                self.push_optional_read_path_check(
                    checks,
                    input.path.as_deref(),
                    input.folder.as_deref(),
                );
            }
            ToolPayloadInput::Grep(input) => {
                self.push_optional_read_path_check(
                    checks,
                    input.path.as_deref(),
                    input.folder.as_deref(),
                );
            }
            ToolPayloadInput::ApplyPatch(input) => {
                let folder = input.folder.as_deref();
                for path in crate::tool::apply_patch::planned_paths(input.patch.as_str())? {
                    self.push_folder_resolved_path_check(
                        checks,
                        AccessKind::Write,
                        path.as_str(),
                        folder,
                    );
                }
            }
            ToolPayloadInput::LspStart(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.file_path.trim(),
                    input.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspDefinition(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.position.file_path.trim(),
                    input.position.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspReferences(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.position.file_path.trim(),
                    input.position.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspHover(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.position.file_path.trim(),
                    input.position.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspDiagnostics(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.file_path.trim(),
                    input.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspImplementation(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.file_path.trim(),
                    input.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspSymbols(input) => {
                self.push_folder_resolved_path_check(
                    checks,
                    AccessKind::Read,
                    input.file.file_path.trim(),
                    input.file.folder.as_deref(),
                );
            }
            ToolPayloadInput::LspDiagnosticsMany(input) => {
                crate::tool::lsp::validate_diagnostic_paths(&input.file_paths)?;
                for path in &input.file_paths {
                    self.push_folder_resolved_path_check(
                        checks,
                        AccessKind::Read,
                        path.trim(),
                        input.folder.as_deref(),
                    );
                }
            }
            ToolPayloadInput::Shell(input) => {
                self.collect_shell_effect_checks(checks, &input)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn push_optional_read_path_check(
        &self,
        checks: &mut Vec<ToolPermissionCheck>,
        path: Option<&str>,
        folder: Option<&str>,
    ) {
        match path {
            Some(path) => {
                self.push_folder_resolved_path_check(checks, AccessKind::Read, path, folder)
            }
            None => {
                // No target: the folder itself is what the caller asked to
                // inspect, so a global session must still authorize it.
                if has_folder(folder) {
                    let base = self.resolve_folder_base(folder);
                    self.push_path_checks(checks, AccessKind::Read, base.as_path());
                }
            }
        }
    }

    fn push_folder_resolved_path_check(
        &self,
        checks: &mut Vec<ToolPermissionCheck>,
        access: AccessKind,
        raw_path: &str,
        folder: Option<&str>,
    ) {
        let target = self.resolve_target_path_in_folder(raw_path, folder);
        self.push_path_checks(checks, access, target.as_path());
    }

    fn collect_shell_effect_checks(
        &self,
        checks: &mut Vec<ToolPermissionCheck>,
        input: &crate::part::ShellToolInput,
    ) -> Result<(), ToolError> {
        // MXC receives the configured resource policy. Model declarations are
        // an optional fallback for commands running without native isolation.
        if !self.resource_guard_enabled() {
            return Ok(());
        }
        let (command, effects, network, workdir) =
            if let Some((_, command)) = input.launch_command() {
                (
                    command.command.as_str(),
                    command.filesystem_effects(),
                    command.network.as_slice(),
                    command.workdir.as_deref(),
                )
            } else {
                match input {
                    crate::part::ShellToolInput::Write { input } => (
                        input.chars.as_str(),
                        agena_domain::FilesystemEffects {
                            read: input.reads.clone(),
                            write: input.writes.clone(),
                        },
                        input.network.as_slice(),
                        None,
                    ),
                    _ => return Ok(()),
                }
            };
        // A launch command may also carry an explicit base folder, which is the
        // only way a Bot session names where its relative effects apply.
        let folder = input
            .launch_command()
            .and_then(|(_, command)| command.folder.as_deref());
        if !command.is_empty() {
            crate::tool::shell_tools::validate_declared_filesystem_effects(
                self, "shell", command, &effects,
            )?;
            self.push_declared_network_checks(checks, command, network)?;
        }
        let base = if input.launch_command().is_some() {
            let base = crate::tool::shell_tools::resolve_workdir_in_folder(self, workdir, folder)?;
            self.push_path_checks(checks, AccessKind::Read, &base);
            base
        } else {
            self.shell_effect_base_path_in_folder(workdir, folder)
        };
        if input.launch_command().is_none() {
            if self.is_global()
                && effects
                    .to_effects()
                    .iter()
                    .any(|effect| !std::path::Path::new(&effect.path).is_absolute())
            {
                return Err(ToolError::invalid_input(
                    "global shell input effects require absolute paths",
                ));
            }
        } else if self.is_global()
            && effects
                .to_effects()
                .iter()
                .any(|effect| !std::path::Path::new(&effect.path).is_absolute())
            && !has_folder(folder)
            && !workdir.is_some_and(|value| std::path::Path::new(value).is_absolute())
        {
            // A Bot launch with relative effects needs a base: the resolved
            // workdir already covered the absolute cases above.
            return Err(ToolError::invalid_input(
                "global shell effects require an absolute workdir or folder",
            ));
        }
        self.push_filesystem_effect_checks(checks, &effects, base.as_path());
        Ok(())
    }

    /// Optional resource checks for commands running without native isolation.
    fn push_declared_network_checks(
        &self,
        checks: &mut Vec<ToolPermissionCheck>,
        command: &str,
        targets: &[String],
    ) -> Result<(), ToolError> {
        if !self.resource_guard_enabled() {
            return Ok(());
        }
        if targets.is_empty()
            && let Some(reason) = agena_tool::shell_analysis::network_command_reason(command)
        {
            return Err(ToolError::invalid_input(format!(
                "shell network must declare at least one target because the command appears to use the network: {reason}"
            )));
        }
        for target in crate::shell_sandbox::declared_network_targets(targets)? {
            self.push_network_check(checks, target.as_str())?;
        }
        Ok(())
    }
}
use super::{
    AccessKind, PermissionDecision, RegisteredTool, SdkToolStreamingMode, ToolError, ToolExecutor,
    ToolInvocation, ToolPayloadInput, ToolPermissionCheck, invocation_name,
    shell_command_from_invocation, unique_registered_tool_match,
};
use agena_domain::PluginInvocation;

/// Whether a call named a usable base folder. A relative folder carries no
/// meaning for a session that has no root, so it never counts.
fn has_folder(folder: Option<&str>) -> bool {
    folder.is_some_and(|value| {
        let value = value.trim();
        !value.is_empty() && std::path::Path::new(value).is_absolute()
    })
}

#[cfg(test)]
mod sandbox_network_tests {
    use super::*;
    use crate::authorization::ExecutionPrincipal;
    use crate::permission::{PermissionPolicy, ToolPermissionPolicy};

    #[test]
    fn direct_resource_guard_rejects_denied_network_before_a_shell_launch() {
        let principal = ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .try_apply_permission_config(
            &serde_json::from_value(serde_json::json!({
                "network": {"default": "allow", "deny": [{
                    "to": "192.0.2.10", "protocol":"tcp", "ports":[443]
                }]}
            }))
            .unwrap(),
        )
        .unwrap();
        let executor = ToolExecutor::new(
            std::env::temp_dir().join("agena-network-effect-test"),
            principal,
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        )
        .with_sandbox_enabled(false);
        let mut checks = Vec::new();
        executor
            .push_declared_network_checks(
                &mut checks,
                "curl https://192.0.2.10",
                &["192.0.2.10:443".into()],
            )
            .unwrap();
        assert_eq!(checks.len(), 1);
        assert!(matches!(
            checks[0].decision,
            PermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn explicit_protocols_and_bare_hosts_do_not_add_http_ports() {
        let targets = crate::shell_sandbox::declared_network_targets(&[
            "udp://192.0.2.53:53".into(),
            "192.0.2.10".into(),
        ])
        .unwrap();
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().any(|target| target == "192.0.2.10"));
        assert!(
            !targets
                .iter()
                .any(|target| target.ends_with(":80") || target.ends_with(":443"))
        );
    }

    fn resource_guard_executor() -> ToolExecutor {
        ToolExecutor::new(
            std::env::temp_dir().join("agena-resource-guard"),
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        )
    }

    fn missing_declaration_errors(executor: &ToolExecutor) -> (bool, bool) {
        let filesystem = crate::tool::shell_tools::validate_declared_filesystem_effects(
            executor,
            "shell",
            "printf secret > output.txt",
            &Default::default(),
        );
        let mut checks = Vec::new();
        let network =
            executor.push_declared_network_checks(&mut checks, "curl https://192.0.2.1", &[]);
        assert!(checks.is_empty());
        (filesystem.is_err(), network.is_err())
    }

    #[test]
    fn resource_guard_gates_declarations_and_command_prompts_together() {
        let base = resource_guard_executor();
        for (sandbox, resource_guard) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let executor = base
                .clone()
                .with_execution_settings(sandbox, resource_guard);
            let active_sandbox = sandbox && agena_process::sandbox::enabled();
            assert_eq!(executor.sandbox_enabled(), active_sandbox);
            let guarded = !active_sandbox && resource_guard;
            assert_eq!(executor.resource_guard_enabled(), guarded);
            assert_eq!(missing_declaration_errors(&executor), (guarded, guarded));
        }
        for resource_guard in [false, true] {
            let trusted = base
                .clone()
                .with_sandbox_enabled(false)
                .with_execution_settings(true, resource_guard);
            assert!(!trusted.sandbox_enabled());
            assert_eq!(trusted.resource_guard_enabled(), resource_guard);
            assert_eq!(
                missing_declaration_errors(&trusted),
                (resource_guard, resource_guard)
            );
        }
    }

    #[tokio::test]
    async fn invocation_without_mxc_preserves_guard_in_blocking_preflight() {
        let base = resource_guard_executor();
        agena_process::sandbox::scope_enabled(false, async {
            for resource_guard in [false, true] {
                let executor = base.clone().with_execution_settings(true, resource_guard);
                let (sandbox, missing) = executor
                    .run_permission_preflight(|executor| {
                        Ok((
                            executor.sandbox_enabled(),
                            missing_declaration_errors(&executor),
                        ))
                    })
                    .await
                    .unwrap();
                assert!(!sandbox);
                assert_eq!(missing, (resource_guard, resource_guard));
            }
        })
        .await;
    }

    #[test]
    fn disabling_resource_guard_preserves_actual_resource_and_tool_authorization() {
        let executor = resource_guard_executor()
            .with_execution_settings(false, false)
            .with_permission_config(
                &serde_json::from_value(serde_json::json!({
                    "path": {"workspace": "deny", "external": "deny"},
                    "network": {"default": "deny"},
                    "tools": {"default": "deny"}
                }))
                .unwrap(),
            );
        assert_eq!(missing_declaration_errors(&executor), (false, false));
        let target = executor.workspace_root().join("private.txt");
        assert!(matches!(
            executor
                .path_permission_check(AccessKind::Read, &target.to_string_lossy())
                .decision,
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            executor
                .network_permission_check("192.0.2.1:443")
                .unwrap()
                .decision,
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            executor
                .principal
                .authorize_tool("agena.shell.exec", Some("printf ok"), &[]),
            PermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn guard_changes_invalidate_direct_terminal_authority() {
        let base = resource_guard_executor();
        let direct = base.clone().with_execution_settings(false, false);
        let guarded = base.clone().with_execution_settings(false, true);
        assert_ne!(
            direct.execution_policy_identity().unwrap(),
            guarded.execution_policy_identity().unwrap()
        );
        if base.sandbox_enabled() {
            assert_eq!(
                base.clone()
                    .with_execution_settings(true, false)
                    .execution_policy_identity()
                    .unwrap(),
                base.with_execution_settings(true, true)
                    .execution_policy_identity()
                    .unwrap()
            );
        }
    }

    #[test]
    fn wildcard_network_scope_must_be_explicit_and_exclusive() {
        assert_eq!(
            crate::shell_sandbox::declared_network_targets(&["*".into()]).unwrap(),
            ["*"]
        );
        assert!(
            crate::shell_sandbox::declared_network_targets(&["*".into(), "192.0.2.1".into()])
                .is_err()
        );
        assert!(
            crate::shell_sandbox::declared_network_targets(&["*.example.test".into()]).is_err()
        );
    }
}

#[cfg(test)]
mod native_offline_network_tests {
    use super::*;
    use crate::authorization::ExecutionPrincipal;
    use crate::permission::{PermissionPolicy, ToolPermissionPolicy};

    #[test]
    fn offline_network_rejection_happens_before_hostname_resolution() {
        let principal = ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .try_apply_permission_config(
            &serde_json::from_value(serde_json::json!({
                "network": {"default":"deny"}
            }))
            .unwrap(),
        )
        .unwrap();
        let executor = ToolExecutor::new(
            std::env::temp_dir().join("agena-offline-network-test"),
            principal,
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        );
        // A lookup would fail this nonexistent host with a resolver error;
        // static denial must instead produce an ordinary denied permission check.
        let check = executor
            .network_permission_check("https://must-not-resolve.invalid/")
            .unwrap();
        assert!(matches!(check.decision, PermissionDecision::Deny { .. }));
    }
}

#[cfg(test)]
mod snapshot_contract_tests {
    use super::*;
    use crate::authorization::ExecutionPrincipal;
    use crate::permission::{PermissionPolicy, ToolPermissionPolicy};
    use agena_plugin_host::sdk::{PluginKey, ToolContract, ToolDefinition, ToolTag};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn frozen_definition_drives_resolution_after_live_registry_replacement() {
        let plugin: PluginKey = "test.snapshot".parse().unwrap();
        let original = RegisteredTool::new(
            plugin.clone(),
            ToolDefinition {
                name: "run".into(),
                contract: ToolContract {
                    input_schema: json!({"type":"object","required":["original"]}),
                    ..Default::default()
                },
                docs: Default::default(),
                runtime: Default::default(),
                tags: vec![ToolTag::ReadOnly],
                applies_to: Default::default(),
            },
        )
        .unwrap();
        let host = agena_plugin_host::PluginHost::new_empty();
        let handle = host.host_handle();
        let owner = handle.begin_plugin_instance(plugin);
        let registry = handle.scoped_tool_registry();
        let _registration = registry
            .register(
                &owner,
                None,
                original.tool_key().clone(),
                original.clone(),
                "original contract",
            )
            .unwrap();
        let mut executor = ToolExecutor::new(
            std::env::temp_dir(),
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            host.clone(),
            None,
            None,
        );
        executor.definition_catalog = Some(Arc::new(vec![original.clone()]));

        let mut replacement = original.definition().clone();
        replacement.contract.input_schema = json!({"type":"object","required":["replacement"]});
        replacement.tags = vec![ToolTag::Mutate];
        let replacement = original.with_definition(replacement).unwrap();
        let (_replacement_registration, _) = registry
            .replace_owned(
                &owner,
                None,
                original.tool_key().clone(),
                replacement.clone(),
                "tool",
                "replacement contract",
            )
            .unwrap();
        assert_eq!(
            host.lookup_tool(&original.canonical_name()),
            Some(replacement)
        );

        let invocation = ToolInvocation::new(original.canonical_name(), Default::default());
        let advertised = executor.invocation_definition(&invocation).unwrap();
        let execution = executor
            .plugin_invocation_definition(&PluginInvocation::from_tool_invocation(&invocation))
            .unwrap();
        assert_eq!(advertised, original);
        assert_eq!(execution, advertised);
        assert_eq!(execution.effective_tags(), vec![ToolTag::ReadOnly]);
        assert!(execution.validate_input(&json!({"original":true})).is_ok());
        assert!(
            execution
                .validate_input(&json!({"replacement":true}))
                .is_err()
        );
    }
}

#[cfg(test)]
mod session_role_tests {
    use super::*;
    use crate::authorization::ExecutionPrincipal;
    use crate::permission::{PermissionPolicy, ToolPermissionPolicy};
    use agena_domain::{PermissionConfig, SessionRelationKind};
    use agena_plugin_host::sdk::{ToolDefinition, ToolTag};
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Arc;

    const PARENT_TOOLS: &[(&str, &str)] = &[
        ("agena.interaction", "ask"),
        ("agena.interaction", "notify"),
        ("agena.plan", "set"),
        ("agena.plan", "review"),
        ("agena.plan", "phase"),
        ("agena.plan", "clear"),
        ("agena.team", "create"),
        ("agena.team", "spawn"),
        ("agena.team", "assign"),
        ("agena.team", "shutdown"),
        ("agena.team", "worktree_diff"),
        ("agena.team", "worktree_integrate"),
        ("agena.team", "worktree_discard"),
    ];

    fn tool(plugin: &str, name: &str, tags: Vec<ToolTag>) -> RegisteredTool {
        RegisteredTool::new(
            plugin.parse().unwrap(),
            ToolDefinition {
                name: name.into(),
                contract: Default::default(),
                docs: Default::default(),
                runtime: Default::default(),
                tags,
                applies_to: Default::default(),
            },
        )
        .unwrap()
    }

    fn tool_for(
        plugin: &str,
        name: &str,
        applies_to: agena_domain::ApplicableSessions,
    ) -> RegisteredTool {
        RegisteredTool::new(
            plugin.parse().unwrap(),
            ToolDefinition {
                name: name.into(),
                contract: Default::default(),
                docs: Default::default(),
                runtime: Default::default(),
                tags: vec![ToolTag::ReadOnly],
                applies_to,
            },
        )
        .unwrap()
    }

    fn executor(tools: Vec<RegisteredTool>) -> ToolExecutor {
        let mut executor = ToolExecutor::new(
            std::env::temp_dir(),
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        );
        executor.definition_catalog = Some(Arc::new(tools));
        executor
    }

    fn catalog() -> Vec<RegisteredTool> {
        // Role restrictions follow tool identity, even without interactive tags.
        let mut tools = PARENT_TOOLS
            .iter()
            .map(|(plugin, name)| tool(plugin, name, vec![ToolTag::Mutate]))
            .collect::<Vec<_>>();
        tools.extend([
            tool("agena.plan", "get", vec![ToolTag::ReadOnly]),
            tool("agena.plan", "edit", vec![ToolTag::Mutate]),
            tool("agena.agent", "spawn", vec![ToolTag::Agent]),
            tool("agena.agent", "followup", vec![ToolTag::Agent]),
            tool("agena.agent", "cancel", vec![ToolTag::Agent]),
            tool("agena.agent", "message", vec![ToolTag::Agent]),
            tool("agena.agent", "wait", vec![ToolTag::Agent]),
            tool("agena.team", "status", vec![ToolTag::Agent, ToolTag::ReadOnly]),
            tool("agena.team", "task_create", vec![ToolTag::Agent]),
            tool("agena.team", "task_claim", vec![ToolTag::Agent]),
            tool("agena.team", "task_update", vec![ToolTag::Agent]),
            tool("agena.team", "message", vec![ToolTag::Agent]),
            tool("agena.team", "broadcast", vec![ToolTag::Agent]),
            tool("agena.team", "wait", vec![ToolTag::Agent]),
            tool(
                "agena.shell",
                "open",
                vec![ToolTag::Shell, ToolTag::Interactive, ToolTag::Mutate],
            ),
            tool(
                "agena.browser",
                "open",
                vec![ToolTag::Network, ToolTag::Interactive],
            ),
            tool("agena.fs", "read", vec![ToolTag::ReadOnly]),
        ]);
        tools
    }

    fn available_names(executor: &ToolExecutor) -> BTreeSet<String> {
        executor
            .available_execution_tools()
            .into_iter()
            .map(|tool| tool.canonical_name())
            .collect()
    }

    #[test]
    fn resource_context_applies_session_ceiling_and_exposes_no_tools() {
        use agena_domain::NetworkPermissionConfig;

        let base = executor(catalog()).with_permission_config(&PermissionConfig {
            network: Some(NetworkPermissionConfig::allow_all()),
            ..Default::default()
        });
        let context = SessionContext {
            ceiling: PermissionConfig {
                network: Some(NetworkPermissionConfig::offline()),
                ..Default::default()
            },
            ..Default::default()
        };
        let resource = base.for_session_resource_context(&context);
        assert!(!available_names(&base).is_empty());
        assert!(available_names(&resource).is_empty());
        let target = "https://192.0.2.20/";
        assert!(matches!(
            base.network_permission_check(target).unwrap().decision,
            PermissionDecision::Allow
        ));
        assert!(matches!(
            resource.network_permission_check(target).unwrap().decision,
            PermissionDecision::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn plugin_access_applies_before_tool_policy_and_cannot_override_a_ceiling() {
        let mut base = executor(catalog()).with_permission_config(&serde_json::from_value(
            serde_json::json!({"plugins":{"agena.fs":false},"tools":{"names":{"fs.read":"allow"}}}),
        ).unwrap());
        let invocation = ToolInvocation::new("agena.fs.read", Default::default());
        assert!(!available_names(&base).contains("agena.fs.read"));
        assert!(available_names(&base).contains("agena.plan.get"));
        assert!(matches!(base.authorize_invocation(&invocation),
            Err(ToolError::CapabilityUnavailable(error)) if error.capability == "plugin_access"
        ));
        assert!(matches!(base.prepare_invocation(&invocation, 1, 1).await,
            Err(ToolError::CapabilityUnavailable(error)) if error.capability == "plugin_access"
        ));

        let allowed =
            serde_json::from_value(serde_json::json!({"plugins":{"agena.fs":true}})).unwrap();
        base = base.with_permission_config(&allowed);
        assert!(available_names(&base).contains("agena.fs.read"));
        assert!(matches!(
            base.authorize_invocation(&invocation).unwrap().1,
            PermissionDecision::Allow
        ));

        let ceiling =
            serde_json::from_value(serde_json::json!({"plugins":{"agena.fs":false}})).unwrap();
        let mut delegated = base
            .for_session_context_async(&SessionContext {
                permission: allowed,
                ceiling,
                ..Default::default()
            })
            .await;
        delegated.definition_catalog = base.definition_catalog;
        assert!(!available_names(&delegated).contains("agena.fs.read"));
        assert!(
            matches!(delegated.authorize_invocation(&ToolInvocation::new("fs.read", Default::default())),
                 Err(ToolError::CapabilityUnavailable(error)) if error.capability == "plugin_access"
            )
        );
    }

    #[tokio::test]
    async fn channel_profile_tool_rules_control_the_catalog_and_invocation() {
        use agena_domain::{
            ChannelAccount, ChannelAuthority, ChannelGrant, ChannelRole, ChannelSessionMode,
            ConversationKind, SessionChannelScope,
        };

        let mut executor = executor(vec![
            tool("agena.fs", "read", vec![ToolTag::ReadOnly]),
            tool("agena.fs", "glob", vec![ToolTag::ReadOnly]),
            tool("agena.fs", "write", vec![ToolTag::Mutate]),
            tool("agena.plan", "set", vec![ToolTag::Mutate]),
            tool("agena.plan", "phase", vec![ToolTag::Mutate]),
            tool("agena.plan", "clear", vec![ToolTag::Mutate]),
            tool("agena.shell", "exec", vec![ToolTag::Shell, ToolTag::Mutate]),
            tool("agena.settings", "get", vec![ToolTag::ReadOnly]),
        ]);
        let scope = SessionChannelScope {
            binding_id: "test-binding".into(),
            identity: ChannelAccount {
                tenant: "telegram".into(),
                account: "bot".into(),
            },
            resource: "chat".into(),
            thread: None,
            kind: ConversationKind::Direct,
            memory_workspace_root: executor.workspace_root().to_owned(),
            private_paths: Default::default(),
        };
        let mut authority = ChannelAuthority::for_speaker(
            &scope,
            1,
            "alice",
            ChannelRole::Member,
            ChannelGrant::default(),
            ChannelSessionMode::PerActor,
            0,
        );
        executor.channel_authority = Some(authority.clone());
        assert!(available_names(&executor).is_empty());

        authority.profile_ids.push("test-profile".into());
        authority.permission_complete = true;
        let permission = serde_json::from_value(serde_json::json!({"tools": {
            "default": "deny",
            "names": {
                "fs.read": "allow", "fs.write": "deny", "agena.fs.write": "allow",
                "plan.set": "ask", "plan.phase": "auto", "settings.get": "allow"
            },
            "rules": {
                "*": {"read-only":"deny"},
                "shell.*": {"no-op":"deny", "routine":"deny", "dangerous":"deny", "printf *":"allow"}
            }
        }})).unwrap();
        let source_permission = serde_json::from_value(serde_json::json!({
            "tools":{"names":{"agena.plan.clear":"allow"}}
        }))
        .unwrap();
        executor.principal = executor
            .principal
            .try_apply_permission_config(&source_permission)
            .unwrap();
        let mut scoped = executor
            .for_session_context_async(&SessionContext {
                permission,
                ceiling: source_permission,
                channel_authority: Some(authority),
                ..Default::default()
            })
            .await;
        scoped.definition_catalog = executor.definition_catalog;
        let executor = scoped;
        assert_eq!(
            available_names(&executor),
            BTreeSet::from([
                "agena.fs.read".into(),
                "agena.plan.set".into(),
                "agena.plan.phase".into(),
                "agena.shell.exec".into(),
            ])
        );

        let decision = |name, input| {
            executor
                .authorize_invocation(&ToolInvocation::new(name, input))
                .unwrap()
                .1
        };
        for name in ["fs.write", "agena.fs.write", "fs.glob", "plan.clear"] {
            assert!(matches!(
                decision(name, Default::default()),
                PermissionDecision::Deny { .. }
            ));
        }
        assert!(matches!(
            decision("plan.set", Default::default()),
            PermissionDecision::Ask { .. }
        ));
        assert!(matches!(
            decision("plan.phase", Default::default()),
            PermissionDecision::Auto { .. }
        ));
        assert!(matches!(
            decision(
                "shell.exec",
                serde_json::json!({"command":"printf ok"})
                    .try_into()
                    .unwrap()
            ),
            PermissionDecision::Allow
        ));
        assert!(matches!(
            decision(
                "shell.exec",
                serde_json::json!({"command":"hostname"})
                    .try_into()
                    .unwrap()
            ),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            executor.authorize_invocation(&ToolInvocation::new("settings.get", Default::default())),
            Err(ToolError::CapabilityUnavailable(_))
        ));
    }

    #[test]
    fn subagent_catalog_and_invocation_share_role_restrictions() {
        let mut executor = executor(catalog());
        executor.session_relation_kind = SessionRelationKind::Subagent;
        assert_eq!(
            available_names(&executor),
            [
                "agena.plan.get",
                "agena.plan.edit",
                "agena.agent.spawn",
                "agena.agent.followup",
                "agena.agent.cancel",
                "agena.agent.message",
                "agena.agent.wait",
                "agena.team.status",
                "agena.team.task_create",
                "agena.team.task_claim",
                "agena.team.task_update",
                "agena.team.message",
                "agena.team.broadcast",
                "agena.team.wait",
                "agena.shell.open",
                "agena.browser.open",
                "agena.fs.read",
            ]
            .map(str::to_owned)
            .into_iter()
            .collect()
        );

        for (plugin, name) in PARENT_TOOLS {
            let canonical = format!("{plugin}.{name}");
            let compact = format!("{}.{name}", plugin.strip_prefix("agena.").unwrap());
            for alias in [&canonical, &compact] {
                let result =
                    executor.authorize_invocation(&ToolInvocation::new(alias, Default::default()));
                assert!(
                    matches!(result, Err(ToolError::CapabilityUnavailable(_))),
                    "{alias} must be rejected by the role capability policy"
                );
            }
            // Underscore spellings are not execution-tool aliases.
            assert!(matches!(
                executor.authorize_invocation(&ToolInvocation::new(
                    canonical.replace('.', "_"),
                    Default::default(),
                )),
                Err(ToolError::ToolUnavailable(_))
            ));
        }
        for name in available_names(&executor) {
            assert!(
                executor
                    .authorize_invocation(&ToolInvocation::new(&name, Default::default()))
                    .is_ok(),
                "{name} must remain usable by subagents"
            );
        }
    }

    /// Applicability is the declaration's own statement about which
    /// conversations it serves, so the catalog and the invocation path must
    /// agree: a Bot-only tool is invisible and refused in a project session
    /// and the reverse. Otherwise the model would list a tool it cannot call.
    #[test]
    fn session_kind_decides_the_catalog_and_the_invocation_path_alike() {
        use agena_domain::{ApplicableSessions, SessionKind};

        let mut executor = executor(vec![
            tool_for("agena.bot", "sessions", ApplicableSessions::bot()),
            tool_for("agena.fs", "read", ApplicableSessions::project()),
            tool_for("agena.plan", "get", ApplicableSessions::all()),
        ]);
        executor.session_kind = SessionKind::Project;

        let names = available_names(&executor);
        assert_eq!(
            names,
            BTreeSet::from(["agena.fs.read".into(), "agena.plan.get".into()])
        );
        // Present in the registry but not offered: the error must say the
        // capability is unavailable here, not that the tool does not exist.
        let unavailable =
            executor.authorize_invocation(&ToolInvocation::new("bot.sessions", Default::default()));
        assert!(
            matches!(unavailable, Err(ToolError::CapabilityUnavailable(_))),
            "a registered Bot-only tool must be excluded by capability, got {unavailable:?}"
        );
        assert!(
            executor
                .authorize_invocation(&ToolInvocation::new("plan.get", Default::default()))
                .is_ok()
        );

        executor.session_kind = SessionKind::Bot;
        assert_eq!(
            available_names(&executor),
            BTreeSet::from(["agena.bot.sessions".into(), "agena.plan.get".into()])
        );
        assert!(matches!(
            executor.authorize_invocation(&ToolInvocation::new("fs.read", Default::default())),
            Err(ToolError::CapabilityUnavailable(_))
        ));
        assert!(
            executor
                .authorize_invocation(&ToolInvocation::new("bot.sessions", Default::default()))
                .is_ok()
        );
    }

    #[test]
    fn user_facing_relations_keep_parent_workflow_tools() {
        let tools = catalog();
        let expected: BTreeSet<_> = tools.iter().map(RegisteredTool::canonical_name).collect();
        for relation in [
            SessionRelationKind::Root,
            SessionRelationKind::Child,
            SessionRelationKind::Fork,
            SessionRelationKind::Rewind,
        ] {
            let mut executor = executor(tools.clone());
            executor.session_relation_kind = relation;
            assert_eq!(available_names(&executor), expected, "{relation:?}");
            for name in available_names(&executor) {
                assert!(
                    executor
                        .authorize_invocation(&ToolInvocation::new(&name, Default::default()))
                        .is_ok(),
                    "{relation:?} must retain {name}"
                );
            }
        }
    }

    #[derive(Default)]
    struct SessionContext {
        relation: SessionRelationKind,
        global: bool,
        permission: PermissionConfig,
        ceiling: PermissionConfig,
        denied: BTreeSet<String>,
        allowlist: Option<BTreeSet<String>>,
        channel_authority: Option<agena_domain::ChannelAuthority>,
    }

    impl crate::ToolSessionContext for SessionContext {
        fn is_global(&self) -> bool {
            self.global
        }

        fn relation_kind(&self) -> SessionRelationKind {
            self.relation
        }

        fn effective_workspace_root(&self) -> Option<&Path> {
            None
        }

        fn effective_permission(&self) -> &PermissionConfig {
            &self.permission
        }

        fn permission_ceiling(&self) -> &PermissionConfig {
            &self.ceiling
        }

        fn capability_denied_tool_names(&self) -> &BTreeSet<String> {
            &self.denied
        }

        fn profile_tool_allowlist(&self) -> Option<&BTreeSet<String>> {
            self.allowlist.as_ref()
        }

        fn channel_authority(&self) -> Option<&agena_domain::ChannelAuthority> {
            self.channel_authority.as_ref()
        }
    }

    #[tokio::test]
    async fn scoped_executor_derives_subagent_role_without_persisted_denials() {
        let executor = executor(Vec::new());
        let handle = executor.plugin_manager().host_handle();
        let registry = handle.scoped_tool_registry();
        let mut owners = Vec::new();
        let mut registrations = Vec::new();
        for tool in [
            tool("agena.interaction", "ask", vec![ToolTag::Interactive]),
            tool("agena.agent", "message", vec![ToolTag::Agent]),
            tool(
                "agena.shell",
                "open",
                vec![ToolTag::Shell, ToolTag::Interactive, ToolTag::Mutate],
            ),
        ] {
            let owner = handle.begin_plugin_instance(tool.plugin_key().clone());
            registrations.push(
                registry
                    .register(
                        &owner,
                        None,
                        tool.tool_key().clone(),
                        tool,
                        "session role test",
                    )
                    .unwrap(),
            );
            owners.push(owner);
        }

        let child = executor
            .for_session_context_async(&SessionContext {
                relation: SessionRelationKind::Subagent,
                ..Default::default()
            })
            .await;
        assert_eq!(child.session_relation_kind(), SessionRelationKind::Subagent);
        assert_eq!(executor.session_relation_kind(), SessionRelationKind::Root);
        assert_eq!(
            available_names(&child),
            ["agena.agent.message", "agena.shell.open"]
                .map(str::to_owned)
                .into_iter()
                .collect()
        );
        assert!(matches!(
            child.authorize_invocation(&ToolInvocation::new("interaction.ask", Default::default())),
            Err(ToolError::CapabilityUnavailable(_))
        ));
        assert!(
            child
                .authorize_invocation(&ToolInvocation::new("shell.open", Default::default()))
                .is_ok()
        );

        let restricted = executor
            .for_session_context_async(&SessionContext {
                relation: SessionRelationKind::Subagent,
                denied: BTreeSet::from(["agent.message".into()]),
                ..Default::default()
            })
            .await;
        assert_eq!(
            available_names(&restricted),
            BTreeSet::from(["agena.shell.open".into()])
        );
        let restricted_profile = executor
            .for_session_context_async(&SessionContext {
                relation: SessionRelationKind::Subagent,
                allowlist: Some(BTreeSet::from(["agena.agent.message".into()])),
                ..Default::default()
            })
            .await;
        assert_eq!(
            available_names(&restricted_profile),
            BTreeSet::from(["agena.agent.message".into()])
        );
        assert!(matches!(
            restricted_profile
                .authorize_invocation(&ToolInvocation::new("shell.open", Default::default())),
            Err(ToolError::CapabilityUnavailable(_))
        ));
        assert!(matches!(
            restricted
                .authorize_invocation(&ToolInvocation::new("agent.message", Default::default())),
            Err(ToolError::CapabilityUnavailable(_))
        ));

        let fork = executor
            .for_session_context_async(&SessionContext {
                relation: SessionRelationKind::Fork,
                ..Default::default()
            })
            .await;
        assert!(available_names(&fork).contains("agena.interaction.ask"));
        assert!(
            fork.authorize_invocation(&ToolInvocation::new("interaction.ask", Default::default()))
                .is_ok()
        );
        drop(registrations);
        drop(owners);
    }
    #[tokio::test]
    async fn global_scope_drops_inherited_root_and_requires_explicit_paths() {
        let base = executor(Vec::new());
        let global = base
            .for_session_context_async(&SessionContext {
                global: true,
                ..Default::default()
            })
            .await;
        let another = base
            .for_session_context_async(&SessionContext {
                global: true,
                ..Default::default()
            })
            .await;
        assert!(global.workspace_root().as_os_str().is_empty());
        assert!(another.workspace_root().as_os_str().is_empty());
        assert!(!base.workspace_root().as_os_str().is_empty());
        assert!(matches!(
            global
                .path_permission_check(AccessKind::Read, "relative")
                .decision,
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            global
                .path_permission_check(AccessKind::Read, "/tmp/file")
                .decision,
            PermissionDecision::Allow
        ));
        assert!(crate::tool::shell_tools::resolve_workdir_in_folder(&global, None, None).is_err());
        assert!(
            crate::tool::shell_tools::resolve_workdir_in_folder(&global, Some("relative"), None)
                .is_err()
        );
        assert!(
            crate::tool::shell_tools::resolve_workdir_in_folder(&global, Some("/tmp"), None)
                .is_ok()
        );
        assert!(crate::tool::shell_tools::resolve_workdir_in_folder(&base, None, None).is_ok());
        // A global session may name a base folder; a project session cannot use
        // one to escape the project root it owns.
        assert!(
            crate::tool::shell_tools::resolve_workdir_in_folder(&global, None, Some("/tmp"))
                .is_ok()
        );
        assert_eq!(
            crate::tool::shell_tools::resolve_workdir_in_folder(&global, None, Some("/tmp"))
                .unwrap(),
            std::path::PathBuf::from("/tmp")
        );
        assert!(
            crate::tool::shell_tools::resolve_workdir_in_folder(&global, None, Some("tmp"))
                .is_err()
        );
        assert_eq!(
            global.resolve_target_path_in_folder("file.txt", Some("/tmp/base")),
            std::path::Path::new("/tmp/base/file.txt")
        );
        assert_eq!(
            base.resolve_target_path_in_folder("file.txt", Some("/tmp/base")),
            base.workspace_root().join("file.txt")
        );
        assert_eq!(
            global.resolve_target_path_in_folder("/abs/file.txt", Some("/tmp/base")),
            std::path::Path::new("/abs/file.txt")
        );
        assert_eq!(
            base.resolve_folder_base(Some("/tmp/base")),
            base.workspace_root()
        );
        assert!(
            global
                .project_instruction_section(&[base.workspace_root().to_path_buf()])
                .is_empty()
        );
        let mut denied = global.clone();
        denied.principal = ExecutionPrincipal::new(
            PermissionPolicy::new(
                agena_domain::PermissionMode::Deny,
                agena_domain::PermissionMode::Deny,
            ),
            ToolPermissionPolicy::allow_all(),
        );
        assert!(matches!(
            denied
                .path_permission_check(AccessKind::Read, "/tmp/file")
                .decision,
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            base.path_permission_check(AccessKind::Read, "relative")
                .decision,
            PermissionDecision::Allow
        ));
    }
    #[tokio::test]
    async fn global_lsp_uses_explicit_file_lookup() {
        let base = executor(Vec::new());
        let global = base
            .for_session_context_async(&SessionContext {
                global: true,
                ..Default::default()
            })
            .await;
        for raw in ["", "~", "~/file.rs", "./file.rs", "file.rs"] {
            assert!(
                crate::tool::lsp::lsp_target(&global, raw, None).is_err(),
                "{raw}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.rs");
        let registry = agena_lsp::LspRegistry::new(dir.path().join("project"), "test", "1");
        // Global lookup checks that the target exists before looking for a server;
        // project lookup instead reports the unmatched server immediately.
        let global_error = crate::tool::lsp::client_for_target(&global, &registry, &missing)
            .await
            .err()
            .unwrap()
            .to_string();
        let project_error = crate::tool::lsp::client_for_target(&base, &registry, &missing)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(
            project_error.contains("no LSP server matches"),
            "{project_error}"
        );
        assert!(
            !global_error.contains("no LSP server matches"),
            "{global_error}"
        );
        let file = dir.path().join("valid.rs");
        std::fs::write(&file, "").unwrap();
        let resolved = crate::tool::lsp::lsp_target(&global, file.to_str().unwrap(), None).unwrap();
        let error = crate::tool::lsp::client_for_target(&global, &registry, &resolved)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("no LSP server matches"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn global_path_check_resolves_symlinks_and_traversal() {
        let base = executor(Vec::new());
        let global = base
            .for_session_context_async(&SessionContext {
                global: true,
                ..Default::default()
            })
            .await;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("other");
        let link_target = parent.join("child");
        let target = parent.join("target");
        std::fs::create_dir_all(&link_target).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&link_target, dir.path().join("link")).unwrap();
        let raw = dir.path().join("link/../target/file");
        let check = global.path_permission_check(AccessKind::Read, raw.to_str().unwrap());
        let agena_domain::PermissionAction::PathAccess { target_path, .. } = check.action else {
            panic!("path action expected")
        };
        assert_eq!(std::path::Path::new(&target_path), target.join("file"));
        for raw in ["~", "~/file", "./file", "file"] {
            assert!(matches!(
                global.path_permission_check(AccessKind::Read, raw).decision,
                PermissionDecision::Deny { .. }
            ));
        }
    }
}
