impl ScopedHostClient {
    fn stopped_error(&self) -> PluginError {
        PluginError::from_kind(
            crate::sdk::PluginErrorKind::HostUnavailable,
            format!(
                "plugin callback generation {} for `{}` is stopped or stale",
                self.effect_scope.generation(),
                self.plugin_id
            ),
        )
        .with_plugin(self.plugin_id.clone())
    }

    async fn run_callback<T>(
        &self,
        callback: impl std::future::Future<Output = crate::sdk::Result<T>>,
    ) -> crate::sdk::Result<T> {
        // Admit against the exact generation while publication of a successor
        // is excluded. The lease covers lock waits as well as the host call.
        let _lease = {
            let scopes = super::host_handle::recover_read(
                &self.handle.effect_scopes,
                "plugin effect scope registry",
            );
            if !scopes
                .get(&self.plugin_key)
                .is_some_and(|scope| std::sync::Arc::ptr_eq(scope, &self.effect_scope))
            {
                return Err(self.stopped_error());
            }
            self.effect_scope
                .lease()
                .map_err(|_| self.stopped_error())?
        };
        // Local registry methods read the task-local session just like runtime
        // calls do. Validate and attribute that context before either path can
        // observe it, including calls that never await the inner HostClient.
        let context = self.context()?;
        let stop = self.effect_scope.cancellation_token();
        self.handle
            .run_in_callback_effect_scope(
                self.effect_scope.clone(),
                host_api::run_in_isolated_host_callback_context(context, async {
                    // Dropping the host future on shutdown also releases callbacks
                    // that themselves requested a reload or scope disposal.
                    self.handle
                        .run_in_callback_completion(&self.context()?, async {
                            tokio::select! {
                                biased;
                                _ = stop.cancelled() => Err(self.stopped_error()),
                                result = callback => result,
                            }
                        })
                        .await
                }),
            )
            .await
    }

    fn context(&self) -> crate::sdk::Result<HostCallbackContext> {
        let mut context = host_api::current_host_callback_context().unwrap_or_default();
        context.plugin_id = Some(self.plugin_id.clone());
        self.handle
            .validated_callback_context(Some(self.plugin_id.clone()), Some(context))
    }
}

#[async_trait::async_trait]
impl HostClient for ScopedHostClient {
    async fn log(&self, level: LogLevel, message: String, fields: serde_json::Value) {
        let _ = self
            .run_callback(async {
                let context = self.context()?;
                let inner = self.handle.inner.read().await.clone();
                host_api::run_in_host_callback_context(context, inner.log(level, message, fields))
                    .await;
                Ok(())
            })
            .await;
    }

