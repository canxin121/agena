//! Configuration, settings layers, plugins, MCP server control, memory, and operator tools.

use super::AgenaClient;
use crate::error::ClientError;

impl AgenaClient {
    /// Fetches the settings contract, defaults, configured, and effective values for a plugin.
    pub async fn plugin_settings(&self, plugin_id: &str) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("settings");
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Replaces the persisted settings value for a plugin.
    pub async fn update_plugin_settings(
        &self,
        plugin_id: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("settings");
        let body = serde_json::json!({ "value": value });
        let response = self
            .send_request(reqwest::Method::PUT, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Read the live control-plane projection for Agena's own HTTP MCP
    /// server. The response is deliberately kept as JSON until the public API
    /// crate grows a shared MCP-control resource; this endpoint is server
    /// specific and never contains password hashes or OAuth tokens.
    pub async fn mcp_server_control(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/server/mcp").await
    }

    /// Update the live MCP surface. `public_url == None` leaves the current
    /// URL unchanged; `Some(None)` clears it; `Some(Some(url))` sets it.
    pub async fn update_mcp_server_control(
        &self,
        enabled: bool,
        public_url: Option<Option<String>>,
    ) -> Result<serde_json::Value, ClientError> {
        let mut body = serde_json::Map::new();
        body.insert("enabled".to_owned(), serde_json::Value::Bool(enabled));
        if let Some(public_url) = public_url {
            body.insert("publicUrl".to_owned(), serde_json::to_value(public_url)?);
        }
        self.put_json("/api/v1/server/mcp", serde_json::Value::Object(body))
            .await
    }

    /// Configure one Agena address for both the MCP resource and OAuth issuer.
    /// `None` clears the configured address and uses the listener-local URL.
    pub async fn set_mcp_server_url(
        &self,
        server_url: Option<String>,
    ) -> Result<serde_json::Value, ClientError> {
        self.put_json(
            "/api/v1/server/mcp",
            serde_json::json!({"serverUrl": server_url}),
        )
        .await
    }

    /// Configure the stable OAuth authorization-server issuer. `None` clears
    /// the explicit issuer so the server derives it from the configured public
    /// MCP resource, never from request Host/forwarded headers.
    pub async fn set_mcp_server_oauth_issuer_url(
        &self,
        oauth_issuer_url: Option<String>,
    ) -> Result<serde_json::Value, ClientError> {
        self.put_json(
            "/api/v1/server/mcp",
            serde_json::json!({"oauthIssuerUrl": oauth_issuer_url}),
        )
        .await
    }

    /// Read the server-owned plugin runtime status. The plugin runtime's
    /// detailed host DTOs have not yet moved into `agena-api`, so this SDK
    /// method preserves the public REST JSON without depending on the host
    /// implementation crate.
    pub async fn plugin_statuses(
        &self,
    ) -> Result<agena_api::resource::PluginListResponse, ClientError> {
        self.get_json("/api/v1/plugins").await
    }

    /// Fetch the neutral plugin operation catalog plus terminal decorations.
    pub async fn plugin_surface_catalog(
        &self,
    ) -> Result<agena_api::resource::PluginSurfaceCatalogResponse, ClientError> {
        self.get_json("/api/v1/plugins/surface").await
    }

    /// Fetch the unified live plugin architecture catalog: resolved profiles,
    /// dependency/service graph, reload decisions, effect ownership, typed
    /// pipeline handlers, and scoped registrations.
    pub async fn plugin_architecture_catalog(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/plugins/architecture").await
    }

    /// Fetches detailed manifest, capability, and service inspection data for a plugin.
    pub async fn plugin_inspect(
        &self,
        plugin_id: &str,
    ) -> Result<agena_api::resource::PluginInspectResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id);
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetches recent log records emitted by a plugin.
    pub async fn plugin_logs(
        &self,
        plugin_id: &str,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Result<agena_api::resource::PluginLogListResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("logs");
        {
            let mut query = url.query_pairs_mut();
            if let Some(after_seq) = after_seq {
                query.append_pair("after_seq", &after_seq.to_string());
            }
            query.append_pair("limit", &limit.to_string());
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Invoke a plugin Tool API endpoint through `POST /api/v1/plugins/tools/invoke`,
    /// returning its typed public response while maintaining plan-cache invalidation.
    pub async fn invoke_plugin_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
        input: serde_json::Value,
        session_id: Option<i64>,
    ) -> Result<agena_api::resource::PluginToolInvokeResponse, ClientError> {
        let response: agena_api::resource::PluginToolInvokeResponse = self
            .post_json(
                "/api/v1/plugins/tools/invoke",
                serde_json::json!({
                    "plugin_id": plugin_id,
                    "tool": tool_name,
                    "input": input,
                    "session_id": session_id,
                }),
            )
            .await?;
        if plugin_id == "agena.plan"
            && tool_name != "get"
            && let Some(id) = session_id
        {
            let resource = format!("session:{id}:plan");
            let mut reads = self.reads.lock().await;
            if let Some(next) = response
                .payload
                .as_ref()
                .and_then(|payload| payload.get("plan"))
            {
                let keys = reads
                    .bodies
                    .iter()
                    .filter(|(_, body)| {
                        body.resource == resource
                            && body.value.pointer("/payload/plan/revision") != next.get("revision")
                    })
                    .map(|(key, _)| key.clone())
                    .collect::<Vec<_>>();
                for key in keys {
                    reads.forget(&key);
                }
            } else if response
                .payload
                .as_ref()
                .and_then(|payload| payload.get("cleared"))
                == Some(&serde_json::Value::Bool(true))
            {
                let keys = reads
                    .bodies
                    .iter()
                    .filter(|(_, body)| body.resource == resource)
                    .map(|(key, _)| key.clone())
                    .collect::<Vec<_>>();
                for key in keys {
                    reads.forget(&key);
                }
            }
        }
        Ok(response)
    }

    /// Invoke one server-owned plugin command.
    pub async fn invoke_plugin_command(
        &self,
        plugin_id: &str,
        command_id: &str,
        input: serde_json::Value,
        session_id: Option<i64>,
        slash: Option<&str>,
        raw: &str,
    ) -> Result<agena_api::resource::PluginCommandInvokeResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("commands")
            .push(command_id)
            .push("invoke");
        let body = serde_json::json!({
            "input": input,
            "session_id": session_id,
            "slash": slash,
            "raw": raw,
        });
        let response = self
            .send_request(reqwest::Method::POST, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetches the current runtime status summary.
    pub async fn runtime_status(
        &self,
    ) -> Result<agena_api::resource::RuntimeStatusResponse, ClientError> {
        self.get_json("/api/v1/runtime").await
    }

    /// Fetches the effective merged runtime configuration as JSON.
    pub async fn resolved_config(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/config/resolved").await
    }

    /// Validates the current runtime configuration and returns any diagnostics.
    pub async fn validate_config(&self) -> Result<serde_json::Value, ClientError> {
        self.post_json("/api/v1/settings/validate", serde_json::json!({}))
            .await
    }

    /// Reads a specific settings value from a named configuration layer.
    pub async fn settings_layer_value(
        &self,
        layer: &str,
        path: &str,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/settings/layers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(layer);
        url.query_pairs_mut().append_pair("path", path);
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Patch values in the global config file through `PATCH /api/v1/settings`.
    /// The server owns the write: it validates against the full composed
    /// configuration, persists to the global file layer, and reloads the
    /// runtime when the edit requires it. `changes` is a JSON object merged
    /// at the given `path` (for example, the `providers` object with explicit
    /// provider configuration changes).
    pub async fn patch_settings(
        &self,
        path: &str,
        changes: serde_json::Value,
        dry_run: bool,
        reload: bool,
    ) -> Result<agena_api::resource::ConfigSettingsEditResponse, ClientError> {
        let url = self.endpoint("/api/v1/settings");
        let body = serde_json::json!({
            "path": path,
            "changes": changes,
            "dry_run": dry_run,
            "validate": true,
            "reload": reload,
        });
        let response = self
            .send_request(reqwest::Method::PATCH, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Sets or updates a settings value in a named configuration layer.
    pub async fn set_settings_layer_value(
        &self,
        layer: &str,
        path: &str,
        value: serde_json::Value,
        dry_run: bool,
        reload: bool,
    ) -> Result<agena_api::resource::ConfigSettingsEditResponse, ClientError> {
        self.set_settings_layer_value_if_revision(layer, path, value, dry_run, reload, None)
            .await
    }

    /// Replace a layer value only if the file still matches the revision read
    /// by the caller, preserving concurrent edits made through other clients.
    pub async fn set_settings_layer_value_if_revision(
        &self,
        layer: &str,
        path: &str,
        value: serde_json::Value,
        dry_run: bool,
        reload: bool,
        expected_revision: Option<&str>,
    ) -> Result<agena_api::resource::ConfigSettingsEditResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/settings/layers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(layer);
        let mut body = serde_json::json!({
            "path": path,
            "value": value,
            "dry_run": dry_run,
            "validate": true,
            "reload": reload,
        });
        if let Some(revision) = expected_revision {
            body["expected_revision"] = serde_json::Value::String(revision.to_owned());
        }
        let response = self
            .send_request(reqwest::Method::PUT, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Delete a value from a settings layer (`global` or `workspace`) and
    /// return the settings edit response.
    pub async fn delete_settings_layer_value(
        &self,
        layer: &str,
        path: &str,
        dry_run: bool,
        reload: bool,
    ) -> Result<agena_api::resource::ConfigSettingsEditResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/settings/layers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(layer);
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("path", path);
            if dry_run {
                query.append_pair("dry_run", "true");
            }
            query.append_pair("validate", "true");
            // Omission defaults to true on the server; preserve false too.
            query.append_pair("reload", if reload { "true" } else { "false" });
        }
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetches an overview of stored durable memories.
    pub async fn memory_overview(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/memories/overview").await
    }

    /// Fetches a single durable memory record by `name`.
    pub async fn get_memory(&self, name: &str) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/memories");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(name);
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Deletes a durable memory record by name.
    pub async fn delete_memory(
        &self,
        name: &str,
        expected_sha256: &str,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/memories");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(name);
        url.query_pairs_mut()
            .append_pair("expected_sha256", expected_sha256);
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Ensures the durable memory index is initialized and up to date.
    pub async fn ensure_memory_index(&self) -> Result<serde_json::Value, ClientError> {
        self.post_json("/api/v1/memories/index", serde_json::json!({}))
            .await
    }

    /// Lists operator-level tools available outside a specific session.
    pub async fn operator_tools(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/operator/tools").await
    }

    /// Invokes an operator tool with default sandbox permissions.
    pub async fn invoke_operator_tool(
        &self,
        workspace_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ClientError> {
        self.invoke_operator_tool_with_sandbox(workspace_id, tool, input, true)
            .await
    }

    /// Invokes an operator tool with explicit sandbox policy overrides.
    pub async fn invoke_operator_tool_with_sandbox(
        &self,
        workspace_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
        sandbox_enabled: bool,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            "/api/v1/operator/tools/invoke",
            serde_json::json!({
                "workspace_id": workspace_id,
                "tool": tool,
                "input": input,
                "sandbox_enabled": sandbox_enabled
            }),
        )
        .await
    }

    /// Invokes an operator tool without sandbox restrictions (requires operator privilege).
    pub async fn invoke_operator_tool_unrestricted(
        &self,
        workspace_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            "/api/v1/operator/tools/invoke",
            serde_json::json!({
                "workspace_id": workspace_id,
                "tool": tool,
                "input": input,
                "sandbox_enabled": false,
                "unrestricted_permissions": true
            }),
        )
        .await
    }

    /// Invokes an operator tool scoped to an MCP integration call.
    pub async fn invoke_operator_tool_for_mcp(
        &self,
        workspace_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            "/api/v1/operator/tools/invoke",
            serde_json::json!({
                "workspace_id": workspace_id,
                "tool": tool,
                "input": input,
                "sandbox_enabled": false,
                "use_mcp_policy": true
            }),
        )
        .await
    }
}
