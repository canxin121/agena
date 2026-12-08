//! Shared projections and isolated diagnostics for external MCP management.

use crate::{
    FileTokenStore, McpConnectionManager, McpError, McpResult, McpServerStatus, ServerSpec,
};
use agena_domain::mcp_connections::*;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Projects live runtime connection statuses into an `McpConnectionCatalog`.
pub async fn project_catalog(
    catalog: &mut McpConnectionCatalog,
    manager: Option<&Arc<McpConnectionManager>>,
) {
    let Some(manager) = manager else {
        catalog.bridge_enabled = false;
        for item in &mut catalog.connections {
            if item.state == "disconnected" {
                item.state = "bridge_disabled".into();
            }
        }
        return;
    };
    let statuses = manager.statuses().await;
    for item in &mut catalog.connections {
        project_summary(item, statuses.iter().find(|s| s.name == item.name));
    }
}

/// Projects live runtime status, negotiated capabilities, and OAuth health
/// into an `McpConnectionDetail`.
pub async fn project_detail(
    detail: &mut McpConnectionDetail,
    manager: Option<&Arc<McpConnectionManager>>,
) {
    let Some(manager) = manager else {
        if detail.summary.state == "disconnected" {
            detail.summary.state = "bridge_disabled".into();
        }
        return;
    };
    let statuses = manager.statuses().await;
    let status = statuses.iter().find(|s| s.name == detail.summary.name);
    project_summary(&mut detail.summary, status);
    if detail.summary.effective
        && detail.summary.enabled
        && !matches!(
            detail.summary.state.as_str(),
            "pending_reload" | "bridge_disabled" | "invalid"
        )
        && let Some(status) = status
    {
        detail.protocol_version = status.protocol_version.clone();
        detail.server_info = status.server_info.clone();
        detail.capabilities = status.capabilities.clone();
        detail.instructions = status.instructions.clone();
        detail.oauth_health = status.oauth_health.as_ref().map(|h| json!({
                "credential_state":h.credential_state.as_str(),"expiry_state":h.expiry_state.map(|s| s.as_str()),"refresh_available":h.refresh_available
            }));
    }
}

fn project_summary(summary: &mut McpConnectionSummary, status: Option<&McpServerStatus>) {
    if !summary.effective
        || !summary.enabled
        || summary.state == "invalid"
        || summary.state == "bridge_disabled"
        || summary.state == "pending_reload"
    {
        return;
    }
    if let Some(status) = status {
        summary.tool_count = status.tool_count;
        summary.state = if status.connected {
            "connected"
        } else if status.scope_required {
            "scoped"
        } else if status
            .oauth_health
            .as_ref()
            .is_some_and(|h| h.credential_state.as_str() == "missing")
        {
            "authentication_required"
        } else {
            "disconnected"
        }
        .into();
        summary.error = status
            .last_failure
            .as_ref()
            .or(status.last_refresh_failure.as_ref())
            .map(|f| f.user.fallback.clone());
    }
}

/// Lists a paginated slice of `tools`, `resources`, `resource_templates`, or
/// `prompts` from a connected MCP server.
pub async fn capabilities(
    manager: &McpConnectionManager,
    name: &str,
    kind: &str,
    cursor: Option<String>,
) -> McpResult<McpCapabilityPage> {
    let status = manager
        .statuses()
        .await
        .into_iter()
        .find(|s| s.name == name && s.connected)
        .ok_or_else(|| McpError::ServerNotConnected(name.into()))?;
    let capability = match kind {
        "tools" => "tools",
        "resources" | "resource_templates" => "resources",
        "prompts" => "prompts",
        _ => return Err(McpError::Malformed("Unknown capability category.".into())),
    };
    if status
        .capabilities
        .as_ref()
        .and_then(|v| v.get(capability))
        .is_none()
    {
        return Ok(McpCapabilityPage {
            kind: kind.into(),
            items: vec![],
            next_cursor: None,
        });
    }
    let (items, next_cursor) = match kind {
        "tools" => {
            let offset = cursor
                .as_deref()
                .unwrap_or("0")
                .parse::<usize>()
                .map_err(|_| McpError::Malformed("Invalid tool-page cursor.".into()))?;
            let tools: Vec<_> = manager
                .all_tools()
                .await
                .into_iter()
                .filter(|(server, _)| server == name)
                .map(|(_, tool)| tool)
                .collect();
            let next = (offset.saturating_add(100) < tools.len())
                .then(|| offset.saturating_add(100).to_string());
            (
                tools
                    .into_iter()
                    .skip(offset)
                    .take(100)
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()?,
                next,
            )
        }
        "resources" => {
            let page = manager.list_resources(name, cursor).await?;
            (
                page.resources
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()?,
                page.next_cursor,
            )
        }
        "resource_templates" => {
            let page = manager.list_resource_templates(name, cursor).await?;
            (
                page.resource_templates
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()?,
                page.next_cursor,
            )
        }
        "prompts" => {
            let page = manager.list_prompts(name, cursor).await?;
            (
                page.prompts
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()?,
                page.next_cursor,
            )
        }
        _ => unreachable!(),
    };
    Ok(McpCapabilityPage {
        kind: kind.into(),
        items,
        next_cursor,
    })
}

