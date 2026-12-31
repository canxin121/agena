static BUILTIN_BLOCKING_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

impl ToolExecutor {
    /// Native async shell preparation, including environment and command
    /// policy hooks.
    pub fn prepare_shell_invocation<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        session_id: i64,
        call_id: i64,
    ) -> BoxFuture<'a, Result<(ToolInvocation, Option<PreparedShellCommand>), ToolError>> {
        Box::pin(self.prepare_shell_invocation_impl(invocation, session_id, call_id))
    }

    async fn prepare_shell_invocation_impl(
        &self,
        invocation: &ToolInvocation,
        session_id: i64,
        call_id: i64,
    ) -> Result<(ToolInvocation, Option<PreparedShellCommand>), ToolError> {
        let Some(resolution) = self.invocation_definition(invocation) else {
            return Ok((invocation.clone(), None));
        };
        self.require_plugin_enabled(&resolution)?;
        let Some(payload) =
            ToolPayloadInput::from_executor_backed_invocation(&resolution, invocation)
        else {
            return Ok((invocation.clone(), None));
        };
        let payload = payload.map_err(|error| ToolError::invalid_input_error(&error))?;
        let process_input = match payload {
            ToolPayloadInput::Shell(input) => input
                .launch_command()
                .map(|(shell, command)| (shell, command.clone())),
            _ => None,
        };
        let Some((shell, process_input)) = process_input else {
            return Ok((invocation.clone(), None));
        };
        let (prepared_shell, changed) = crate::tool::shell_tools::prepare_command_async(
            self,
            &process_input,
            (Some(session_id), Some(call_id)),
            shell,
            &resolution.canonical_name(),
        )
        .await?;
        if !changed {
            return Ok((invocation.clone(), Some(prepared_shell)));
        }
        // Rewrite the command and cwd, preserving the launch tool's exact schema
        // and all terminal options. Preparation and permission hooks run once.
        let mut input_value = serde_json::Value::from(invocation.input.clone());
        input_value["command"] = serde_json::Value::String(prepared_shell.command.clone());
        input_value["workdir"] =
            serde_json::Value::String(prepared_shell.cwd.path().to_string_lossy().into_owned());
        let input = StructuredObject::try_from(input_value).map_err(ToolError::invalid_input)?;
        Ok((
            ToolInvocation {
                name: invocation.name.clone(),
                plugin_name: invocation.plugin_name.clone(),
                input,
            },
            Some(prepared_shell),
        ))
    }

    /// Prepare an invocation while awaiting all plugin hooks on the owning
    /// Tokio runtime.
    pub fn prepare_invocation<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        session_id: i64,
        call_id: i64,
    ) -> BoxFuture<'a, Result<PreparedToolInvocation, ToolError>> {
        Box::pin(self.prepare_invocation_impl(invocation, session_id, call_id))
    }

    async fn prepare_invocation_impl(
        &self,
        invocation: &ToolInvocation,
        session_id: i64,
        call_id: i64,
    ) -> Result<PreparedToolInvocation, ToolError> {
        self.ensure_not_cancelled()?;
        self.verify_channel_access().await?;
        let model_tool_name = invocation_name(invocation).to_owned();
        let definition = self.invocation_definition(invocation);
        if self.channel_authority.is_some()
            || self
                .conversation
                .as_ref()
                .is_some_and(|context| context.is_read_only())
        {
            // Reject channel and read-only capability violations before any
            // plugin tool-before hook or shell preparation sees the request.
            self.authorize_invocation(invocation)?;
        }
        let Some(definition) = definition else {
            let mut prepared_invocation = invocation.clone();
            prepared_invocation.plugin_name = Some("custom".into());
            return Ok(PreparedToolInvocation {
                invocation: prepared_invocation,
                title_override: None,
                metadata: Default::default(),
            });
        };
        self.require_plugin_enabled(&definition)?;
        let plugin_name = definition.plugin_full_name();
        self.check_cloud_tool_adapter(&definition.canonical_name())?;
        let input_json = invocation_input_json(invocation)?;
        let input_value: serde_json::Value =
            serde_json::from_str(&input_json).map_err(|e| ToolError::invalid_input_error(&e))?;
        let effective_tags = invocation_effective_tags(&definition, invocation);
        let hooked = self
            .plugins
            .dispatch_tool_before(
                PluginToolBeforeInput {
                    tool: definition.tool_key().clone(),
                    session_id,
                    call_id,
                    workspace_root: self.workspace_root.to_string_lossy().to_string(),
                    tags: effective_tags,
                    input: input_value,
                    title_override: None,
                    metadata: Default::default(),
                },
                self.cancellation_token.clone(),
            )
            .await
            .map_err(|err| self.plugin_error_or_cancelled(err))?;

        let mut validated_input = hooked.input;
        if let Err(original_err) = definition.validate_input(&validated_input) {
            let schema = definition.input_schema();
            if let Some(repaired) =
                crate::tool::input_repair::repair_tool_input_against_schema(&schema, &validated_input)
                && definition.validate_input(&repaired).is_ok()
            {
                validated_input = repaired;
            } else {
                return Err(ToolError::invalid_input(original_err));
            }
        }
        let input_json = serde_json::to_string(&validated_input)
            .map_err(|e| ToolError::invalid_input_error(&e))?;
        let mut prepared_invocation =
            parse_invocation_from_json(model_tool_name.as_str(), input_json.as_str())?;
        prepared_invocation.plugin_name = Some(plugin_name);

        Ok(PreparedToolInvocation {
            invocation: prepared_invocation,
            title_override: hooked.title_override,
            metadata: hooked.metadata.into_iter().collect(),
        })
    }

    /// Permission preflight for one invocation.
    ///
    /// The host's own tools are authorized here, including their path and
    /// network arguments. A plugin that performs its own I/O is responsible for
    /// asking the host before it touches anything (see
    /// `HostClient::check_path_permission`); the host no longer extracts path
    /// or network effects from plugin declarations, because there are none.
    pub async fn collect_permission_checks_for_invocation_in_session(
        &self,
        invocation: &ToolInvocation,
        _session_id: Option<i64>,
    ) -> Result<Vec<ToolPermissionCheck>, ToolError> {
        self.collect_permission_checks_for_prepared_invocation(invocation, None)
            .await
    }

    /// Collects all permission checks required to authorize a prepared tool invocation.
    pub async fn collect_permission_checks_for_prepared_invocation(
        &self,
        invocation: &ToolInvocation,
        shell: Option<&PreparedShellCommand>,
    ) -> Result<Vec<ToolPermissionCheck>, ToolError> {
        self.ensure_not_cancelled()?;
        self.verify_channel_access().await?;
        let (tool_name, decision) = self.authorize_invocation(invocation)?;
        let command = shell_command_from_invocation(invocation);
        let tags = self
            .invocation_definition(invocation)
            .map(|definition| definition.effective_tags())
            .unwrap_or_default();
        let action = crate::permission::tool_action(
            tool_name.as_str(),
            command.as_deref(),
            &tags,
            Some(&self.principal.tool_policy),
        );
        let mut checks = vec![ToolPermissionCheck { action, decision }];

        if let Some(resolution) = self.invocation_definition(invocation) {
            let owned = invocation.clone();
            let shell_cwd = shell.map(|shell| shell.cwd.clone());
            let (effects, plan) = self
                .run_permission_preflight(move |executor| {
                    let mut effects = Vec::new();
                    let plan = executor.collect_builtin_effect_checks(
                        &mut effects,
                        &resolution,
                        &owned,
                        shell_cwd.as_ref(),
                    )?;
                    if let Some(inspector) = &executor.permission_inspector {
                        effects.extend(inspector.additional_checks(&owned, &executor.principal)?);
                    }
                    Ok((effects, plan))
                })
                .await?;
            if let Some(prepared) = &self.invocation_preflight {
                *prepared.lock() = Some((invocation.clone(), plan));
            }
            checks.extend(effects);
        }

        Ok(checks)
    }

    /// Describe the source before starting execution, so its stable reference
    /// can be committed on the Part before a process produces its first byte.
    pub fn streaming_content_kind(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<Option<agena_domain::ContentKind>, ToolError> {
        let resolution = self
            .invocation_definition(invocation)
            .ok_or_else(|| self.unknown_tool_error(invocation.name.as_str()))?;
        if let Some(payload) =
            ToolPayloadInput::from_executor_backed_invocation(&resolution, invocation)
        {
            let payload = payload.map_err(|error| ToolError::invalid_input_error(&error))?;
            return Ok(match payload {
                ToolPayloadInput::Shell(crate::part::ShellToolInput::Exec { .. }) => {
                    Some(agena_domain::ContentKind::Log)
                }
                // Managed launches commit activity-owned sources themselves.
                // Opening an attempt source here would create an empty second
                // capture with the wrong parent lifetime.
                _ => None,
            });
        }
        Ok(matches!(
            self.invocation_streaming_mode(invocation),
            Some(SdkToolStreamingMode::Streaming)
        )
        .then_some(agena_domain::ContentKind::Document))
    }

    /// Executes a tool invocation using an optional pre-validated `PreparedShellCommand`, returning full output and view details.
    pub async fn execute_invocation_detailed_with_prepared_shell(
        &self,
        invocation: &ToolInvocation,
        session_id: i64,
        call_id: i64,
        prepared_shell_command: Option<PreparedShellCommand>,
    ) -> Result<ToolInvocationExecution, ToolError> {
        self.execute_invocation_detailed_with_launch_provenance(
            invocation,
            session_id,
            call_id,
            prepared_shell_command,
            None,
        )
        .await
    }

    /// Execute a tool with the exact assistant receipt that owns any durable
    /// child work it creates. Only model-originated tool paths provide this;
    /// host/application calls deliberately remain provenance-free.
    pub async fn execute_invocation_detailed_with_launch_provenance(
        &self,
        invocation: &ToolInvocation,
        session_id: i64,
        call_id: i64,
        prepared_shell_command: Option<PreparedShellCommand>,
        launch_provenance: Option<agena_scheduler::ScheduledJobLaunchProvenance>,
    ) -> Result<ToolInvocationExecution, ToolError> {
        self.execute_invocation(
            invocation,
            crate::tool::ToolRuntimeContext {
                session_id: (session_id > 0).then_some(session_id),
                acp_scope: false,
                call_id: (call_id >= 0).then_some(call_id),
                prepared_shell_command,
                launch_provenance,
                output: None,
                tool: None,
            },
        )
        .await
    }

    /// One execution lifecycle. A tool may emit zero or many intermediate
    /// events; both cases return one final outcome through this future.
    pub fn execute_invocation<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        context: crate::tool::ToolRuntimeContext,
    ) -> BoxFuture<'a, Result<ToolInvocationExecution, ToolError>> {
        Box::pin(self.execute_invocation_boxed(invocation, context))
    }

    async fn execute_invocation_boxed(
        &self,
        invocation: &ToolInvocation,
        context: crate::tool::ToolRuntimeContext,
    ) -> Result<ToolInvocationExecution, ToolError> {
        // Bare host callers get the same immutable view that session callers
        // capture before model dispatch. Every subsequent lookup uses this view.
        let mut executor = self.clone().with_sandbox_enabled(self.sandbox_enabled());
        if executor.definition_catalog.is_none() {
            executor.definition_catalog = Some(Arc::new(super::FrozenToolCatalog::new(
                executor
                    .registered_tools_with_definition_overrides_async()
                    .await,
            )));
        }
        let writer = context.output.clone();
        let mut callback_context =
            agena_plugin_host::sdk::host_api::current_host_callback_context().unwrap_or_default();
        callback_context.sandbox_enabled = Some(executor.sandbox_enabled());
        callback_context.caller = executor
            .channel_authority
            .as_ref()
            .map(agena_plugin_host::sdk::CallerIdentity::from);
        let mut result = agena_process::sandbox::scope_enabled(
            executor.sandbox_enabled(),
            agena_plugin_host::sdk::host_api::run_in_isolated_host_callback_context(
                callback_context,
                Box::pin(executor.execute_invocation_inner(invocation, context)),
            ),
        )
        .await;
        if let Some(error) = writer.and_then(|output| output.capture_diagnostic())
            && let Ok(execution) = &mut result
        {
            execution
                .view
                .metadata
                .insert("output_capture_error".into(), error);
            execution
                .view
                .metadata
                .insert("output_capture_state".into(), "interrupted".into());
        }

        result
    }

    async fn acquire_builtin_worker(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'static>, ToolError> {
        let admission = BUILTIN_BLOCKING_WORKERS.acquire();
        let result = match self.cancellation_token() {
            Some(cancel) => tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ToolError::Cancelled),
                permit = admission => permit,
            },
            None => admission.await,
        };
        result.map_err(|_| ToolError::plugin("builtin worker pool is unavailable"))
    }

    async fn execute_invocation_inner(
        &self,
        invocation: &ToolInvocation,
        context: crate::tool::ToolRuntimeContext,
    ) -> Result<ToolInvocationExecution, ToolError> {
        let session_id = context.session_id.unwrap_or(-1);
        let call_id = context.call_id.unwrap_or(-1);
        let output = context.output.clone();
        self.ensure_not_cancelled()?;
        self.verify_channel_access().await?;
        let plugin_invocation = PluginInvocation::from_tool_invocation(invocation);
        let tool_name = plugin_invocation_name(&plugin_invocation);
        tracing::debug!(session_id, call_id, tool = tool_name.as_str(), "tool.call");
        let resolution = self
            .invocation_definition(invocation)
            .ok_or_else(|| self.unknown_tool_error(plugin_invocation.tool_name.as_str()))?;
        self.require_plugin_enabled(&resolution)?;

        resolution
            .validate_input(&serde_json::Value::from(invocation.input.clone()))
            .map_err(ToolError::invalid_input)?;

        self.check_cloud_tool_adapter(&resolution.canonical_name())?;
        let cached = self.invocation_preflight.as_ref().and_then(|slot| {
            let mut slot = slot.lock();
            if slot
                .as_ref()
                .is_some_and(|(prepared, _)| prepared == invocation)
            {
                slot.take().map(|(_, plan)| plan)
            } else {
                None
            }
        });
        let plan = match cached {
            Some(plan) => plan,
            None if self.is_global()
                || crate::sandbox_worker::file_operation(&resolution).is_some() =>
            {
                let definition = resolution.clone();
                let invocation = invocation.clone();
                let shell_cwd = context
                    .prepared_shell_command
                    .as_ref()
                    .map(|shell| shell.cwd.clone());
                self.run_permission_preflight(move |executor| {
                    executor.collect_builtin_effect_checks(
                        &mut Vec::new(),
                        &definition,
                        &invocation,
                        shell_cwd.as_ref(),
                    )
                })
                .await?
            }
            None => None,
        };
        let mut plan = plan;
        if plan
            .as_ref()
            .is_some_and(|plan| plan.operation == "read_media")
        {
            let input = crate::part::ReadMediaInput::parse_input(
                resolved_plugin_invocation_input_value(&resolution, &plugin_invocation),
            )
            .map_err(|error| self.plugin_error_or_cancelled(error))?;
            let execution: ToolInvocationExecution = crate::tool::read_media::execute(
                self,
                input,
                plan.take().expect("bound media plan"),
            )
            .await?
            .into();
            let payload = serde_json::Value::from(execution.output.payload.clone());
            return self
                .finalize_execution_async(
                    invocation,
                    session_id,
                    "agena.fs.read_media",
                    call_id,
                    execution,
                    Some(&payload),
                )
                .await;
        }

        if let Some(mut plan) = plan
            && (self.sandbox_enabled()
                || matches!(
                    plan.operation.as_str(),
                    "read" | "glob" | "grep" | "apply_patch" | "fs.write" | "fs.replace"
                ))
        {
            let mutation = !plan.writes.is_empty();
            let execution = if self.sandbox_enabled()
                || matches!(plan.operation.as_str(), "fs.write" | "fs.replace")
            {
                crate::sandbox_worker::execute(self, plan).await?
            } else {
                let cancel = self.cancellation_token().map_or_else(
                    tokio_util::sync::CancellationToken::new,
                    tokio_util::sync::CancellationToken::child_token,
                );
                let _cancel_on_drop = cancel.clone().drop_guard();
                let executor = self.clone().with_cancellation_token(Some(cancel));
                let invocation = invocation.clone();
                let resolution = resolution.clone();
                let permit = self.acquire_builtin_worker().await?;
                let worker = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    plan.authorize(&executor)?;
                    let execution = if let Some(ops) = plan.patch {
                        crate::tool::apply_patch::execute_bound(
                            &executor,
                            ops,
                            plan.labels,
                            plan.capabilities,
                        )
                        .and_then(crate::tool::orchestrator::render_patch)?
                    } else {
                        let input = ToolPayloadInput::from_executor_backed_invocation(
                            &resolution,
                            &invocation,
                        )
                        .ok_or_else(|| ToolError::invalid_input("missing bound read payload"))?
                        .map_err(|error| ToolError::invalid_input_error(&error))?;
                        let path = &plan.reads[0];
                        match input {
                            ToolPayloadInput::Read(input) => crate::tool::read::execute_at(
                                &executor,
                                &input,
                                path,
                                plan.capabilities.get(path),
                            )?,
                            ToolPayloadInput::Glob(input) => {
                                crate::tool::glob::execute_at(&executor, &input, path)?
                            }
                            ToolPayloadInput::Grep(input) => {
                                crate::tool::grep::execute_at(&executor, &input, path)?
                            }
                            _ => {
                                return Err(ToolError::invalid_input(
                                    "unexpected bound filesystem tool",
                                ));
                            }
                        }
                    };
                    Ok::<ToolInvocationExecution, ToolError>(execution.into())
                });
                let _abort = agena_async::AbortOnDrop::new(&worker);
                worker.await.map_err(|error| {
                    ToolError::plugin(format!("filesystem tool worker failed: {error}"))
                })??
            };
            if !mutation {
                self.ensure_not_cancelled()?;
                self.verify_channel_access().await?;
            }
            let payload = serde_json::Value::from(execution.output.payload.clone());
            return self
                .finalize_execution_async(
                    invocation,
                    session_id,
                    resolution.canonical_name().as_str(),
                    call_id,
                    execution,
                    Some(&payload),
                )
                .await;
        }

        if let Some(payload) =
            ToolPayloadInput::from_executor_backed_invocation(&resolution, invocation)
        {
            let payload = payload.map_err(|error| ToolError::invalid_input_error(&error))?;
            // Each built-in branch can carry a large async state machine. Keep
            // that state on the heap so an ordinary plugin call does not poll
            // through the combined stack frame of every built-in tool.
            let execution = Box::pin(async move {
                let execution = match payload {
                    ToolPayloadInput::Shell(input) => {
                        crate::tool::shell_tool::execute_async(self, &input, context).await?
                    }
                    ToolPayloadInput::CronCreate(input) => {
                        crate::tool::cron::execute_create_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronList(input) => {
                        crate::tool::cron::execute_list_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronDelete(input) => {
                        crate::tool::cron::execute_delete_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronUpdate(input) => {
                        crate::tool::cron::execute_update_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronPause(input) => {
                        crate::tool::cron::execute_pause_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronResume(input) => {
                        crate::tool::cron::execute_resume_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::CronHistory(input) => {
                        crate::tool::cron::execute_history_async(self, &input, &context).await?
                    }
                    ToolPayloadInput::LspStart(input) => {
                        crate::tool::lsp::execute_start_async(self, &input).await?
                    }
                    ToolPayloadInput::LspStop(input) => {
                        crate::tool::lsp::execute_stop_async(self, &input).await?
                    }
                    ToolPayloadInput::LspDefinition(input) => {
                        crate::tool::lsp::execute_definition_async(self, &input).await?
                    }
                    ToolPayloadInput::LspReferences(input) => {
                        crate::tool::lsp::execute_references_async(self, &input).await?
                    }
                    ToolPayloadInput::LspHover(input) => {
                        crate::tool::lsp::execute_hover_async(self, &input).await?
                    }
                    ToolPayloadInput::LspDiagnostics(input) => {
                        crate::tool::lsp::execute_diagnostics_async(self, &input).await?
                    }
                    ToolPayloadInput::LspImplementation(input) => {
                        crate::tool::lsp::execute_implementation_async(self, &input).await?
                    }
                    ToolPayloadInput::LspSymbols(input) => {
                        crate::tool::lsp::execute_symbols_async(self, &input).await?
                    }
                    ToolPayloadInput::LspDiagnosticsMany(input) => {
                        crate::tool::lsp::execute_diagnostics_many_async(self, &input).await?
                    }
                    payload => {
                        let payload_name = payload.tool_name();
                        let mut input = serde_json::to_value(payload)
                            .map_err(|error| ToolError::invalid_input_error(&error))?;
                        if let Some(input) = input.as_object_mut() {
                            input.remove("tool");
                        }
                        let executor = self.clone();
                        let worker_permit = self.acquire_builtin_worker().await?;
                        tokio::task::spawn_blocking(move || {
                            let _worker_permit = worker_permit;
                            crate::tool::orchestrator::execute_tool(
                                &executor,
                                payload_name,
                                input,
                                context,
                            )
                        })
                        .await
                        .map_err(|error| {
                            ToolError::plugin(format!(
                                "builtin tool worker failed before completion: {error}"
                            ))
                        })??
                    }
                };
                Ok::<_, ToolError>(execution)
            })
            .await?;
            if !execution.view.metadata.contains_key("input_acknowledged") {
                self.ensure_not_cancelled()?;
                self.verify_channel_access().await?;
            }
            let execution: ToolInvocationExecution = execution.into();
            let payload = serde_json::Value::from(execution.output.payload.clone());
            return self
                .finalize_execution_async(
                    invocation,
                    session_id,
                    resolution.canonical_name().as_str(),
                    call_id,
                    execution,
                    Some(&payload),
                )
                .await;
        }

        if matches!(
            self.invocation_streaming_mode(invocation),
            Some(SdkToolStreamingMode::Streaming)
        ) {
            let invoke = self.plugins.invoke_tool_stream(
                &resolution,
                PluginToolInvokeInput {
                    tool_name: resolution.tool_name().to_string(),
                    session_id,
                    call_id,
                    workspace_root: self.workspace_root.to_string_lossy().to_string(),
                    caller: self
                        .channel_authority
                        .as_ref()
                        .map(agena_plugin_host::sdk::CallerIdentity::from),
                    input: resolved_plugin_invocation_input_value(&resolution, &plugin_invocation),
                },
            );
            let mut stream = match self.cancellation_token.as_ref() {
                Some(token) => tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(ToolError::Cancelled),
                    result = invoke => result,
                },
                None => invoke.await,
            }
            .map_err(|error| self.plugin_error_or_cancelled(error))?;
            let mut open = true;
            let end = loop {
                tokio::select! {
                    biased;
                    _ = async {
                        match self.cancellation_token.as_ref() {
                            Some(token) => token.cancelled().await,
                            None => std::future::pending::<()>().await,
                        }
                    } => return Err(ToolError::Cancelled),
                    end = &mut stream.end => break end,
                    chunk = stream.chunks.recv(), if open => {
                        match chunk {
                            Some(chunk) => Self::capture_tool_chunk(output.as_ref(), chunk).await?,
                            None => open = false,
                        }
                    },
                }
            };
            // The end channel can win while earlier records are queued. The
            // host serializes delivery before end, so drain before sealing.
            stream.chunks.close();
            while let Ok(chunk) = stream.chunks.try_recv() {
                Self::capture_tool_chunk(output.as_ref(), chunk).await?;
            }
            let end = end
                .map_err(|error| {
                    ToolError::plugin(format!("tool stream lost its terminal result: {error}"))
                })?
                .map_err(|error| self.plugin_error_or_cancelled(error))?;
            let output = ToolOutput::from_json_payload(end.payload.as_ref()).map_err(|error| {
                ToolError::from_plugin_error(agena_plugin_host::schema::output_contract_error(
                    error,
                ))
            })?;
            return self
                .finalize_execution_async(
                    invocation,
                    session_id,
                    resolution.canonical_name().as_str(),
                    call_id,
                    ToolInvocationExecution {
                        apply_patch: apply_patch_execution_from_tool_output(&output),
                        output,
                        view: ToolExecutionView {
                            title: end.title,
                            summary: end.summary,
                            output_text: end.output_text,
                            metadata: end.metadata.into_iter().collect(),
                            attachments: end.attachments,
                        },
                    },
                    end.payload.as_ref(),
                )
                .await;
        }

        let response = Box::pin(
            self.plugins.invoke_tool(
                &resolution,
                PluginToolInvokeInput {
                    tool_name: resolution.tool_name().to_string(),
                    session_id,
                    call_id,
                    workspace_root: self.workspace_root.to_string_lossy().to_string(),
                    caller: self
                        .channel_authority
                        .as_ref()
                        .map(agena_plugin_host::sdk::CallerIdentity::from),
                    input: resolved_plugin_invocation_input_value(&resolution, &plugin_invocation),
                },
                self.cancellation_token.clone(),
            ),
        )
        .await
        .map_err(|err| self.plugin_error_or_cancelled(err))?;
        self.ensure_not_cancelled()?;
        self.verify_channel_access().await?;

        let view = ToolExecutionView {
            title: response.title.clone(),
            summary: response.summary.clone(),
            output_text: response.output_text.clone(),
            metadata: response.metadata.into_iter().collect(),
            attachments: response.attachments,
        };
        let output = ToolOutput::from_json_payload(response.payload.as_ref()).map_err(|error| {
            ToolError::from_plugin_error(agena_plugin_host::schema::output_contract_error(error))
        })?;
        let execution = ToolInvocationExecution {
            output: output.clone(),
            view,
            apply_patch: apply_patch_execution_from_tool_output(&output),
        };
        Box::pin(self.finalize_execution_async(
            invocation,
            session_id,
            resolution.canonical_name().as_str(),
            call_id,
            execution,
            response.payload.as_ref(),
        ))
        .await
    }

    async fn capture_tool_chunk(
        output: Option<&crate::tool::ToolOutputStreams>,
        chunk: agena_plugin_host::sdk::ToolStreamChunk,
    ) -> Result<(), ToolError> {
        if let Some(output) = output {
            let bytes = chunk.payload.byte_len();
            let kind = chunk.payload.kind();
            if let Err(error) = output.append(chunk.payload).await {
                output.record_loss(kind, bytes, &error.to_string());
            }
        }
        Ok(())
    }

    /// Executes a tool invocation end to end, running hooks, dispatch, and presentation formatting.
    pub async fn execute_invocation_detailed(
        &self,
        invocation: &ToolInvocation,
        session_id: i64,
        call_id: i64,
    ) -> Result<ToolInvocationExecution, ToolError> {
        self.execute_invocation_detailed_with_prepared_shell(invocation, session_id, call_id, None)
            .await
    }
}
use agena_domain::{PluginInvocation, StructuredObject};
use std::sync::Arc;

use super::{
    PluginToolBeforeInput, PluginToolInvokeInput, PreparedShellCommand, PreparedToolInvocation,
    SdkToolStreamingMode, ToolError, ToolExecutionView, ToolExecutor, ToolInvocation,
    ToolInvocationExecution, ToolOutput, ToolPayloadInput, ToolPermissionCheck,
    apply_patch_execution_from_tool_output, invocation_effective_tags, invocation_input_json,
    invocation_name, parse_invocation_from_json, plugin_invocation_name,
    resolved_plugin_invocation_input_value, shell_command_from_invocation,
};
