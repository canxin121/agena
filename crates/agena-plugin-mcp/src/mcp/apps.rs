use super::catalog::{AppCatalog, CATALOG_TTL, credential_revision};
use super::scoped::AuthorizedServer;
use super::*;
use agena_domain::mcp_app_tools::McpAppTaskInput;
use agena_mcp_client::apps::{
    APP_MESSAGE_LIMIT, APP_MIME_TYPE, McpAppBinding, app_resource, app_resource_uri,
    has_app_mime_type, is_app_uri, tool_visible_to,
};
use agena_mcp_client::manager::{McpTaskObserver, McpTaskViewInputs};
use agena_mcp_client::protocol::{ListResourcesResult, Task, TaskStatus, ToolDescriptor};
use agena_mcp_client::{McpError, McpHttpTransport, McpProgressUpdate, ServerSpec};
use agena_plugin_host::sdk::{
    PluginErrorKind,
    host_api::{
        McpAppCatalogSnapshot, McpAppCatalogWatch, McpAppServerTaskPort,
        current_host_callback_context,
    },
};
use agena_plugin_sdk::schema_validation::CompiledSchema;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::{sync::watch, time::Instant};

static APP_CATALOGS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
static VALIDATE_INPUT: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
const RESOURCE_CATALOG_PAGES: usize = 16;
const RESOURCE_CATALOG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
type ToolListChanges = (watch::Receiver<u64>, CancellationToken);

async fn validate_tool_arguments(
    plugin: &McpPlugin,
    tools: &Arc<Vec<ToolDescriptor>>,
    index: usize,
    arguments: Option<&Value>,
) -> SdkResult<()> {
    let Some(schema) = tools[index].input_schema.as_ref() else {
        return Ok(());
    };
    let revision =
        output::json_digest(schema).map_err(|error| PluginError::internal_error(&error))?;
    let slot = plugin.app_validators.slot(revision);
    let mut cached = slot.lock().await;
    if cached.is_none() {
        let tools = Arc::clone(tools);
        let compiled = VALIDATE_INPUT
            .run(move || {
                tools[index]
                    .input_schema
                    .as_ref()
                    .and_then(|schema| CompiledSchema::new(schema).ok())
                    .map(Arc::new)
            })
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        *cached = Some(compiled);
    }
    let compiled = cached.as_ref().and_then(Clone::clone);
    drop(cached);
    if let Some(compiled) = compiled {
        let args = arguments
            .filter(|args| !args.is_null())
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        if VALIDATE_INPUT
            .run(move || compiled.validate(&args).is_ok())
            .await
            .map_err(|error| PluginError::internal_error(&error))?
        {
            return Ok(());
        }
    }
    Err(PluginError::invalid_params(
        "Arguments do not match the current MCP tool schema.",
    ))
}

struct AppTaskInputs<'a>(&'a McpAppServerTaskPort);

#[async_trait::async_trait]
impl McpTaskViewInputs for AppTaskInputs<'_> {
    fn clear_inputs(&self) {
        self.0.clear_view_inputs();
    }

    async fn wait_for_inputs(
        &self,
        requests: BTreeMap<String, McpAppTaskInput>,
        cancellation: &CancellationToken,
    ) -> Option<BTreeMap<String, Value>> {
        self.0.wait_for_view_inputs(requests, cancellation).await
    }
}

pub(super) struct McpAppConnection {
    binding: McpAppBinding,
    connection: AuthorizedServer,
    tools: Arc<Vec<ToolDescriptor>>,
    _retained: Option<Arc<McpConnectionManager>>,
    catalog_only: bool,
    resource_catalog: Option<McpAppCatalogWatch>,
    streamable: bool,
    streamable_authority: Option<Arc<ConnectionNetworkAuthority>>,
}

impl McpAppConnection {
    pub(super) async fn list_resources(
        self,
        cursor: Option<String>,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(watch) = &self.resource_catalog {
            self.publish_resource_catalog(watch).await?;
            return bounded_app_output(serde_json::json!({}), APP_MESSAGE_LIMIT);
        }
        bounded_app_output(self.visible_resources(cursor).await?, APP_MESSAGE_LIMIT)
    }

