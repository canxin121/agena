//! Plugin-facing operations. Previously located in
//! `agena-tui-backend/src/backend_plugins.rs` (`activity_kind_catalog`,
//! `invoke_plugin_tool`, and the private `invoke_plugin_tool_checked`
//! helper).

use agena_plugin_host::sdk::{
    CommandDiagnostic, CommandHostEffect, CommandInvokeInput, CommandResult, CommandStatus,
    CommandTarget,
};
use agena_plugin_host::{PluginToolInvokeResponse, PluginToolInvokeStatus};

use crate::{Application, ApplicationError};

impl Application {
    pub fn plugin_settings(
        &self,
        plugin_id: &str,
    ) -> Result<crate::dto::PluginSettingsResponse, ApplicationError> {
        let inspect = self
            .plugin_runtime()
            .plugin_inspect(plugin_id)
            .ok_or_else(|| {
                ApplicationError::not_found_with_diagnostic(
                    "The plugin was not found.",
                    format!("plugin not found: {plugin_id}"),
                )
            })?;
        plugin_settings_from_inspect(plugin_id, inspect)
    }

    pub async fn update_plugin_settings(
        &self,
        plugin_id: &str,
        value: serde_json::Value,
    ) -> Result<crate::dto::PluginSettingsUpdateResponse, ApplicationError> {
        let current = self.plugin_settings(plugin_id)?;
        current.contract.validate_value(&value).map_err(|error| {
            ApplicationError::bad_request_with_diagnostic(
                "The plugin settings are invalid.",
                error.to_string(),
            )
        })?;
        let plugin_id_owned = plugin_id.to_owned();
        let contract = current.contract.clone();
        let (sanitized, secrets_changed) = self
            .run_blocking(move |_| {
                extract_and_persist_sensitive_settings(&plugin_id_owned, &contract, &value)
            })
            .await??;
        let edit = self
            .set_plugin_settings_setting(plugin_id, &[], sanitized)
            .await?;
        if secrets_changed && !edit.reload_required {
            self.runtime_control().reload().await.map_err(|error| {
                ApplicationError::runtime_control_error_with_context(
                    "failed to reload runtime after plugin secret change",
                    &error,
                )
            })?;
        }
        Ok(crate::dto::PluginSettingsUpdateResponse {
            settings: self.plugin_settings(plugin_id)?,
            reload_required: edit.reload_required || secrets_changed,
        })
    }

    fn plugin_host_config(&self) -> Result<agena_plugin_host::PluginHostConfig, ApplicationError> {
        let config = self
            .runtime_configuration()
            .runtime_configuration()
            .map_err(|error| ApplicationError::internal_error(&error))?;
        Ok(config
            .effective_config
            .pointer("/plugins/host")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default())
    }

    pub fn plugin_js_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<crate::dto::PluginJsRuntimeResponse, ApplicationError> {
        let inspect = self
            .plugin_runtime()
            .plugin_inspect(plugin_id)
            .ok_or_else(|| {
                ApplicationError::not_found_with_diagnostic(
                    "The plugin was not found.",
                    format!("plugin not found: {plugin_id}"),
                )
            })?;
        let Some(configured) = inspect.configured_plugin.as_ref() else {
            return Err(ApplicationError::bad_request_with_diagnostic(
                "Only imported agent plugins support per-plugin JavaScript runtime selection.",
                format!("plugin `{plugin_id}` has no configured package"),
            ));
        };
        let agena_plugin_host::PluginPackage::AgentPlugin {
            path,
            js_runtime,
            bridge,
            ..
        } = &configured.package
        else {
            return Err(ApplicationError::bad_request_with_diagnostic(
                "Only imported agent plugins support per-plugin JavaScript runtime selection.",
                format!("plugin `{plugin_id}` is not an agent_plugin"),
            ));
        };
        let host_cfg = self.plugin_host_config()?;
        let resolved = host_cfg.resolve_js_runtime(*js_runtime);
        let node_version = agena_plugin_host::agent_plugin::node_runtime::probe_local_node(
            host_cfg.node_path.as_deref(),
        )
        .map(|exe| exe.version);
        let resolved_root = agena_plugin_host::agent_plugin::resolve_agent_plugin_path(
            path,
            bridge.as_deref(),
        )
        .unwrap_or_else(|_| path.clone());
        let node_runtime_reasons = if resolved_root.is_dir() {
            agena_plugin_host::agent_plugin::detect_node_runtime_reasons(&resolved_root)
        } else {
            Vec::new()
        };
        let recommended_js_runtime =
            (!node_runtime_reasons.is_empty()).then_some(agena_plugin_host::AgentJsRuntime::Node);
        Ok(crate::dto::PluginJsRuntimeResponse {
            plugin_id: plugin_id.to_owned(),
            js_runtime: *js_runtime,
            effective_js_runtime: resolved.engine,
            host_default_js_runtime: host_cfg.js_runtime,
            node_version,
            recommended_js_runtime,
            node_runtime_reasons,
            reload_required: false,
        })
    }