    async fn publish_event(&self, env: EventEnvelope) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.publish_event(env)).await
        })
        .await
    }

    async fn publish_activity(&self, activity: BackgroundActivity) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.publish_activity(activity),
            )
            .await
        })
        .await
    }

    async fn register_browser_controller(
        &self,
        controller: std::sync::Arc<dyn crate::sdk::browser::BrowserController>,
    ) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.register_browser_controller(controller),
            )
            .await
        })
        .await
    }

    async fn subscribe_events(&self, filter: EventFilter) -> crate::sdk::Result<EventSubscription> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.subscribe_events(filter))
                .await
        })
        .await
    }

    async fn unsubscribe_events(&self, subscription_id: String) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.unsubscribe_events(subscription_id),
            )
            .await
        })
        .await
    }

    async fn read_config(&self, path: Option<String>) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.read_config(path)).await
        })
        .await
    }

    async fn require_mcp_global_config_read(&self) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.require_mcp_global_config_read()),
            )
            .await
        })
        .await
    }

    async fn check_path_permission(
        &self,
        request: crate::sdk::host_api::PathPermissionQuery,
    ) -> crate::sdk::Result<crate::sdk::host_api::PermissionQuery> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.check_path_permission(request),
            )
            .await
        })
        .await
    }

    async fn check_network_permission(
        &self,
        target: String,
    ) -> crate::sdk::Result<crate::sdk::host_api::PermissionQuery> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.check_network_permission(target),
            )
            .await
        })
        .await
    }

    async fn check_resolved_network_permission(
        &self,
        original: String,
        resolved: String,
    ) -> crate::sdk::Result<crate::sdk::host_api::PermissionQuery> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.check_resolved_network_permission(original, resolved),
            )
            .await
        })
        .await
    }

    async fn require_path_permission(
        &self,
        request: crate::sdk::host_api::PathPermissionQuery,
    ) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.require_path_permission(request)),
            )
            .await
        })
        .await
    }

    async fn require_network_permission(&self, target: String) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.require_network_permission(target)),
            )
            .await
        })
        .await
    }

    async fn mcp_session_roots(&self) -> crate::sdk::Result<Option<Vec<std::path::PathBuf>>> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.mcp_session_roots()).await
        })
        .await
    }

    async fn require_pinned_http_permission(&self, target: String) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.require_pinned_http_permission(target)),
            )
            .await
        })
        .await
    }

    async fn request_config_reload(&self) -> crate::sdk::Result<HostConfigReloadRequestResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.request_config_reload())
                .await
        })
        .await
    }

    async fn config_reload_status(
        &self,
        request: HostConfigReloadStatusRequest,
    ) -> crate::sdk::Result<HostConfigReloadStatusResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.config_reload_status(request),
            )
            .await
        })
        .await
    }

    async fn invoke_tool(
        &self,
        tool: String,
        input: serde_json::Value,
    ) -> crate::sdk::Result<ToolInvokeOutput> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.invoke_tool(tool, input))
                .await
        })
        .await
    }

    async fn invoke_service(
        &self,
        req: crate::sdk::PluginServiceInvokeInput,
    ) -> crate::sdk::Result<crate::sdk::PluginServiceInvokeOutput> {
        self.run_callback(async {
            self.handle
                .invoke_service_for_plugin(&self.plugin_id, req, Some(self.context()?))
                .await
        })
        .await
    }

    async fn ask_user(&self, req: AskUserRequest) -> crate::sdk::Result<AskUserResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.ask_user(req)).await
        })
        .await
    }

    async fn companion_context(&self) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.companion_context()).await
        })
        .await
    }
    async fn companion_operation(
        &self,
        request: crate::sdk::host_api::CompanionRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.companion_operation(request),
            )
            .await
        })
        .await
    }

    async fn manage_integrations(
        &self,
        request: crate::sdk::host_api::IntegrationRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.manage_integrations(request),
            )
            .await
        })
        .await
    }

    async fn bot_context(&self) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.bot_context()).await
        })
        .await
    }
    async fn bot_operation(
        &self,
        request: crate::sdk::host_api::BotRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.bot_operation(request))
                .await
        })
        .await
    }
    async fn bot_profile_operation(
        &self,
        request: crate::sdk::host_api::BotProfileRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.bot_profile_operation(request),
            )
            .await
        })
        .await
    }
    async fn spawn_agent(&self, req: AgentSpawnRequest) -> crate::sdk::Result<AgentHandle> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.spawn_agent(req)).await
        })
        .await
    }

    async fn message_agent(
        &self,
        req: AgentMessageRequest,
    ) -> crate::sdk::Result<AgentMessageReceipt> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.message_agent(req)).await
        })
        .await
    }

    async fn wait_agent(&self, req: AgentWaitRequest) -> crate::sdk::Result<AgentWaitResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.wait_agent(req)).await
        })
        .await
    }

    async fn followup_agent(&self, req: AgentMessageRequest) -> crate::sdk::Result<AgentHandle> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.followup_agent(req)).await
        })
        .await
    }

    async fn cancel_agent(
        &self,
        req: AgentTargetRequest,
    ) -> crate::sdk::Result<AgentMessageReceipt> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.cancel_agent(req)).await
        })
        .await
    }

    async fn team_operation(
        &self,
        request: crate::sdk::host_api::AgentTeamOperation,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.team_operation(request))
                .await
        })
        .await
    }

    async fn list_tools(&self) -> crate::sdk::Result<Vec<ToolDescriptor>> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.list_tools()).await
        })
        .await
    }

    async fn get_context_status(
        &self,
        req: HostContextStatusRequest,
    ) -> crate::sdk::Result<HostContextStatusResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.get_context_status(req))
                .await
        })
        .await
    }

    async fn get_session(
        &self,
        req: crate::sdk::host_api::HostGetSessionRequest,
    ) -> crate::sdk::Result<crate::sdk::host_api::HostGetSessionResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.get_session(req)).await
        })
        .await
    }

    async fn search_session_transcript(
        &self,
        req: host_api::HostSessionSearchRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.search_session_transcript(req),
            )
            .await
        })
        .await
    }

    async fn read_session_transcript(
        &self,
        req: host_api::HostSessionReadRequest,
    ) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.read_session_transcript(req),
            )
            .await
        })
        .await
    }

    async fn rename_session(
        &self,
        req: crate::sdk::host_api::HostRenameSessionRequest,
    ) -> crate::sdk::Result<crate::sdk::host_api::HostRenameSessionResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.rename_session(req)).await
        })
        .await
    }

    async fn session_op(
        &self,
        op: crate::sdk::host_api::SessionOp,
    ) -> crate::sdk::Result<crate::sdk::host_api::SessionOpResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.session_op(op)).await
        })
        .await
    }

    async fn session_stream(
        &self,
        req: crate::sdk::host_api::HostSessionStreamRequest,
    ) -> crate::sdk::Result<EventSubscription> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.session_stream(req)).await
        })
        .await
    }

    async fn workspace_query(
        &self,
        req: crate::sdk::host_api::HostWorkspaceQueryRequest,
    ) -> crate::sdk::Result<crate::sdk::host_api::HostWorkspaceQueryResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.workspace_query(req))
                .await
        })
        .await
    }

    async fn builtin_provider_connection(
        &self,
    ) -> crate::sdk::Result<crate::sdk::host_api::BuiltinProviderConnection> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.builtin_provider_connection(),
            )
            .await
        })
        .await
    }

    async fn builtin_provider_models(&self) -> crate::sdk::Result<serde_json::Value> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.builtin_provider_models())
                .await
        })
        .await
    }

    async fn image_execute(
        &self,
        req: HostImageExecuteRequest,
    ) -> crate::sdk::Result<HostImageExecuteResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.image_execute(req)).await
        })
        .await
    }

    async fn register_command(
        &self,
        req: HostCommandRegisterRequest,
    ) -> crate::sdk::Result<HostCommandMutationResponse> {
        self.run_callback(async {
            self.handle
                .command_upsert_for_plugin(&self.plugin_id, req.command)
        })
        .await
    }

    async fn update_command(
        &self,
        req: HostCommandUpdateRequest,
    ) -> crate::sdk::Result<HostCommandMutationResponse> {
        self.run_callback(async {
            self.handle
                .command_upsert_for_plugin(&self.plugin_id, req.command)
        })
        .await
    }

    async fn remove_command(
        &self,
        req: HostCommandRemoveRequest,
    ) -> crate::sdk::Result<HostCommandMutationResponse> {
        self.run_callback(async {
            self.handle
                .command_remove_for_plugin(&self.plugin_id, &req.id)
        })
        .await
    }

    async fn register_tool(
        &self,
        req: HostToolRegisterRequest,
    ) -> crate::sdk::Result<HostToolMutationResponse> {
        self.run_callback(async {
            self.handle
                .tool_upsert_for_plugin(&self.plugin_id, req.tool)
        })
        .await
    }

    async fn update_tool(
        &self,
        req: HostToolUpdateRequest,
    ) -> crate::sdk::Result<HostToolMutationResponse> {
        self.run_callback(async {
            self.handle
                .tool_upsert_for_plugin(&self.plugin_id, req.tool)
        })
        .await
    }

    async fn remove_tool(
        &self,
        req: HostToolRemoveRequest,
    ) -> crate::sdk::Result<HostToolMutationResponse> {
        self.run_callback(async {
            self.handle
                .tool_remove_for_plugin(&self.plugin_id, &req.name, req.by_model_name)
        })
        .await
    }

    async fn list_registered_commands(
        &self,
    ) -> crate::sdk::Result<HostRegisteredCommandListResponse> {
        self.run_callback(async { self.handle.registered_command_list_response() })
            .await
    }

    async fn list_registered_tools(&self) -> crate::sdk::Result<HostRegisteredToolListResponse> {
        self.run_callback(async { self.handle.registered_tool_list_response() })
            .await
    }

    async fn list_plugins(&self) -> crate::sdk::Result<crate::sdk::HostPluginListResponse> {
        self.run_callback(async { Ok(self.handle.plugin_list_response()) })
            .await
    }

    async fn storage_get(
        &self,
        req: HostStorageGetRequest,
    ) -> crate::sdk::Result<HostStorageGetResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.storage_get(req)).await
        })
        .await
    }

    async fn storage_set(&self, req: HostStorageSetRequest) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.storage_set(req)).await
        })
        .await
    }

    async fn storage_delete(&self, req: HostStorageDeleteRequest) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.storage_delete(req)).await
        })
        .await
    }

    async fn storage_list(
        &self,
        req: HostStorageListRequest,
    ) -> crate::sdk::Result<HostStorageListResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.storage_list(req)).await
        })
        .await
    }

    async fn secret_get(
        &self,
        req: HostSecretGetRequest,
    ) -> crate::sdk::Result<HostSecretGetResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.secret_get(req)).await
        })
        .await
    }

    async fn secret_set(&self, req: HostSecretSetRequest) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.secret_set(req)).await
        })
        .await
    }

    async fn secret_delete(&self, req: HostSecretDeleteRequest) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.secret_delete(req)).await
        })
        .await
    }

    async fn secret_list(&self) -> crate::sdk::Result<HostSecretListResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.secret_list()).await
        })
        .await
    }

    async fn plugin_status_list(&self) -> crate::sdk::Result<HostPluginStatusListResponse> {
        self.run_callback(async { Ok(self.handle.plugin_status_list_response()) })
            .await
    }

    async fn plugin_status_get(
        &self,
        req: HostPluginStatusGetRequest,
    ) -> crate::sdk::Result<HostPluginStatusGetResponse> {
        self.run_callback(async { Ok(self.handle.plugin_status_get_response(&req.plugin_id)) })
            .await
    }

    async fn hook_list(&self) -> crate::sdk::Result<HostHookListResponse> {
        self.run_callback(async { Ok(self.handle.hook_list_response().await) })
            .await
    }

    async fn lsp_list_servers(&self) -> crate::sdk::Result<HostLspListServersResponse> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(self.context()?, inner.lsp_list_servers()).await
        })
        .await
    }

    async fn require_mcp_server_permission(
        &self,
        spec: crate::sdk::host_api::HostMcpServerSpec,
    ) -> crate::sdk::Result<()> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.require_mcp_server_permission(spec)),
            )
            .await
        })
        .await
    }

    async fn prepare_process_sandbox(
        &self,
        resources: crate::sdk::host_api::HostProcessResources,
    ) -> crate::sdk::Result<crate::sdk::host_api::HostPreparedProcessSandbox> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.prepare_process_sandbox(resources)),
            )
            .await
        })
        .await
    }

    async fn prepare_worker_sandbox(
        &self,
        resources: crate::sdk::host_api::HostProcessResources,
    ) -> crate::sdk::Result<crate::sdk::host_api::HostPreparedProcessSandbox> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                crate::sdk::permission_wait::waiting(inner.prepare_worker_sandbox(resources)),
            )
            .await
        })
        .await
    }

    async fn display_contribute(
        &self,
        req: HostDisplayContributeRequest,
    ) -> crate::sdk::Result<()> {
        self.run_callback(async { self.handle.display_contribute(&self.plugin_id, req) })
            .await
    }

    async fn display_remove(
        &self,
        req: HostDisplayRemoveRequest,
    ) -> crate::sdk::Result<HostDisplayRemoveResponse> {
        self.run_callback(async {
            let removed = self
                .handle
                .display_remove(&self.plugin_id, &req.contribution_id);
            Ok(HostDisplayRemoveResponse { removed })
        })
        .await
    }

    async fn notify(&self, req: PluginNotifyRequest) -> crate::sdk::Result<()> {
        self.run_callback(async {
            self.handle.push_host_notification(&self.plugin_id, req);
            Ok(())
        })
        .await
    }

    async fn ui_theme_register(&self, req: HostThemeRegisterRequest) -> crate::sdk::Result<()> {
        self.run_callback(async { self.handle.theme_register(&self.plugin_id, req) })
            .await
    }

    async fn ui_theme_list(&self) -> crate::sdk::Result<HostThemeListResponse> {
        self.run_callback(async { Ok(self.handle.theme_list_response()) })
            .await
    }

    async fn mcp_elicitation(
        &self,
        server: &str,
        request: agena_domain::mcp_elicitation::McpElicitation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> crate::sdk::Result<agena_domain::mcp_elicitation::McpElicitationReply> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.mcp_elicitation(server, request, cancellation),
            )
            .await
        })
        .await
    }

    async fn mcp_sampling(
        &self,
        server: &str,
        request: agena_domain::mcp_sampling::McpSamplingRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> crate::sdk::Result<Option<agena_domain::mcp_sampling::McpSamplingReply>> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.mcp_sampling(server, request, cancellation),
            )
            .await
        })
        .await
    }

    async fn call_mcp_app_view_tool(
        &self,
        target: uuid::Uuid,
        arguments: serde_json::Map<String, serde_json::Value>,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> crate::sdk::Result<agena_domain::mcp_app_tools::McpAppToolResult> {
        self.run_callback(async {
            let inner = self.handle.inner.read().await.clone();
            host_api::run_in_host_callback_context(
                self.context()?,
                inner.call_mcp_app_view_tool(target, arguments, cancellation),
            )
            .await
        })
        .await
    }

    async fn ui_theme_remove(
        &self,
        req: HostThemeRemoveRequest,
    ) -> crate::sdk::Result<HostThemeRemoveResponse> {
        self.run_callback(async {
            let removed = self.handle.theme_remove(&self.plugin_id, &req.id);
            Ok(HostThemeRemoveResponse { removed })
        })
        .await
    }
}
use super::{
    AgentHandle, AgentMessageReceipt, AgentMessageRequest, AgentSpawnRequest, AgentTargetRequest,
    AgentWaitRequest, AgentWaitResponse, AskUserRequest, AskUserResponse, EventEnvelope,
    EventFilter, EventSubscription, HostCallbackContext, HostClient, HostCommandMutationResponse,
    HostCommandRegisterRequest, HostCommandRemoveRequest, HostCommandUpdateRequest,
    HostConfigReloadRequestResponse, HostConfigReloadStatusRequest, HostConfigReloadStatusResponse,
    HostContextStatusRequest, HostContextStatusResponse, HostDisplayContributeRequest,
    HostDisplayRemoveRequest, HostDisplayRemoveResponse, HostHookListResponse,
    HostImageExecuteRequest, HostImageExecuteResponse, HostLspListServersResponse,
    HostPluginStatusGetRequest, HostPluginStatusGetResponse, HostPluginStatusListResponse,
    HostRegisteredCommandListResponse, HostRegisteredToolListResponse, HostSecretDeleteRequest,
    HostSecretGetRequest, HostSecretGetResponse, HostSecretListResponse, HostSecretSetRequest,
    HostStorageDeleteRequest, HostStorageGetRequest, HostStorageGetResponse,
    HostStorageListRequest, HostStorageListResponse, HostStorageSetRequest, HostThemeListResponse,
    HostThemeRegisterRequest, HostThemeRemoveRequest, HostThemeRemoveResponse,
    HostToolMutationResponse, HostToolRegisterRequest, HostToolRemoveRequest,
    HostToolUpdateRequest, LogLevel, PluginError, PluginNotifyRequest, ScopedHostClient,
    ToolDescriptor, ToolInvokeOutput,
    host_api::{self, BackgroundActivity},
};