    async fn visible_resources(&self, cursor: Option<String>) -> SdkResult<ListResourcesResult> {
        let mut result = self
            .connection
            .request(
                self.connection
                    .manager
                    .list_resources(&self.binding.server, cursor),
            )
            .await?;
        result.resources.retain(|resource| {
            resource.uri == self.binding.uri
                || !is_app_content(&resource.uri, resource.mime_type.as_deref())
        });
        Ok(result)
    }

    async fn publish_resource_catalog(&self, watch: &McpAppCatalogWatch) -> SdkResult<()> {
        let server = &self.binding.server;
        if !self.streamable {
            if let Some((peer, mut changes, closed)) = self
                .connection
                .request(
                    self.connection
                        .manager
                        .observe_resource_list_changes(server),
                )
                .await?
            {
                let generation = *changes.borrow_and_update();
                let mut digest = Sha256::new();
                digest.update(peer.as_bytes());
                digest.update(generation.to_le_bytes());
                watch.publish(McpAppCatalogSnapshot {
                    revision: hex::encode(digest.finalize()),
                    changes: Some((changes, closed)),
                    waited: false,
                });
            }
            return Ok(());
        }
        let Some((generation, notify)) = self
            .connection
            .request(
                self.connection
                    .manager
                    .app_resource_catalog_generation(server),
            )
            .await?
        else {
            return Ok(());
        };
        let fingerprint =
            tokio::time::timeout(RESOURCE_CATALOG_TIMEOUT, self.resource_fingerprint())
                .await
                .unwrap_or(Ok(None))?;
        if fingerprint.is_none() && (!notify || self.streamable_authority.is_none()) {
            return Ok(());
        }
        let mut digest = Sha256::new();
        digest.update(
            self.streamable_authority
                .as_ref()
                .map_or(0, |_| generation)
                .to_le_bytes(),
        );
        if let Some(fingerprint) = fingerprint {
            digest.update(fingerprint);
        }
        let revision = hex::encode(digest.finalize());
        let waited = if let Some(authority) = &self.streamable_authority
            && let Some((after, timeout)) = watch.requested_wait()
            && revision == after
        {
            authority.finish(
                self.connection
                    .manager
                    .wait_for_app_http_resource_change(
                        server,
                        generation,
                        timeout,
                        authority.as_ref(),
                    )
                    .await,
            )?
        } else {
            false
        };
        watch.publish(McpAppCatalogSnapshot {
            revision,
            changes: None,
            waited,
        });
        Ok(())
    }

    async fn resource_fingerprint(&self) -> SdkResult<Option<[u8; 32]>> {
        let mut cursor = None;
        let mut seen = std::collections::BTreeSet::new();
        let mut entries: Vec<[u8; 32]> = Vec::new();
        let mut remaining = RESOURCE_CATALOG_PAGES * APP_MESSAGE_LIMIT;
        for _ in 0..RESOURCE_CATALOG_PAGES {
            let page = self.visible_resources(cursor).await?;
            for resource in page.resources {
                let Some(size) = output::json_size(&resource, remaining)
                    .map_err(|error| PluginError::internal_error(&error))?
                else {
                    return Ok(None);
                };
                remaining -= size;
                entries.push(
                    output::json_digest(&resource)
                        .map_err(|error| PluginError::internal_error(&error))?,
                );
            }
            let Some(next) = page.next_cursor else {
                entries.sort_unstable();
                let mut digest = Sha256::new();
                for entry in entries {
                    digest.update(entry);
                }
                return Ok(Some(digest.finalize().into()));
            };
            if !seen.insert(next.clone()) {
                break;
            }
            cursor = Some(next);
        }
        Ok(None)
    }

    pub(super) async fn list_resource_templates(
        self,
        cursor: Option<String>,
    ) -> SdkResult<ToolInvokeOutput> {
        let mut result = self
            .connection
            .request(
                self.connection
                    .manager
                    .list_resource_templates(&self.binding.server, cursor),
            )
            .await?;
        result.resource_templates.retain(|template| {
            !template.uri_template.starts_with("ui://")
                && !template.mime_type.as_deref().is_some_and(has_app_mime_type)
        });
        bounded_app_output(result, APP_MESSAGE_LIMIT)
    }
}

impl McpPlugin {
    fn app_interactions(&self) -> Option<&dyn McpElicitationHandler> {
        current_host_callback_context()
            .and_then(|context| context.mcp_app)
            .is_some_and(|binding| binding.view.is_some())
            .then_some(self as &dyn McpElicitationHandler)
    }