    pub async fn update_plugin_js_runtime(
        &self,
        plugin_id: &str,
        js_runtime: Option<agena_plugin_host::AgentJsRuntime>,
    ) -> Result<crate::dto::PluginJsRuntimeResponse, ApplicationError> {
        let current = self.plugin_js_runtime(plugin_id)?;
        let host_cfg = self.plugin_host_config()?;
        let target_engine = js_runtime.unwrap_or(host_cfg.js_runtime);
        if target_engine == agena_plugin_host::AgentJsRuntime::Node {
            let node_path = host_cfg.node_path.clone();
            self.run_blocking(move |_| {
                agena_plugin_host::agent_plugin::node_runtime::resolve_node(node_path.as_deref())
                    .map_err(|error| {
                        ApplicationError::bad_request_with_diagnostic(
                            "Local Node.js runtime is unavailable.",
                            error,
                        )
                    })
            })
            .await??;
        }
        if current.js_runtime == js_runtime {
            return Ok(current);
        }
        let config_path = self.config_path()?;
        let plugin_id_owned = plugin_id.to_owned();
        self.run_blocking(move |_| {
            crate::agent_packages::set_js_runtime(&config_path, &plugin_id_owned, js_runtime)
                .map_err(|error| {
                    ApplicationError::bad_request_with_diagnostic(
                        "Failed to update plugin JavaScript runtime.",
                        error.to_string(),
                    )
                })
        })
        .await??;
        self.runtime_control().reload().await.map_err(|error| {
            ApplicationError::runtime_control_error_with_context(
                "failed to reload runtime after plugin js_runtime change",
                &error,
            )
        })?;
        let mut updated = self.plugin_js_runtime(plugin_id)?;
        updated.reload_required = true;
        Ok(updated)
    }

    pub fn plugin_web_settings(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
    ) -> Result<crate::dto::PluginSettingsResponse, ApplicationError> {
        let inspect = self
            .plugin_runtime()
            .plugin_web_settings_inspect(plugin_id, page_id, generation)
            .map_err(plugin_web_error)?;
        plugin_settings_from_inspect(plugin_id, inspect)
    }

    pub async fn update_plugin_web_settings(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
        value: serde_json::Value,
    ) -> Result<crate::dto::PluginSettingsUpdateResponse, ApplicationError> {
        let edit = self
            .set_plugin_web_settings_setting(plugin_id, page_id, generation, value)
            .await?;
        Ok(crate::dto::PluginSettingsUpdateResponse {
            settings: self.plugin_settings(plugin_id)?,
            reload_required: edit.reload_required,
        })
    }

    pub async fn invoke_plugin_web_command(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
        input: CommandInvokeInput,
    ) -> Result<CommandResult, ApplicationError> {
        let session_kind = match input.session_id {
            Some(_) => self.plugin_command_session_kind(input.session_id).await?,
            None => None,
        };
        self.plugin_runtime()
            .invoke_plugin_web_command(plugin_id, page_id, generation, input, session_kind)
            .await
            .map_err(plugin_web_error)
    }