/// Probe an independent connection and close it without changing the active catalog.
pub async fn test_connection(
    name: &str,
    spec: ServerSpec,
    workspace: PathBuf,
    connect_ms: u64,
    request_ms: u64,
    token_store_enabled: bool,
) -> McpTestResult {
    test_connection_with_authority(
        name,
        spec,
        workspace,
        connect_ms,
        request_ms,
        token_store_enabled,
        None,
    )
    .await
}

/// Probe under a live plugin call, with per-request numeric address checks.
pub async fn test_connection_authorized(
    name: &str,
    spec: ServerSpec,
    workspace: PathBuf,
    connect_ms: u64,
    request_ms: u64,
    token_store_enabled: bool,
    authorizer: Arc<dyn crate::McpHttpNetworkAuthorizer>,
) -> McpTestResult {
    test_connection_with_authority(
        name,
        spec,
        workspace,
        connect_ms,
        request_ms,
        token_store_enabled,
        Some(authorizer),
    )
    .await
}

struct ProbeCleanup(Option<Arc<McpConnectionManager>>);

impl Drop for ProbeCleanup {
    fn drop(&mut self) {
        if let Some(manager) = self.0.take() {
            tokio::spawn(async move { manager.shutdown_all().await });
        }
    }
}

async fn test_connection_with_authority(
    name: &str,
    spec: ServerSpec,
    workspace: PathBuf,
    connect_ms: u64,
    request_ms: u64,
    token_store_enabled: bool,
    authorizer: Option<Arc<dyn crate::McpHttpNetworkAuthorizer>>,
) -> McpTestResult {
    let started = Instant::now();
    if matches!(&spec, ServerSpec::Stdio { sandbox: None, .. }) {
        return McpTestResult {
            ok: false,
            elapsed_ms: 0,
            tool_count: 0,
            protocol_version: None,
            server_info: None,
            capabilities: None,
            instructions: None,
            error: Some(
                "MCP stdio connection test requires a host-authorized sandbox scope.".into(),
            ),
        };
    }
    let mut probe = McpConnectionManager::new(
        agena_domain::AGENA_CLIENT_NAME,
        agena_domain::AGENA_CLIENT_VERSION,
    )
    .with_roots([workspace])
    .with_timeouts(
        Duration::from_millis(connect_ms),
        Duration::from_millis(request_ms),
    );
    if token_store_enabled {
        probe.set_token_store(Arc::new(FileTokenStore::new()));
    }
    if let Some(authorizer) = authorizer {
        probe = probe.with_http_network_authorizer(authorizer);
    }
    let probe = Arc::new(probe);
    let mut cleanup = ProbeCleanup(Some(Arc::clone(&probe)));
    let result = probe.add_server(name, spec).await;
    let status = probe.statuses().await.into_iter().find(|s| s.name == name);
    let response = McpTestResult {
        ok: result.is_ok(),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        tool_count: status.as_ref().map_or(0, |s| s.tool_count),
        protocol_version: status.as_ref().and_then(|s| s.protocol_version.clone()),
        server_info: status.as_ref().and_then(|s| s.server_info.clone()),
        capabilities: status.as_ref().and_then(|s| s.capabilities.clone()),
        instructions: status.as_ref().and_then(|s| s.instructions.clone()),
        error: result.err().map(|e| e.user_message()),
    };
    probe.shutdown_all().await;
    cleanup.0.take();
    response
}

/// Validates and converts a JSON map of MCP prompt arguments into string pairs.
pub fn prompt_arguments(
    arguments: serde_json::Map<String, Value>,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    arguments
        .into_iter()
        .map(|(key, value)| {
            value
                .as_str()
                .map(|value| (key, value.to_owned()))
                .ok_or_else(|| "MCP prompt arguments must be strings.".to_owned())
        })
        .collect()
}