    pub(super) async fn app_connection(
        &self,
        context: &ToolInvokeContext<'_>,
        requested_server: Option<&str>,
    ) -> SdkResult<Option<McpAppConnection>> {
        let Some(app) = current_host_callback_context().and_then(|context| context.mcp_app) else {
            return Ok(None);
        };
        let binding: McpAppBinding =
            serde_json::from_str(&app.reference).map_err(|_| unavailable_app())?;
        let server = binding.server.as_str();
        if requested_server.is_some_and(|name| name != server) {
            return Err(unavailable_app());
        }
        let workspace = std::path::Path::new(context.workspace_root);
        let spec = self
            .manager
            .server_spec_in_workspace(server, workspace)
            .await
            .map_err(|_| unavailable_app())?;
        if !binding
            .verifies(context.session_id, app.source_call_id, &spec)
            .await
        {
            return Err(unavailable_app());
        }
        let mut retained = None;
        let mut streamable_authority = None;
        let (connection, scope) = match &spec {
            ServerSpec::Stdio { .. } => {
                self.borrow_stdio_app(
                    context.session_id,
                    server,
                    workspace,
                    binding.stdio_peer_id.ok_or_else(unavailable_app)?,
                    spec.clone(),
                )
                .await?
            }
            ServerSpec::Http { url, .. } => {
                retained = self
                    .manager
                    .app_http_connection(context.session_id, app.source_call_id, server, workspace)
                    .await;
                if retained.is_none() && !binding.requires_original_peer {
                    retained = self
                        .reopen_stateless_app_http(context, app.source_call_id, server, workspace)
                        .await?;
                }
                if let Some(connection) = &retained {
                    let network = self
                        .host
                        .get()
                        .ok_or_else(unavailable_app)?
                        .require_network_permission(network_permission_target(url.as_str())?)
                        .await;
                    if let Err(error) = network {
                        if error.kind == PluginErrorKind::PolicyDenied {
                            self.manager
                                .revoke_app_http_connection(
                                    context.session_id,
                                    app.source_call_id,
                                    connection,
                                )
                                .await;
                        }
                        return Err(error);
                    }
                    let authority = self.connection_network_authority()?;
                    let manager = authority.finish(
                        connection
                            .borrow_http(server, authority.clone(), false)
                            .await,
                    )?;
                    self.refresh_http_roots(&manager, &authority).await?;
                    if matches!(
                        &spec,
                        ServerSpec::Http {
                            transport: McpHttpTransport::Streamable,
                            ..
                        }
                    ) {
                        streamable_authority = Some(Arc::clone(&authority));
                    }
                    let scope = authority
                        .policy_revision(&network_permission_target(url.as_str())?)
                        .await?;
                    (
                        AuthorizedServer {
                            manager,
                            network: Some(authority),
                        },
                        scope,
                    )
                } else {
                    if binding.requires_original_peer {
                        return Err(unavailable_app());
                    }
                    let connection = self.authorize_server(server).await?;
                    let connected = connection
                        .manager
                        .server_spec(server)
                        .await
                        .map_err(|_| unavailable_app())?;
                    if !binding
                        .verifies(context.session_id, app.source_call_id, &connected)
                        .await
                    {
                        return Err(unavailable_app());
                    }
                    let authority = connection.network.as_ref().ok_or_else(unavailable_app)?;
                    let scope = authority
                        .policy_revision(&network_permission_target(url.as_str())?)
                        .await?;
                    (connection, scope)
                }
            }
        };
        let catalogs = app.catalogs;
        let streamable = matches!(
            spec,
            ServerSpec::Http {
                transport: McpHttpTransport::Streamable,
                ..
            },
        );
        let mut tool_changes: Option<ToolListChanges> = connection
            .request(connection.manager.observe_tool_list_changes(server))
            .await?;
        // A Streamable HTTP App has no idle tool-list subscription. The
        // explicit catalog polling operation probes it for silent changes.
        let ttl = if requested_server.is_none()
            && catalogs.tools.is_some()
            && (streamable || tool_changes.is_none())
        {
            std::time::Duration::ZERO
        } else {
            CATALOG_TTL
        };
        let credential = credential_revision(&spec).await;
        let slot = self
            .app_catalogs
            .slot((context.session_id, app.source_call_id));
        let mut cached = slot.lock().await;
        let generation = tool_changes
            .as_mut()
            .map(|(changes, _)| *changes.borrow_and_update());
        let current = connection
            .request(connection.manager.connected_tools(server))
            .await?;
        let catalog = if let Some(snapshot) = cached.as_ref()
            && snapshot.is_current(&current, generation, scope, credential.as_ref(), ttl)
        {
            Arc::clone(snapshot)
        } else {
            // refresh_tools applies the exact peer's configured tool policy.
            connection
                .request(connection.manager.refresh_tools(server))
                .await?;
            let tools = connection
                .request(connection.manager.connected_tools(server))
                .await?;
            let snapshot = Arc::new(AppCatalog {
                tools,
                revision: Default::default(),
                generation,
                scope,
                credential,
                fetched_at: Instant::now(),
            });
            *cached = Some(Arc::clone(&snapshot));
            snapshot
        };
        drop(cached);
        if !catalog.tools.iter().any(|tool| {
            tool.name == binding.tool
                && tool_visible_to(tool, "model")
                && app_resource_uri(tool) == Some(binding.uri.as_str())
        }) {
            return Err(unavailable_app());
        }
        let catalog_only = catalogs.tools.is_some() || catalogs.resources.is_some();
        if let Some(watch) = catalogs.tools {
            let revision = catalog
                .revision
                .get_or_try_init(|| async {
                    let tools = Arc::clone(&catalog.tools);
                    APP_CATALOGS
                        .run(move || app_tool_catalog_revision(&tools))
                        .await
                        .map_err(|error| PluginError::internal_error(&error))?
                        .map_err(|error| PluginError::internal_error(&error))
                })
                .await?;
            watch.publish(McpAppCatalogSnapshot {
                revision: revision.clone(),
                changes: tool_changes.filter(|_| !streamable),
                waited: false,
            });
        }
        Ok(Some(McpAppConnection {
            binding,
            connection,
            tools: Arc::clone(&catalog.tools),
            _retained: retained,
            catalog_only,
            resource_catalog: catalogs.resources,
            streamable,
            streamable_authority,
        }))
    }