    /// Dynamic activity-kind catalog: built-in kinds merged with every kind
    /// declared by a loaded plugin manifest. New plugins automatically
    /// contribute their kinds to transcript expansion settings.
    pub fn activity_kind_catalog(&self) -> Vec<agena_domain::ActivityKind> {
        let mut kinds = agena_domain::builtin_activity_kinds();
        for status in self.plugin_runtime().plugin_statuses() {
            let Some(inspect) = self
                .plugin_runtime()
                .plugin_inspect(&status.plugin_id.to_string())
            else {
                continue;
            };
            let Some(manifest) = inspect.manifest.as_ref() else {
                continue;
            };
            for kind in &manifest.activity_kinds {
                if !kinds.iter().any(|existing| existing.id == kind.id) {
                    kinds.push(kind.clone());
                }
            }
        }
        kinds
    }

    pub async fn invoke_plugin_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
        input: serde_json::Value,
        session_id: Option<i64>,
    ) -> Result<PluginToolInvokeResponse, ApplicationError> {
        self.invoke_plugin_tool_checked(plugin_id, tool_name, input, session_id)
            .await
    }

    async fn invoke_plugin_tool_checked(
        &self,
        plugin_id: &str,
        tool_name: &str,
        input: serde_json::Value,
        session_id: Option<i64>,
    ) -> Result<PluginToolInvokeResponse, ApplicationError> {
        let session_id = session_id.ok_or_else(|| {
            ApplicationError::internal("plugin tool invocation requires an active session")
        })?;
        let entry = self
            .plugin_runtime()
            .resolve_plugin_tool(Some(plugin_id), tool_name, session_id)
            .await
            .map_err(ApplicationError::internal)?
            .ok_or_else(|| {
                ApplicationError::internal(format!(
                    "plugin tool not found: {plugin_id}/{tool_name}"
                ))
            })?;
        let input = match input {
            serde_json::Value::Null => serde_json::json!({}),
            serde_json::Value::Object(_) => input,
            other => {
                return Err(ApplicationError::internal(format!(
                    "plugin tool input must be an object, got {other}"
                )));
            }
        };
        let structured = agena_domain::StructuredObject::try_from(input).map_err(|error| {
            ApplicationError::internal(format!(
                "invalid plugin tool input for {plugin_id}/{tool_name}: {error}"
            ))
        })?;
        let invocation = agena_domain::ToolInvocation::plugin_named(
            entry.canonical_name.clone(),
            entry.plugin_full_name,
            structured,
        );
        let tool_execution = self.session_execution_services()?.tool_execution;
        let outcome = tool_execution
            .execute_session_tool(session_id, invocation)
            .await
            .map_err(|error| match error {
                agena_runtime::SessionToolExecutionError::Execution(error) => {
                    ApplicationError::internal(error)
                }
            })?;
        let (status, title, output_text, payload, metadata) = match outcome {
            agena_runtime::SessionToolExecutionOutcome::Completed(summary) => (
                PluginToolInvokeStatus::Completed,
                summary.title,
                summary.output_text,
                summary.payload,
                summary.metadata,
            ),
            agena_runtime::SessionToolExecutionOutcome::CapabilityUnavailable(unavailable) => (
                PluginToolInvokeStatus::CapabilityUnavailable,
                "Capability unavailable".to_string(),
                format!(
                    "The operation was not executed because the current runtime does not provide the required capability: {}",
                    unavailable.reason
                ),
                Some(serde_json::json!({
                    "status": "capability_unavailable",
                    "code": "capability_unavailable",
                    "retryable": unavailable.retryable,
                    "unavailable": unavailable,
                })),
                Default::default(),
            ),
            agena_runtime::SessionToolExecutionOutcome::ToolUnavailable(unavailable) => (
                PluginToolInvokeStatus::ToolUnavailable,
                "Tool unavailable".to_string(),
                format!(
                    "The operation was not executed because the requested tool is unavailable: {}",
                    unavailable.reason
                ),
                Some(serde_json::json!({
                    "status": "tool_unavailable",
                    "code": "tool_unavailable",
                    "retryable": unavailable.retryable,
                    "unavailable": unavailable,
                })),
                Default::default(),
            ),
        };
        Ok(PluginToolInvokeResponse {
            plugin_id: entry.plugin_id,
            tool: entry.canonical_name,
            status,
            title,
            output_text,
            payload,
            metadata,
        })
    }

    /// Resolve, validate and execute one user-facing plugin operation. Tool
    /// targets stay on the normal session/permission execution path; method
    /// targets cross the plugin transport. No client follows an action chain.
    pub async fn invoke_plugin_command(
        &self,
        plugin_id: &str,
        command_id: &str,
        request: agena_api::resource::PluginCommandInvokeRequest,
    ) -> Result<CommandResult, ApplicationError> {
        let agena_api::resource::CommandRequestContext {
            input,
            session_id,
            slash,
            raw,
        } = request.context;
        let workspace_root = self.plugin_command_workspace_root(session_id, true).await?;
        if let Some(session_id) = session_id {
            self.plugin_runtime()
                .prepare_session_plugin_commands(session_id)
                .await
                .map_err(ApplicationError::internal)?;
        }
        let entry = self
            .plugin_runtime()
            .command_catalog_for_session(session_id)
            .into_iter()
            .find(|entry| {
                entry.plugin_id.to_string() == plugin_id && entry.command.id == command_id
            })
            .ok_or_else(|| {
                ApplicationError::not_found_with_diagnostic(
                    "The plugin operation was not found.",
                    format!("plugin operation not found: {plugin_id}/{command_id}"),
                )
            })?;

        // A command declares the conversation kinds it serves. A client hides
        // the others from the palette, but the server is the authority: a
        // project-only command dispatched from a Bot session is refused here,
        // before any input is parsed or any handler runs.
        if let Some(kind) = self.plugin_command_session_kind(session_id).await?
            && !entry.command.applies_to.contains(kind)
        {
            return Err(ApplicationError::bad_request_with_diagnostic(
                "This operation is not available in this conversation.",
                format!(
                    "plugin operation `{plugin_id}/{command_id}` does not apply to a {} session",
                    kind.as_str()
                ),
            ));
        }

        let input =
            agena_plugin_host::host::decode_plugin_command_input(&entry.command, input, &raw)
                .map_err(|error| {
                    ApplicationError::bad_request_with_diagnostic(
                        "The plugin operation input is invalid.",
                        error.diagnostic_message().to_owned(),
                    )
                })?;

        let mut result = if let Some(composer) = request.composer {
            let session_id = session_id.ok_or_else(|| {
                ApplicationError::bad_request("This operation requires a project session.")
            })?;
            if !entry.accepts_attachments {
                return Err(ApplicationError::bad_request(
                    "This operation does not accept composer attachments.",
                ));
            }
            if !composer.document.is_empty() {
                crate::session::validate_input_document(&composer.document)?;
            }
            self.session_execution_services()?
                .plugin_commands
                .invoke_session_plugin_command(
                    agena_runtime::SessionPluginCommandRequest {
                        session_id,
                        plugin_id: plugin_id.to_owned(),
                        command_id: command_id.to_owned(),
                        input,
                        slash,
                        raw,
                        document: composer.document,
                    },
                    Box::new(move |document| {
                        Box::pin(async move {
                            crate::session::session_user_run_request(
                                self,
                                session_id,
                                composer.options,
                                document,
                            )
                            .await
                            .map_err(|error| *error.failure)
                        })
                    }),
                )
                .await
                .map_err(ApplicationError::from_failure)?
        } else {
            match &entry.command.target {
                // A client target is executed by the client that renders the
                // palette, never here. Reaching this branch means a client sent a
                // command it should have short-circuited locally.
                CommandTarget::Client { action } => CommandResult::unavailable(format!(
                    "`{}` runs in the client as `{action}` and cannot be invoked on the server.",
                    entry.command.id
                )),
                CommandTarget::Method { .. } => self
                    .plugin_runtime()
                    .invoke_plugin_command(
                        plugin_id,
                        CommandInvokeInput {
                            command_id: command_id.to_owned(),
                            input,
                            session_id,
                            call_id: None,
                            workspace_root,
                            slash,
                            raw,
                            prompt_context: String::new(),
                            cordis_attachments: None,
                        },
                    )
                    .await
                    .map_err(ApplicationError::internal)?,
                CommandTarget::Tool { tool } => {
                    let tool_result = self
                        .invoke_plugin_tool(plugin_id, tool.as_str(), input, session_id)
                        .await?;
                    plugin_command_result_from_tool(plugin_id, tool_result)
                }
            }
        };
        if result.title.trim().is_empty() {
            result.title = entry.command.title;
        }
        result.validate().map_err(|error| {
            ApplicationError::internal(format!(
                "plugin operation `{plugin_id}/{command_id}` returned an invalid result: {error}"
            ))
        })?;
        Ok(result)
    }

    /// The conversation kind a plugin command is being dispatched from.
    ///
    /// A command that arrives without a session id has no conversation to be
    /// shaped by, so it is classified as a project request — the default kind
    /// everywhere else in Application. A session id that names no session
    /// yields `None`: the request is about to fail on its own (the command
    /// lookup or the tool invocation cannot resolve that session), and
    /// guessing a kind here would turn a stale id into a misleading refusal.
    async fn plugin_command_session_kind(
        &self,
        session_id: Option<i64>,
    ) -> Result<Option<agena_domain::SessionKind>, ApplicationError> {
        let Some(session_id) = session_id else {
            return Ok(Some(agena_domain::SessionKind::default()));
        };
        let session = self.service().get_session(session_id).await?;
        Ok(session.map(|session| {
            agena_domain::SessionKind::from_scope(
                session.workspace_id,
                session.owner_bot_id.is_some(),
            )
        }))
    }
}