    async fn reopen_stateless_app_http(
        &self,
        context: &ToolInvokeContext<'_>,
        source_call: i64,
        server: &str,
        workspace: &std::path::Path,
    ) -> SdkResult<Option<Arc<McpConnectionManager>>> {
        let setup = self.open_app_http(context, server).await?;
        if setup.manager.app_requires_original_peer(server).await {
            setup.manager.shutdown_all().await;
            return Err(unavailable_app());
        }
        let retained = self
            .manager
            .retain_app_http_connection(
                context.session_id,
                source_call,
                server,
                workspace,
                setup.manager.clone(),
            )
            .await;
        if retained
            .as_ref()
            .is_none_or(|peer| !Arc::ptr_eq(peer, &setup.manager))
        {
            setup.manager.shutdown_all().await;
        }
        Ok(retained)
    }

    async fn borrow_stdio_app(
        &self,
        session: i64,
        server: &str,
        workspace: &std::path::Path,
        peer_id: uuid::Uuid,
        spec: ServerSpec,
    ) -> SdkResult<(AuthorizedServer, Option<[u8; 32]>)> {
        let live = self
            .manager
            .app_stdio_spec(session, server, workspace, peer_id)
            .await
            .map_err(|_| unavailable_app())?;
        if live != spec {
            return Err(unavailable_app());
        }
        let policy_changed = || {
            PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "The MCP App's original process policy has changed.",
            )
        };
        let result = async {
            let prepared = self
                .prepare_stdio_sandbox(&spec)
                .await?
                .ok_or_else(unavailable_app)?;
            if prepared.call_bound {
                return Err(policy_changed());
            }
            let scope = policy_revision(&prepared);
            let context = super::scoped::stdio_sandbox_context(prepared)?;
            let manager = self
                .manager
                .borrow_app_stdio(session, server, workspace, peer_id, spec, &context)
                .await
                .map_err(|error| {
                    if matches!(error, McpError::PermissionDenied) {
                        policy_changed()
                    } else {
                        unavailable_app()
                    }
                })?;
            Ok((
                AuthorizedServer {
                    manager,
                    network: None,
                },
                scope,
            ))
        }
        .await;
        if result.as_ref().is_err_and(|error| {
            matches!(
                error.kind,
                PluginErrorKind::PolicyDenied | PluginErrorKind::UserDeclined
            )
        }) {
            self.manager
                .revoke_app_stdio(session, server, workspace, peer_id)
                .await;
        }
        result
    }

    pub(super) async fn model_tool_descriptor(
        &self,
        connection: &AuthorizedServer,
        server: &str,
        name: &str,
    ) -> SdkResult<ToolDescriptor> {
        let spec = connection
            .request(connection.manager.server_spec(server))
            .await?;
        let policy = match &spec {
            ServerSpec::Http { tool_policy, .. } | ServerSpec::Stdio { tool_policy, .. } => {
                tool_policy
            }
        };
        if !policy.permits(name) {
            return Err(transport_error(McpError::ToolDisallowed {
                server: server.to_owned(),
                tool: name.to_owned(),
            }));
        }
        let found = connection
            .request(connection.manager.tool_descriptor(server, name))
            .await?;
        let found = if found.is_none() && connection.network.is_none() {
            connection
                .request(connection.manager.refresh_tools(server))
                .await?
                .into_iter()
                .find(|tool| tool.name == name)
        } else {
            found
        };
        found.ok_or_else(|| {
            PluginError::from_kind(
                PluginErrorKind::ToolUnavailable,
                "The MCP tool is unavailable.",
            )
        })
    }

    pub(super) async fn read_app_resource(
        &self,
        input: &ReadResourceInput,
        connection: McpAppConnection,
    ) -> SdkResult<ToolInvokeOutput> {
        let McpAppConnection {
            connection,
            binding,
            _retained: _retained_peer,
            ..
        } = connection;
        if is_app_uri(&input.uri) && input.uri != binding.uri {
            return Err(unavailable_app());
        }
        let result = connection
            .request(connection.manager.read_resource_with_elicitation(
                &input.server,
                &input.uri,
                self.app_interactions(),
            ))
            .await?;
        if input.uri == binding.uri {
            let resource = app_resource(&binding.uri, result).ok_or_else(unavailable_app)?;
            let ui = match resource.ui {
                Some(ui) => ui,
                None => tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    listed_app_metadata(&connection, &input.server, &binding.uri),
                )
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
            };
            let ui = self.app_browser_policy(ui).await;
            return bounded_app_output(
                ReadResourceResult {
                    contents: vec![ResourceContents {
                        uri: binding.uri,
                        mime_type: Some(APP_MIME_TYPE.into()),
                        text: Some(resource.html),
                        blob: None,
                        meta: Some(serde_json::json!({"ui": ui})),
                    }],
                },
                8 * APP_MESSAGE_LIMIT,
            );
        }
        let mut result = result;
        result
            .contents
            .retain(|item| !is_app_content(&item.uri, item.mime_type.as_deref()));
        bounded_app_output(result, APP_MESSAGE_LIMIT)
    }

    pub(super) async fn call_app_tool(
        &self,
        input: &CallToolInput,
        connection: McpAppConnection,
        task: Option<&McpAppServerTaskPort>,
        cancellation: &CancellationToken,
    ) -> SdkResult<ToolInvokeOutput> {
        let index = connection
            .tools
            .iter()
            .position(|tool| tool.name == input.name && tool_visible_to(tool, "app"))
            .ok_or_else(|| {
                PluginError::invalid_params("The MCP tool is unavailable to this app.")
            })?;
        validate_tool_arguments(self, &connection.tools, index, input.arguments.as_ref()).await?;
        let arguments = empty_object_to_none(input.arguments.clone());
        let server = &connection.connection;
        let remote_cancelled = AtomicBool::new(false);
        let view = task.map(AppTaskInputs);
        let progress = |info: Task| {
            if info.status == TaskStatus::Cancelled {
                remote_cancelled.store(true, Ordering::Relaxed);
            }
            if let Some(task) = task
                && let Ok(info) = serde_json::to_value(info)
            {
                task.observe(info);
            }
        };
        let notification_progress =
            task.cloned()
                .map(|task| -> Arc<dyn Fn(McpProgressUpdate) + Send + Sync> {
                    Arc::new(move |update: McpProgressUpdate| {
                        task.observe_progress(update.progress, update.total, update.message);
                    })
                });
        let observer = McpTaskObserver {
            legacy_ttl_ms: task.and_then(McpAppServerTaskPort::legacy_ttl_ms),
            cancellation: task.map_or(cancellation, McpAppServerTaskPort::cancellation),
            progress: &progress,
            notification_progress,
            view: view.as_ref().map(|view| view as &dyn McpTaskViewInputs),
        };
        let handler = if task.is_some() {
            Some(self as &dyn McpElicitationHandler)
        } else {
            self.app_interactions()
        };
        let result = server
            .manager
            .call_tool_observed_with_peer(
                &input.server,
                &input.name,
                arguments,
                handler,
                Some(&observer),
            )
            .await;
        if result.is_err()
            && (remote_cancelled.load(Ordering::Relaxed) || observer.cancellation.is_cancelled())
        {
            return Err(cancelled());
        }
        let (mut result, _peer) = server.finish(result)?;
        if result.is_error && !app_output_fits(&result, APP_MESSAGE_LIMIT)? {
            let rejection = tool_rejection(&result.content);
            result.content = vec![ContentBlock::Text {
                text: rejection.failure.user.fallback,
                annotations: None,
                meta: None,
            }];
            result.structured_content = None;
            result.meta = None;
        }
        bounded_app_output(result, APP_MESSAGE_LIMIT)
    }

    pub(super) fn list_app_tools(
        offset: u32,
        connection: McpAppConnection,
    ) -> SdkResult<ToolInvokeOutput> {
        if connection.catalog_only {
            return bounded_app_output(serde_json::json!({}), APP_MESSAGE_LIMIT);
        }
        let visible = app_visible_tools(&connection.tools);
        let offset = offset as usize;
        let remaining = visible
            .get(offset..)
            .ok_or_else(|| PluginError::invalid_params("The MCP App cursor is out of range."))?;
        let mut page = Vec::new();
        // Leave room for the result envelope and cursor.
        let mut budget = APP_MESSAGE_LIMIT - 128;
        for tool in remaining.iter().take(50) {
            let size = output::json_size(tool, budget.saturating_sub(1))
                .map_err(|error| PluginError::internal_error(&error))?;
            let Some(size) = size else {
                if page.is_empty() {
                    return Err(PluginError::invalid_params(
                        "The MCP App tool descriptor exceeds its size limit.",
                    ));
                }
                break;
            };
            budget -= size + 1;
            page.push(*tool);
        }
        let next = offset + page.len();
        #[derive(Serialize)]
        struct Page<'a> {
            tools: Vec<&'a ToolDescriptor>,
            #[serde(rename = "nextCursor", skip_serializing_if = "Option::is_none")]
            next_cursor: Option<String>,
        }
        bounded_app_output(
            Page {
                tools: page,
                next_cursor: (next < visible.len()).then(|| next.to_string()),
            },
            APP_MESSAGE_LIMIT,
        )
    }

    async fn app_browser_policy(&self, ui: Value) -> Value {
        // Browser origins are explicit exact origins or strict TLS subdomain
        // wildcards (e.g. `https://*.example.com`). The Web client asks before
        // applying origins or device permissions already permitted by the session.
        let Some(host) = self.host.get() else {
            return Value::Null;
        };
        let mut csp = serde_json::Map::new();
        let mut decisions = BTreeMap::new();
        for field in [
            "connectDomains",
            "resourceDomains",
            "baseUriDomains",
            "frameDomains",
        ] {
            let declared = ui
                .get("csp")
                .and_then(|csp| csp.get(field))
                .and_then(Value::as_array);
            let mut origins = Vec::new();
            for origin in declared
                .into_iter()
                .flatten()
                .take(12)
                .filter_map(Value::as_str)
            {
                let Some((origin, targets)) = browser_csp_origin(origin, field == "connectDomains")
                else {
                    continue;
                };
                let mut allowed = true;
                for target in targets {
                    let permitted = if let Some(permitted) = decisions.get(&target) {
                        *permitted
                    } else {
                        let permitted = host
                            .require_network_permission(target.clone())
                            .await
                            .is_ok();
                        decisions.insert(target, permitted);
                        permitted
                    };
                    if !permitted {
                        allowed = false;
                        break;
                    }
                }
                if allowed && !origins.contains(&origin) {
                    origins.push(origin);
                }
            }
            if !origins.is_empty() {
                csp.insert(field.to_owned(), serde_json::json!(origins));
            }
        }
        let mut policy = serde_json::json!({"csp": csp});
        if let Some(border) = ui.get("prefersBorder").and_then(Value::as_bool) {
            policy["prefersBorder"] = Value::Bool(border);
        }
        if let Some(permissions) = browser_device_permissions(ui.get("permissions")) {
            policy["permissions"] = Value::Object(permissions);
        }
        policy
    }
}