fn plugin_command_result_from_tool(
    plugin_id: &str,
    tool: PluginToolInvokeResponse,
) -> CommandResult {
    let status = match tool.status {
        PluginToolInvokeStatus::Completed => CommandStatus::Succeeded,
        PluginToolInvokeStatus::CapabilityUnavailable | PluginToolInvokeStatus::ToolUnavailable => {
            CommandStatus::Unavailable
        }
    };
    let retryable = tool
        .payload
        .as_ref()
        .and_then(|payload| payload.get("retryable"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let diagnostics = if status == CommandStatus::Succeeded {
        Vec::new()
    } else {
        vec![CommandDiagnostic {
            code: tool
                .payload
                .as_ref()
                .and_then(|payload| payload.get("code"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool_unavailable")
                .to_owned(),
            message: tool.output_text.clone(),
            path: None,
            sensitive: false,
        }]
    };
    CommandResult {
        status,
        title: tool.title,
        summary: tool
            .output_text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Completed")
            .chars()
            .take(160)
            .collect(),
        detail: (!tool.output_text.trim().is_empty()).then_some(tool.output_text),
        output: tool.payload,
        diagnostics,
        retryable,
        effects: vec![CommandHostEffect::RefreshPluginSurface {
            plugin_id: plugin_id.to_owned(),
        }],
    }
}

fn plugin_settings_from_inspect(
    plugin_id: &str,
    inspect: agena_plugin_host::PluginInspect,
) -> Result<crate::dto::PluginSettingsResponse, ApplicationError> {
    let manifest = inspect.manifest.ok_or_else(|| {
        ApplicationError::service_unavailable(format!(
            "plugin `{plugin_id}` has no active manifest"
        ))
    })?;
    let contract = manifest.settings.ok_or_else(|| {
        ApplicationError::not_found_with_diagnostic(
            "This plugin does not expose editable settings.",
            format!("plugin settings contract unavailable: {plugin_id}"),
        )
    })?;
    let defaults = contract.default_value().map_err(|error| {
        ApplicationError::internal(format!(
            "plugin `{plugin_id}` has an invalid settings default: {error}"
        ))
    })?;
    let mut configured = inspect
        .configured_plugin
        .map(|configured| configured.settings)
        .unwrap_or(serde_json::Value::Null);
    hydrate_sensitive_settings(plugin_id, &contract, &mut configured);
    let mut effective = defaults.clone();
    if !configured.is_null() {
        merge_plugin_settings(&mut effective, &configured);
    }

    fn merge_plugin_settings(target: &mut serde_json::Value, configured: &serde_json::Value) {
        match (target, configured) {
            (serde_json::Value::Object(target), serde_json::Value::Object(configured)) => {
                for (key, value) in configured {
                    match target.get_mut(key) {
                        Some(existing) => merge_plugin_settings(existing, value),
                        None => {
                            target.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            (target, configured) => *target = configured.clone(),
        }
    }
    let diagnostics = contract
        .validate_value(&effective)
        .err()
        .map(|error| {
            vec![crate::dto::PluginSettingsDiagnostic {
                path: error.path.unwrap_or_default(),
                message: error.message,
            }]
        })
        .unwrap_or_default();
    Ok(crate::dto::PluginSettingsResponse {
        plugin_id: plugin_id.to_owned(),
        contract,
        defaults,
        configured,
        effective,
        diagnostics,
    })
}

fn secret_store_for_plugin_settings() -> agena_secret_store::FileSecretStore {
    agena_secret_store::FileSecretStore::new(agena_plugin_host::PLUGIN_SECRETS_NAMESPACE)
}

fn sensitive_masked_placeholder(
    node: &agena_plugin_host::sdk::SettingsNode,
) -> serde_json::Value {
    use agena_plugin_host::sdk::SettingsNodeKind;
    match &node.kind {
        SettingsNodeKind::List { .. } => {
            serde_json::json!([agena_plugin_host::STORED_SENSITIVE_SENTINEL])
        }
        SettingsNodeKind::Boolean => serde_json::Value::Bool(true),
        SettingsNodeKind::Integer => {
            let value = node.constraints.minimum.map_or(0, |min| min.ceil() as i64);
            serde_json::Value::Number(value.into())
        }
        SettingsNodeKind::Number => {
            let value = node.constraints.minimum.unwrap_or(0.0);
            serde_json::Number::from_f64(value)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| serde_json::Value::Number(0.into()))
        }
        _ => serde_json::Value::String(agena_plugin_host::STORED_SENSITIVE_SENTINEL.to_owned()),
    }
}

fn json_path_segments(path: &str) -> Vec<&str> {
    path.trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect()
}

fn set_json_at_path(root: &mut serde_json::Value, path: &str, value: serde_json::Value) {
    let segments = json_path_segments(path);
    if segments.is_empty() {
        *root = value;
        return;
    }
    if !root.is_object() {
        *root = serde_json::Value::Object(serde_json::Map::new());
    }
    let mut cursor = root;
    for segment in &segments[..segments.len() - 1] {
        let map = cursor.as_object_mut().expect("object cursor");
        cursor = map
            .entry((*segment).to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !cursor.is_object() {
            *cursor = serde_json::Value::Object(serde_json::Map::new());
        }
    }
    if let Some(map) = cursor.as_object_mut() {
        map.insert(segments[segments.len() - 1].to_owned(), value);
    }
}

fn get_json_at_path<'a>(root: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut cursor = root;
    for segment in json_path_segments(path) {
        cursor = cursor.as_object()?.get(segment)?;
    }
    Some(cursor)
}

fn remove_json_at_path(root: &mut serde_json::Value, path: &str) {
    let segments = json_path_segments(path);
    if segments.is_empty() {
        return;
    }
    let mut cursor = root;
    for segment in &segments[..segments.len() - 1] {
        let Some(next) = cursor.as_object_mut().and_then(|map| map.get_mut(*segment)) else {
            return;
        };
        cursor = next;
    }
    if let Some(map) = cursor.as_object_mut() {
        map.remove(segments[segments.len() - 1]);
    }
}

fn collect_sensitive_nodes<'a>(
    node: &'a agena_plugin_host::sdk::SettingsNode,
    out: &mut Vec<&'a agena_plugin_host::sdk::SettingsNode>,
) {
    use agena_plugin_host::sdk::SettingsNodeKind;
    if node.sensitive && !node.secret && !node.path.is_empty() {
        out.push(node);
        return;
    }
    if let SettingsNodeKind::Object { fields } = &node.kind {
        for field in fields {
            collect_sensitive_nodes(field, out);
        }
    }
}

fn hydrate_sensitive_settings(
    plugin_id: &str,
    contract: &agena_plugin_host::sdk::SettingsContract,
    configured: &mut serde_json::Value,
) {
    use agena_secret_store::SecretStore as _;
    let Ok(plugin_key) = plugin_id.parse::<agena_plugin_host::sdk::PluginKey>() else {
        return;
    };
    let mut sensitive = Vec::new();
    collect_sensitive_nodes(&contract.root, &mut sensitive);
    if sensitive.is_empty() {
        return;
    }
    let store = secret_store_for_plugin_settings();
    for node in sensitive {
        let secret_name = agena_plugin_host::plugin_settings_secret_name(&node.path);
        let full_key = agena_plugin_host::plugin_secret_full_key(&plugin_key, &secret_name);
        if matches!(store.get_secret(&full_key), Ok(Some(value)) if !value.is_empty()) {
            set_json_at_path(configured, &node.path, sensitive_masked_placeholder(node));
        } else if get_json_at_path(configured, &node.path).is_some_and(|value| !value.is_null()) {
            // Never echo plaintext sensitive values stored manually in config.
            set_json_at_path(configured, &node.path, sensitive_masked_placeholder(node));
        }
    }
}

pub(crate) fn extract_and_persist_sensitive_settings(
    plugin_id: &str,
    contract: &agena_plugin_host::sdk::SettingsContract,
    submitted: &serde_json::Value,
) -> Result<(serde_json::Value, bool), ApplicationError> {
    use agena_secret_store::SecretStore as _;
    let mut sensitive = Vec::new();
    collect_sensitive_nodes(&contract.root, &mut sensitive);
    if sensitive.is_empty() {
        return Ok((submitted.clone(), false));
    }
    let plugin_key = plugin_id
        .parse::<agena_plugin_host::sdk::PluginKey>()
        .map_err(|error| {
            ApplicationError::bad_request_with_diagnostic(
                "Invalid plugin identifier.",
                error.to_string(),
            )
        })?;
    let store = secret_store_for_plugin_settings();
    let mut sanitized = submitted.clone();
    let mut secrets_changed = false;
    for node in sensitive {
        let secret_name = agena_plugin_host::plugin_settings_secret_name(&node.path);
        let full_key = agena_plugin_host::plugin_secret_full_key(&plugin_key, &secret_name);
        let existing = store.get_secret(&full_key).map_err(|error| {
            ApplicationError::internal(format!("failed to read plugin secret store: {error}"))
        })?;
        match get_json_at_path(submitted, &node.path) {
            None | Some(serde_json::Value::Null) => {
                if existing.is_some() {
                    store.delete_secret(&full_key).map_err(|error| {
                        ApplicationError::internal(format!(
                            "failed to delete plugin secret: {error}"
                        ))
                    })?;
                    secrets_changed = true;
                }
            }
            Some(serde_json::Value::String(text)) if text.is_empty() => {
                if existing.is_some() {
                    store.delete_secret(&full_key).map_err(|error| {
                        ApplicationError::internal(format!(
                            "failed to delete plugin secret: {error}"
                        ))
                    })?;
                    secrets_changed = true;
                }
            }
            Some(value) if agena_plugin_host::is_sentinel_value(value) => {
                // Keep existing stored secret untouched; never persist sentinel to config.
            }
            Some(value) => {
                let encoded = serde_json::to_string(value).map_err(|error| {
                    ApplicationError::internal(format!("failed to encode plugin secret: {error}"))
                })?;
                if existing.as_deref() != Some(encoded.as_str()) {
                    store.set_secret(&full_key, &encoded).map_err(|error| {
                        ApplicationError::internal(format!(
                            "failed to persist plugin secret: {error}"
                        ))
                    })?;
                    secrets_changed = true;
                }
            }
        }
        remove_json_at_path(&mut sanitized, &node.path);
    }
    Ok((sanitized, secrets_changed))
}

fn plugin_web_error(error: agena_plugin_host::PluginWebError) -> ApplicationError {
    use agena_plugin_host::PluginWebError;
    match error {
        PluginWebError::NotFound => {
            ApplicationError::not_found("The plugin page is no longer available.")
        }
        PluginWebError::StaleGeneration => {
            ApplicationError::conflict("The plugin changed. Reload this page before continuing.")
        }
        PluginWebError::Forbidden => {
            let error = agena_plugin_host::sdk::PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "The operation is not declared by this plugin page.",
            );
            ApplicationError::from_failure(*error.failure)
        }
        PluginWebError::InvalidInput(message) => ApplicationError::bad_request_with_diagnostic(
            "The plugin page request has an invalid session or operation context.",
            message,
        ),
        PluginWebError::Plugin(error) => {
            ApplicationError::from_failure_with_diagnostic(*error.failure, error.diagnostic.message)
        }
    }
}