fn app_visible_tools(tools: &[ToolDescriptor]) -> Vec<&ToolDescriptor> {
    let mut visible = tools
        .iter()
        .filter(|tool| tool_visible_to(tool, "app"))
        .collect::<Vec<_>>();
    visible.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    visible
}

fn app_tool_catalog_revision(tools: &[ToolDescriptor]) -> serde_json::Result<String> {
    Ok(hex::encode(output::json_digest(&app_visible_tools(tools))?))
}

async fn listed_app_metadata(
    connection: &AuthorizedServer,
    server: &str,
    uri: &str,
) -> Option<Value> {
    let mut cursor = None;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..RESOURCE_CATALOG_PAGES {
        let page = connection
            .request(connection.manager.list_resources(server, cursor))
            .await
            .ok()?;
        if let Some(entry) = page.resources.into_iter().find(|entry| entry.uri == uri) {
            return entry.meta?.get("ui").cloned();
        }
        let next = page.next_cursor?;
        if !seen.insert(next.clone()) {
            return None;
        }
        cursor = Some(next);
    }
    None
}

fn browser_device_permissions(value: Option<&Value>) -> Option<serde_json::Map<String, Value>> {
    let declared = value?.as_object()?;
    let mut accepted = serde_json::Map::new();
    for key in ["camera", "microphone", "geolocation", "clipboardWrite"] {
        let requested = matches!(
            declared.get(key),
            Some(Value::Object(_)) | Some(Value::Bool(true))
        );
        if requested {
            accepted.insert(key.to_owned(), serde_json::json!({}));
        }
    }
    (!accepted.is_empty()).then_some(accepted)
}

fn valid_wildcard_base_domain(domain: &str) -> bool {
    if domain.is_empty()
        || domain.len() > 253
        || domain.parse::<std::net::IpAddr>().is_ok()
        || domain.eq_ignore_ascii_case("localhost")
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.ends_with(".internal")
    {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn browser_csp_origin(value: &str, websocket: bool) -> Option<(String, Vec<String>)> {
    if value.len() > 256
        || !value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b":/.[-]_*".contains(&ch))
    {
        return None;
    }
    if let Some((scheme, rest)) = value.split_once("://*.") {
        let scheme = scheme.to_ascii_lowercase();
        let allowed_scheme = scheme == "https" || (websocket && scheme == "wss");
        if !allowed_scheme {
            return None;
        }
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.contains('/')
            || authority.contains('?')
            || authority.contains('#')
            || authority.contains('@')
            || authority.contains('*')
        {
            return None;
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => {
                let port: u16 = p.parse().ok()?;
                if port == 0 {
                    return None;
                }
                (h, Some(port))
            }
            None => (authority, None),
        };
        let base = host.to_ascii_lowercase();
        if !valid_wildcard_base_domain(&base) {
            return None;
        }
        let effective_port = port.unwrap_or(443);
        let serialized = match port {
            Some(p) if p != 443 => format!("{scheme}://*.{base}:{p}"),
            _ => format!("{scheme}://*.{base}"),
        };
        // Wildcard subdomain CSP allows connecting to arbitrary public subdomains;
        // require the live session policy to permit unrestricted outbound HTTPS on
        // the target port without issuing untrusted DNS queries.
        let targets = vec![
            format!("https://198.51.100.1:{effective_port}"),
            format!("https://203.0.113.1:{effective_port}"),
        ];
        return Some((serialized, targets));
    }
    if value.contains('*') {
        return None;
    }
    let mut url = url::Url::parse(value).ok()?;
    if url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    match url.scheme() {
        "http" | "https" => {}
        "ws" if websocket => {
            url.set_scheme("http").ok()?;
        }
        "wss" if websocket => {
            url.set_scheme("https").ok()?;
        }
        _ => return None,
    }
    Some((origin, vec![network_permission_target(url.as_str()).ok()?]))
}

fn unavailable_app() -> PluginError {
    PluginError::invalid_params("The original MCP App connection or resource is unavailable.")
}

fn bounded_app_output(value: impl Serialize, limit: usize) -> SdkResult<ToolInvokeOutput> {
    if !app_output_fits(&value, limit)? {
        return Err(PluginError::invalid_params(
            "The MCP App response exceeds its size limit.",
        ));
    }
    let payload =
        serde_json::to_value(value).map_err(|error| PluginError::internal_error(&error))?;
    Ok(ToolInvokeOutput::from_parts(
        "MCP App",
        "MCP App result",
        "",
        Some(payload),
        Default::default(),
        Vec::new(),
    ))
}

fn app_output_fits(value: &impl Serialize, limit: usize) -> SdkResult<bool> {
    output::json_size(value, limit)
        .map(|size| size.is_some())
        .map_err(|error| PluginError::internal_error(&error))
}

pub(super) fn is_app_content(uri: &str, mime: Option<&str>) -> bool {
    is_app_uri(uri) || mime.is_some_and(has_app_mime_type)
}

pub(super) fn is_app_block(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Resource { resource, .. } => {
            is_app_content(&resource.uri, resource.mime_type.as_deref())
        }
        ContentBlock::ResourceLink { resource } => {
            is_app_content(&resource.uri, resource.mime_type.as_deref())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_output_counts_encoded_bytes_and_stops_serializing_at_the_limit() {
        use serde::ser::SerializeSeq;
        use std::cell::Cell;

        let value = "\né\"";
        let size = serde_json::to_vec(value).unwrap().len();
        assert_eq!(
            bounded_app_output(value, size).unwrap().payload,
            Some(Value::String(value.into()))
        );
        assert_eq!(
            bounded_app_output(value, size - 1).unwrap_err().kind,
            PluginErrorKind::InvalidParams
        );

        struct LargeSequence(Cell<usize>);
        impl Serialize for &LargeSequence {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut sequence = serializer.serialize_seq(None)?;
                for _ in 0..1000 {
                    self.0.set(self.0.get() + 1);
                    sequence.serialize_element("abcdefghijklmnop")?;
                }
                sequence.end()
            }
        }
        let sequence = LargeSequence(Cell::new(0));
        assert_eq!(
            bounded_app_output(&sequence, 32).unwrap_err().kind,
            PluginErrorKind::InvalidParams
        );
        assert_eq!(sequence.0.get(), 2);
    }

    #[test]
    fn browser_csp_origin_accepts_exact_and_strict_tls_subdomain_wildcards() {
        let (origin, targets) = browser_csp_origin("https://static.example.com/", false).unwrap();
        assert_eq!(origin, "https://static.example.com");
        assert_eq!(targets, vec!["https://static.example.com"]);

        let (origin, targets) = browser_csp_origin("https://*.cdn.example.com", false).unwrap();
        assert_eq!(origin, "https://*.cdn.example.com");
        assert_eq!(
            targets,
            vec!["https://198.51.100.1:443", "https://203.0.113.1:443"]
        );

        let (origin, targets) =
            browser_csp_origin("https://*.cdn.example.com:8443/", false).unwrap();
        assert_eq!(origin, "https://*.cdn.example.com:8443");
        assert_eq!(
            targets,
            vec!["https://198.51.100.1:8443", "https://203.0.113.1:8443"]
        );

        assert!(browser_csp_origin("wss://*.events.example.com", false).is_none());
        let (origin, _) = browser_csp_origin("wss://*.events.example.com:443", true).unwrap();
        assert_eq!(origin, "wss://*.events.example.com");

        for rejected in [
            "http://*.unsafe.example.com",
            "ws://*.unsafe.example.com",
            "https://*",
            "https://*.com",
            "https://*.localhost",
            "https://*.corp.local",
            "https://*.svc.internal",
            "https://*.192.0.2.1",
            "https://*.*.example.com",
            "https://*.example.com/path",
            "https://user@*.example.com",
            "*; script-src *",
        ] {
            assert!(
                browser_csp_origin(rejected, true).is_none(),
                "expected {rejected:?} to be rejected"
            );
        }
    }

    #[test]
    fn browser_device_permissions_filters_to_supported_capabilities() {
        let declared = serde_json::json!({
            "camera": {},
            "microphone": true,
            "geolocation": false,
            "clipboardWrite": {},
            "usb": {},
        });
        let accepted = browser_device_permissions(Some(&declared)).unwrap();
        assert_eq!(
            Value::Object(accepted),
            serde_json::json!({
                "camera": {},
                "microphone": {},
                "clipboardWrite": {},
            })
        );
        assert!(browser_device_permissions(Some(&serde_json::json!({"usb": {}}))).is_none());
    }
}
