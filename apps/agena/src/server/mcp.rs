//! Remote MCP transport with an embedded OAuth resource/authorization server.
//!
//! The stdio bridge lives in `agena-cli`; this module is the HTTP-facing
//! integration used by remote MCP clients. Protocol discovery is public;
//! tool calls require OAuth unless the tool explicitly allows anonymous use.

use agena_web::network::is_public_ip;
use portable_atomic::{AtomicI64, AtomicU64};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, RwLock, atomic::Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agena_application::{Application, dto::OperatorToolResource};
use agena_domain::ToolApiFunction;
use agena_mcp_server::{
    CallToolParams, CallToolResult, McpServerBackend, McpServerError, McpToolAccess, ToolApiAction,
    ToolDescriptor, dispatch_tool_api, is_stateless_mcp_tool_exposed_with_overrides,
    mcp_tool_access,
};
use async_trait::async_trait;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Form, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Redirect, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use dashmap::DashMap;
use ed25519_dalek::SigningKey;
use futures_util::StreamExt;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rmcp::transport::StreamableHttpServerConfig;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use super::auth::{self, OAuthPasswordError, ServerAuth};

use super::persistence::db::{KV_KEY_MCP_OAUTH_RUNTIME, KV_KEY_MCP_SERVER_CONTROL, ServerStateDb};

mod cimd;
mod media;
mod oauth_endpoints;
mod oauth_state;
mod oauth_ui;
mod oauth_validation;
mod protocol_http;
#[cfg(test)]
mod tests;

use self::{
    cimd::*, media::*, oauth_endpoints::*, oauth_state::*, oauth_validation::*, protocol_http::*,
};

const MCP_SCOPE: &str = "agena:tools";
const OFFLINE_ACCESS_SCOPE: &str = "offline_access";
const DEFAULT_OAUTH_SCOPE: &str = "agena:tools offline_access";
const MCP_PATH: &str = "/mcp";
const ACCESS_TOKEN_TTL: Duration = Duration::from_secs(60 * 60);
const REFRESH_TOKEN_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Short idempotent retry window for refresh-token rotation so concurrent
/// refreshes or dropped responses over flaky tunnels do not falsely revoke an
/// active MCP client's token family.
const REFRESH_TOKEN_REUSE_GRACE: Duration = Duration::from_secs(30);
const MAX_RETAINED_USED_REFRESH_TOKENS_PER_FAMILY: usize = 16;
const AUTHORIZATION_CODE_TTL: Duration = Duration::from_secs(5 * 60);
const CIMD_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_MCP_METADATA_BODY_BYTES: usize = 8 * 1024 * 1024;
static MCP_METADATA: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
static MCP_REWRITES: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

#[derive(Default)]
struct McpRequestMetadata {
    rpc_method: Option<String>,
    has_id: bool,
    tools_list: bool,
    is_batch: bool,
    tool_calls: Vec<(Option<String>, Option<serde_json::Value>)>,
}

impl McpRequestMetadata {
    fn parse(body: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
            return Self::default();
        };
        let mut metadata = Self {
            rpc_method: jsonrpc_method(&value).map(|method| method.chars().take(128).collect()),
            has_id: jsonrpc_request_id(&value).is_some(),
            tools_list: contains_tools_list(&value),
            is_batch: value.is_array(),
            tool_calls: Vec::new(),
        };
        let mut capture = |request: &serde_json::Value| {
            if request.get("method").and_then(serde_json::Value::as_str) != Some("tools/call") {
                return;
            }
            let params = &request["params"];
            let Some(name) = params["name"].as_str() else {
                return;
            };
            let target = match ToolApiFunction::from_function_name(name) {
                Some(ToolApiFunction::Call) => params["arguments"]["tool"]
                    .as_str()
                    .map(|tool| tool.trim().to_owned()),
                Some(_) => return,
                None => None,
            };
            metadata.tool_calls.push((
                target,
                request.get("id").cloned().filter(|id| !id.is_null()),
            ));
        };
        if let Some(requests) = value.as_array() {
            for request in requests {
                capture(request);
            }
        } else {
            capture(&value);
        }
        metadata
    }
}

async fn request_metadata(
    parts: &mut axum::http::request::Parts,
    body: axum::body::Bytes,
) -> Result<Arc<McpRequestMetadata>, String> {
    if let Some(metadata) = parts.extensions.get::<Arc<McpRequestMetadata>>() {
        return Ok(Arc::clone(metadata));
    }
    let inline = body.len() < 64 * 1024;
    let parse = move || Arc::new(McpRequestMetadata::parse(&body));
    let metadata = if inline {
        parse()
    } else {
        MCP_METADATA
            .run(parse)
            .await
            .map_err(|error| format!("MCP request metadata worker failed: {error}"))?
    };
    parts.extensions.insert(Arc::clone(&metadata));
    Ok(metadata)
}

fn mcp_worker_unavailable(error: String) -> Response {
    tracing::error!(target: "agena::server::mcp", %error, "MCP worker failed");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error": "MCP processing is temporarily unavailable"})),
    )
        .into_response()
}
const MAX_CIMD_DOCUMENT_BYTES: usize = 256 * 1024;
const MAX_CACHED_CIMD_CLIENTS: usize = 128;
const MAX_OUTSTANDING_AUTHORIZATION_CODES: usize = 1024;
const MAX_REFRESH_TOKEN_RECORDS: usize = 4096;
const MAX_OAUTH_URI_BYTES: usize = 4096;
const MAX_OAUTH_LABEL_BYTES: usize = 256;
const MAX_OAUTH_TOKEN_BYTES: usize = 8192;
const MAX_OAUTH_SCOPE_BYTES: usize = 512;
const MAX_REGISTERED_CLIENTS: usize = 256;
const OAUTH_PURGE_INTERVAL_SECS: u64 = 30;
// ChatGPT submits the user-facing OAuth authorization form from its hosted
// connector origin. Keep this allowlist explicit and narrow; arbitrary
// browser origins must not be accepted for the MCP/OAuth surface.
const TRUSTED_MCP_CLIENT_ORIGINS: &[&str] = &["https://chatgpt.com", "https://chat.openai.com"];

#[derive(Clone)]
pub(crate) struct McpServerState {
    application: Application,
    workspace_id: i64,
    next_call_id: Arc<AtomicI64>,
    server_auth: ServerAuth,
    oauth: Arc<OAuthState>,
    media: Arc<EphemeralMediaStore>,
    control: Arc<McpControlState>,
    fallback_resource: String,
}

fn refresh_token_fingerprint(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

pub(crate) fn accepts_opaque_oauth_form_origin(request: &axum::http::Request<Body>) -> bool {
    if request.method().as_str() != "POST" || request.uri().path() != "/oauth/authorize" {
        return false;
    }
    let header_matches = |name: &str, expected: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case(expected))
    };
    header_matches("sec-fetch-site", "same-origin")
        && header_matches("sec-fetch-mode", "navigate")
        && header_matches("sec-fetch-dest", "document")
        && request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| {
                value
                    .trim()
                    .eq_ignore_ascii_case("application/x-www-form-urlencoded")
            })
}

fn mcp_request_authority(request: &axum::http::Request<Body>) -> Option<&str> {
    match request.headers().get(header::HOST) {
        Some(host) => host.to_str().ok(),
        None => request
            .uri()
            .authority()
            .map(|authority| authority.as_str()),
    }
}

async fn validate_mcp_host_origin(
    State(state): State<Arc<McpServerState>>,
    request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    let host = mcp_request_authority(&request);
    if !host.is_some_and(|host| state.accepts_host(host)) {
        tracing::warn!(
            target: "agena::server::mcp",
            has_host_header = request.headers().contains_key(header::HOST),
            has_uri_authority = request.uri().authority().is_some(),
            method = %request.method(),
            "rejected MCP/OAuth request with missing or untrusted authority"
        );
        return control_error(
            StatusCode::BAD_REQUEST,
            "untrusted Host header for the Agena MCP/OAuth surface".to_owned(),
        );
    }

    if let Some(origin_header) = request.headers().get(header::ORIGIN) {
        let origin = origin_header.to_str().ok();
        let accepted = origin.is_some_and(|origin| {
            state.accepts_origin(origin)
                || (origin.eq_ignore_ascii_case("null")
                    && accepts_opaque_oauth_form_origin(&request))
        });
        if !accepted {
            tracing::warn!(
                target: "agena::server::mcp",
                origin = %origin.unwrap_or("<invalid utf-8>"),
                host = ?host,
                method = %request.method(),
                path = %request.uri().path(),
                "rejected MCP/OAuth request from untrusted Origin"
            );
            return control_error(
                StatusCode::FORBIDDEN,
                "untrusted Origin header for the Agena MCP/OAuth surface".to_owned(),
            );
        }
    }
    next.run(request).await
}

struct McpControlState {
    enabled: std::sync::atomic::AtomicBool,
    advertise_read_only: std::sync::atomic::AtomicBool,
    configured_resource: RwLock<Option<String>>,
    configured_issuer: RwLock<Option<String>>,
    plugin_overrides: RwLock<BTreeMap<String, bool>>,
    permissions: RwLock<McpServerPermissionConfig>,
    prompts: RwLock<PromptLayer>,
    database: Option<Arc<ServerStateDb>>,
    update_lock: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone)]
struct McpReadiness {
    ready: bool,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedMcpServerControl {
    enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    advertise_read_only: bool,
    public_url: Option<String>,
    #[serde(default)]
    server_password_fingerprint: Option<String>,
    oauth_issuer_url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    plugin_overrides: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "is_default_mcp_permissions")]
    permissions: McpServerPermissionConfig,
    #[serde(default, skip_serializing_if = "PromptLayer::is_empty")]
    prompts: PromptLayer,
}

fn is_default_mcp_permissions(permissions: &McpServerPermissionConfig) -> bool {
    *permissions == McpServerPermissionConfig::default()
}

pub(crate) struct McpServerStartupConfig<'a> {
    pub(crate) enabled: Option<bool>,
    pub(crate) server_url: Option<&'a str>,
    pub(crate) public_url: Option<&'a str>,
    pub(crate) oauth_issuer_url: Option<&'a str>,
    pub(crate) fallback_public_url: &'a str,
}

impl McpServerState {
    #[allow(dead_code)]
    pub(crate) fn new(
        application: Application,
        workspace_id: i64,
        server_auth: ServerAuth,
        configured_public_url: Option<&str>,
        fallback_public_url: &str,
    ) -> Result<Self, String> {
        let configured_resource = configured_public_url
            .map(normalize_public_mcp_url)
            .transpose()?;
        let fallback_resource = normalize_public_mcp_url(fallback_public_url)?;
        Ok(Self::with_control(
            application,
            workspace_id,
            Arc::new(AtomicI64::new(1)),
            server_auth,
            Arc::new(OAuthState::new(OAuthSigningKey::generate()?, None, None)),
            configured_resource,
            None,
            BTreeMap::new(),
            McpServerPermissionConfig::default(),
            PromptLayer::default(),
            fallback_resource,
            true,
            false,
            None,
        ))
    }

    pub(crate) async fn load(
        application: Application,
        workspace_id: i64,
        server_auth: ServerAuth,
        database: Arc<ServerStateDb>,
        startup: McpServerStartupConfig<'_>,
    ) -> Result<Self, String> {
        let persisted = database
            .get_json::<PersistedMcpServerControl>(KV_KEY_MCP_SERVER_CONTROL)
            .await?;
        let had_persisted_control = persisted.is_some();
        let (
            mut enabled,
            advertise_read_only,
            configured_public_url,
            configured_issuer_url,
            plugin_overrides,
            permissions,
            prompts,
        ) = match persisted.as_ref() {
            Some(persisted) => (
                persisted.enabled,
                persisted.advertise_read_only,
                persisted.public_url.clone(),
                persisted.oauth_issuer_url.clone(),
                persisted.plugin_overrides.clone(),
                persisted.permissions.clone(),
                persisted.prompts.clone(),
            ),
            None => (
                true,
                false,
                None,
                None,
                BTreeMap::new(),
                McpServerPermissionConfig::default(),
                PromptLayer::default(),
            ),
        };
        permissions.validate()?;
        prompts.validate().map_err(|error| error.to_string())?;
        let credential_changed = persisted.as_ref().is_some_and(|control| {
            control.server_password_fingerprint != server_auth.credential_fingerprint()
        });
        let mut configured_resource = configured_public_url
            .map(|value| normalize_public_mcp_url(value.as_str()))
            .transpose()?;
        let mut configured_issuer = configured_issuer_url
            .map(|value| normalize_oauth_issuer_url(value.as_str()))
            .transpose()?;
        let persisted_effective = (
            enabled,
            configured_resource.clone(),
            configured_issuer.clone(),
        );

        // Explicit process configuration is authoritative on every startup,
        // not only on a brand-new database. This is essential for immutable
        // deployments where a domain, OAuth mode, or policy is changed through
        // environment variables and the existing state volume is retained.
        if let Some(value) = startup.enabled {
            enabled = value;
        }
        if let Some(public_url) = startup.public_url {
            configured_resource = Some(normalize_public_mcp_url(public_url)?);
            if startup.oauth_issuer_url.is_none() {
                // An explicit deployment resource without a matching issuer
                // override selects the simple same-origin topology and keeps
                // the effective connector identity internally coherent.
                configured_issuer = None;
            }
        }
        if let Some(oauth_issuer_url) = startup.oauth_issuer_url {
            configured_issuer = Some(normalize_oauth_issuer_url(oauth_issuer_url)?);
        }
        if let Some(server_url) = startup.server_url {
            if startup.public_url.is_some() || startup.oauth_issuer_url.is_some() {
                return Err(
                    "MCP server URL cannot be combined with explicit public/issuer URL overrides"
                        .to_owned(),
                );
            }
            configured_resource = Some(append_public_endpoint(
                &normalize_agena_server_url(server_url)?,
                MCP_PATH,
            ));
            configured_issuer = None;
        }
        let effective_control = (
            enabled,
            configured_resource.clone(),
            configured_issuer.clone(),
        );
        let control_changed = !had_persisted_control
            || persisted_effective != effective_control
            || credential_changed;
        let fallback_resource = normalize_public_mcp_url(startup.fallback_public_url)?;
        if enabled {
            let effective_resource = configured_resource
                .as_deref()
                .unwrap_or(fallback_resource.as_str());
            validate_managed_oauth_identity(effective_resource, configured_issuer.as_deref())?;
        }
        let signing_key = load_or_create_oauth_signing_key(
            agena_secret_store::FileSecretStore::new("server.oauth"),
        )
        .await?;
        let persisted_runtime = database
            .get_json::<PersistedOAuthRuntime>(KV_KEY_MCP_OAUTH_RUNTIME)
            .await?;
        let oauth_runtime = if control_changed {
            None
        } else {
            persisted_runtime
        };
        let state = Self::with_control(
            application,
            workspace_id,
            Arc::new(AtomicI64::new(1)),
            server_auth,
            Arc::new(OAuthState::new(
                signing_key,
                Some(Arc::clone(&database)),
                oauth_runtime,
            )),
            configured_resource.clone(),
            configured_issuer.clone(),
            plugin_overrides.clone(),
            permissions.clone(),
            prompts.clone(),
            fallback_resource,
            enabled,
            advertise_read_only,
            Some(Arc::clone(&database)),
        );

        if control_changed {
            // Tokens, refresh families, and clients are bound to
            // the previous resource/issuer/policy. Never carry them across an
            // environment-driven deployment identity change.
            state.clear_oauth_runtime_state().await?;
        }
        // Persist normalized values so a later restart without the explicit
        // environment still has one coherent connector identity. Do
        // this after invalidating the previous OAuth runtime: if the control
        // write fails, the previous identity with cleared tokens is safer than
        // a new identity accidentally retaining prior token state.
        if control_changed {
            state
                .persist_control(
                    enabled,
                    advertise_read_only,
                    configured_resource,
                    configured_issuer,
                    plugin_overrides,
                    permissions,
                    prompts,
                )
                .await?;
        }
        Ok(state)
    }

    #[allow(clippy::too_many_arguments)]
    fn with_control(
        application: Application,
        workspace_id: i64,
        next_call_id: Arc<AtomicI64>,
        server_auth: ServerAuth,
        oauth: Arc<OAuthState>,
        configured_resource: Option<String>,
        configured_issuer: Option<String>,
        plugin_overrides: BTreeMap<String, bool>,
        permissions: McpServerPermissionConfig,
        prompts: PromptLayer,
        fallback_resource: String,
        enabled: bool,
        advertise_read_only: bool,
        database: Option<Arc<ServerStateDb>>,
    ) -> Self {
        Self {
            application,
            workspace_id,
            next_call_id,
            server_auth,
            oauth,
            media: Arc::new(EphemeralMediaStore::new()),
            control: Arc::new(McpControlState {
                enabled: std::sync::atomic::AtomicBool::new(enabled),
                advertise_read_only: std::sync::atomic::AtomicBool::new(advertise_read_only),
                configured_resource: RwLock::new(configured_resource),
                configured_issuer: RwLock::new(configured_issuer),
                plugin_overrides: RwLock::new(plugin_overrides),
                permissions: RwLock::new(permissions),
                prompts: RwLock::new(prompts),
                database,
                update_lock: tokio::sync::Mutex::new(()),
            }),
            fallback_resource,
        }
    }

    fn is_enabled(&self) -> bool {
        self.control.enabled.load(Ordering::Acquire)
    }

    pub(super) fn advertise_read_only(&self) -> bool {
        self.control.advertise_read_only.load(Ordering::Acquire)
    }

    fn configured_public_url(&self) -> Option<String> {
        self.control
            .configured_resource
            .read()
            .expect("MCP configured URL lock poisoned")
            .clone()
    }

    fn configured_oauth_issuer_url(&self) -> Option<String> {
        self.control
            .configured_issuer
            .read()
            .expect("MCP OAuth issuer lock poisoned")
            .clone()
    }

    fn plugin_overrides(&self) -> BTreeMap<String, bool> {
        self.control
            .plugin_overrides
            .read()
            .expect("MCP plugin overrides lock poisoned")
            .clone()
    }

    fn permissions(&self) -> McpServerPermissionConfig {
        self.control
            .permissions
            .read()
            .expect("MCP permissions lock poisoned")
            .clone()
    }

    fn prompts(&self) -> PromptLayer {
        self.control
            .prompts
            .read()
            .expect("MCP prompts lock poisoned")
            .clone()
    }

    fn resolved_mcp_instructions(&self) -> Option<String> {
        let layer = self.prompts();
        match self.application.resolve_mcp_instructions(&layer) {
            Ok(resolution) => {
                let text = resolution.text.trim();
                (!text.is_empty()).then(|| text.to_owned())
            }
            Err(error) => {
                tracing::warn!(%error, "failed to resolve MCP server instructions");
                None
            }
        }
    }

    async fn exposed_tool_auth_requirements(&self) -> HashMap<String, bool> {
        let overrides = self.plugin_overrides();
        let mut requirements = HashMap::<String, bool>::new();
        for tool in self
            .application
            .list_operator_tools()
            .await
            .into_iter()
            .filter(|tool| {
                is_stateless_mcp_tool_exposed_with_overrides(
                    tool.stateless_mcp_metadata(),
                    &overrides,
                )
            })
        {
            let requires_auth =
                mcp_tool_access(tool.stateless_mcp_metadata()) == McpToolAccess::OAuth;
            for name in [tool.name.as_str(), tool.canonical_name()] {
                requirements
                    .entry(name.to_owned())
                    .and_modify(|required| *required |= requires_auth)
                    .or_insert(requires_auth);
            }
        }
        requirements
    }

    fn accepts_host(&self, authority: &str) -> bool {
        let authority = authority.trim().trim_end_matches('.').to_ascii_lowercase();
        if authority.is_empty() {
            return false;
        }
        if authority_host(authority.as_str())
            .as_deref()
            .is_some_and(is_loopback_host_name)
        {
            return true;
        }
        self.identity_urls()
            .into_iter()
            .any(|url| authority_matches_url(authority.as_str(), url.as_str()))
    }

    fn accepts_origin(&self, origin: &str) -> bool {
        accepts_origin_for_identity(
            origin,
            self.fallback_resource.as_str(),
            self.configured_public_url().as_deref(),
            self.configured_oauth_issuer_url().as_deref(),
        )
    }

    fn identity_urls(&self) -> Vec<String> {
        let mut urls = vec![self.fallback_resource.clone()];
        if let Some(resource) = self.configured_public_url() {
            urls.push(resource);
        }
        if let Some(issuer) = self.configured_oauth_issuer_url() {
            urls.push(issuer);
        }
        urls
    }

    fn public_resource(&self, headers: &HeaderMap) -> String {
        let configured_resource = self.configured_public_url();
        self.public_resource_with_configured(headers, configured_resource.as_deref())
    }

    fn public_resource_with_configured(
        &self,
        _headers: &HeaderMap,
        configured_resource: Option<&str>,
    ) -> String {
        configured_resource
            .map(str::to_owned)
            .unwrap_or_else(|| self.fallback_resource.clone())
    }

    fn issuer_for_headers(&self, headers: &HeaderMap) -> String {
        self.configured_oauth_issuer_url()
            .unwrap_or_else(|| issuer_for_resource(self.public_resource(headers).as_str()))
    }

    fn public_media_base_url(&self, headers: &HeaderMap) -> String {
        media_base_url_for_resource(self.public_resource(headers).as_str())
    }

    fn readiness(&self, headers: &HeaderMap) -> McpReadiness {
        let mut warnings = Vec::new();
        let resource = self.public_resource(headers);

        if !self.is_enabled() {
            warnings.push("MCP server is disabled.".to_owned());
        }
        if !is_https_resource(resource.as_str()) && !is_loopback_resource(resource.as_str()) {
            warnings.push(
                "ChatGPT requires a canonical remote HTTPS MCP resource URL. Configure a public HTTPS endpoint or Secure MCP Tunnel before connecting it.".to_owned(),
            );
        }
        if matches!(self.server_auth, ServerAuth::Disabled) {
            warnings.push(
                "Server password is not configured. Set AGENA_SERVER_PASSWORD or --password and restart Agena to enable MCP OAuth authorization.".to_owned(),
            );
        }
        if let Err(error) = validate_managed_oauth_identity(
            resource.as_str(),
            self.configured_oauth_issuer_url().as_deref(),
        ) {
            warnings.push(error);
        }

        McpReadiness {
            ready: warnings.is_empty(),
            warnings,
        }
    }

    pub(crate) fn log_startup_status(&self) {
        let headers = HeaderMap::new();
        let resource = self.public_resource(&headers);
        let issuer = self.issuer_for_headers(&headers);
        let readiness = self.readiness(&headers);
        tracing::info!(
            target: "agena::server::mcp",
            enabled = self.is_enabled(),
            resource = %resource,
            issuer = %issuer,
            ready = readiness.ready,
            "Agena MCP server configured"
        );
        for warning in readiness.warnings {
            tracing::warn!(
                target: "agena::server::mcp",
                warning = %warning,
                "Agena MCP deployment needs attention"
            );
        }
    }

    fn next_call_id(&self) -> i64 {
        self.next_call_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn verify_oauth_password(
        &self,
        candidate: &str,
        headers: &HeaderMap,
    ) -> Result<(), OAuthPasswordError> {
        auth::verify_password_for_oauth_async(
            self.server_auth.clone(),
            candidate.to_owned(),
            headers.clone(),
        )
        .await
    }

    async fn clear_oauth_runtime_state(&self) -> Result<(), String> {
        self.oauth.clear_runtime().await
    }

    fn configured_server_url(&self) -> Option<String> {
        self.configured_public_url()
            .map(|url| issuer_for_resource(&url))
    }

    async fn build_mcp_plugin_controls(
        &self,
        overrides: &BTreeMap<String, bool>,
    ) -> Vec<McpServerPluginControl> {
        let tools = self.application.list_operator_tools().await;
        let plugin_meta: HashMap<String, (Option<String>, Option<String>)> = match self
            .application
            .query_plugin_management(agena_api::management::PluginQuery::List)
            .await
        {
            Ok(value) => serde_json::from_value::<agena_api::resource::PluginListResponse>(value)
                .map(|response| {
                    response
                        .items
                        .into_iter()
                        .map(|item| {
                            (
                                item.status.plugin_id.to_string(),
                                (item.display_name, item.summary),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => HashMap::new(),
        };

        struct PluginCounts {
            default_enabled: bool,
            tool_count: usize,
            exposed_tool_count: usize,
        }

        let mut grouped = BTreeMap::<String, PluginCounts>::new();
        for tool in tools {
            let plugin_id = tool.plugin_id.trim();
            if plugin_id.is_empty() || !tool.mcp_exposure.is_supported() {
                continue;
            }
            let entry = grouped.entry(plugin_id.to_owned()).or_insert(PluginCounts {
                default_enabled: false,
                tool_count: 0,
                exposed_tool_count: 0,
            });
            entry.tool_count += 1;
            if tool.mcp_exposure.is_exposed_by_default() {
                entry.default_enabled = true;
            }
            if tool
                .mcp_exposure
                .is_enabled_with_override(overrides.get(plugin_id).copied())
            {
                entry.exposed_tool_count += 1;
            }
        }

        grouped
            .into_iter()
            .map(|(plugin_id, counts)| {
                let enabled = overrides
                    .get(&plugin_id)
                    .copied()
                    .unwrap_or(counts.default_enabled);
                let (display_name, summary) =
                    plugin_meta.get(&plugin_id).cloned().unwrap_or((None, None));
                McpServerPluginControl {
                    plugin_id,
                    display_name,
                    summary,
                    default_enabled: counts.default_enabled,
                    enabled,
                    tool_count: counts.tool_count,
                    exposed_tool_count: counts.exposed_tool_count,
                }
            })
            .collect()
    }

    async fn control_status(&self, headers: &HeaderMap) -> McpServerControlResponse {
        let resource_url = self.public_resource(headers);
        let issuer = self.issuer_for_headers(headers);
        let readiness = self.readiness(headers);
        let plugins = self
            .build_mcp_plugin_controls(&self.plugin_overrides())
            .await;
        McpServerControlResponse {
            enabled: self.is_enabled(),
            advertise_read_only: self.advertise_read_only(),
            server_url: self.configured_server_url(),
            public_url: self.configured_public_url(),
            oauth_issuer_url: self.configured_oauth_issuer_url(),
            resource_url: resource_url.clone(),
            ready: readiness.ready,
            warnings: readiness.warnings.clone(),
            plugins,
            permissions: self.permissions(),
            prompts: self.prompts(),
            resolved_instructions: self.resolved_mcp_instructions(),
            oauth: McpOAuthControlStatus {
                configured: matches!(self.server_auth, ServerAuth::Enabled(_)),
                password_configured: matches!(self.server_auth, ServerAuth::Enabled(_)),
                password_source: "server".to_owned(),
                ready: readiness.ready,
                authorization_server_kind: "agena-managed".to_owned(),
                registration_methods: vec!["cimd".to_owned(), "dcr".to_owned()],
                // The current Agena token endpoint implements the public
                // client/PKCE flow only. Do not advertise private_key_jwt
                // until assertion signature and replay validation are live;
                // ChatGPT uses this metadata to choose its token client
                // authentication method.
                token_endpoint_auth_methods: vec!["none".to_owned()],
                pkce_methods: vec!["S256".to_owned()],
                oidc_supported: false,
                warnings: readiness.warnings.clone(),
                scope: DEFAULT_OAUTH_SCOPE.to_owned(),
                issuer: issuer.clone(),
                authorization_endpoint: append_public_endpoint(&issuer, "/oauth/authorize"),
                token_endpoint: append_public_endpoint(&issuer, "/oauth/token"),
                revocation_endpoint: append_public_endpoint(&issuer, "/oauth/revoke"),
                protected_resource_metadata: protected_resource_metadata_url(&resource_url),
                authorization_server_metadata: authorization_server_metadata_url(&issuer),
                jwks_uri: append_public_endpoint(&issuer, "/oauth/jwks.json"),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_control(
        &self,
        enabled: bool,
        advertise_read_only: bool,
        public_url: Option<String>,
        oauth_issuer_url: Option<String>,
        plugin_overrides: BTreeMap<String, bool>,
        permissions: McpServerPermissionConfig,
        prompts: PromptLayer,
    ) -> Result<(), String> {
        let database = self
            .control
            .database
            .as_ref()
            .ok_or_else(|| "MCP server control persistence is unavailable".to_owned())?;
        database
            .set_json(
                KV_KEY_MCP_SERVER_CONTROL,
                PersistedMcpServerControl {
                    enabled,
                    advertise_read_only,
                    public_url,
                    oauth_issuer_url,
                    server_password_fingerprint: self.server_auth.credential_fingerprint(),
                    plugin_overrides,
                    permissions,
                    prompts,
                },
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_control(
        &self,
        enabled: bool,
        advertise_read_only: bool,
        configured_resource: Option<String>,
        configured_issuer: Option<String>,
        plugin_overrides: BTreeMap<String, bool>,
        permissions: McpServerPermissionConfig,
        prompts: PromptLayer,
    ) -> Result<(), String> {
        let _guard = self.control.update_lock.lock().await;
        let previous_enabled = self.is_enabled();
        let previous_advertise_read_only = self.advertise_read_only();
        let previous_resource = self.configured_public_url();
        let previous_issuer = self.configured_oauth_issuer_url();
        let previous_overrides = self.plugin_overrides();
        let previous_permissions = self.permissions();
        let previous_prompts = self.prompts();
        let oauth_identity_changed = previous_enabled != enabled
            || previous_resource != configured_resource
            || previous_issuer != configured_issuer;
        let advertise_read_only_changed = previous_advertise_read_only != advertise_read_only;
        let overrides_changed = previous_overrides != plugin_overrides;
        let permissions_changed = previous_permissions != permissions;
        let prompts_changed = previous_prompts != prompts;
        if oauth_identity_changed {
            // Invalidate the previous token/client state before committing a
            // new public identity or policy. A later persistence failure then
            // leaves the previous control with no valid stale credentials.
            self.clear_oauth_runtime_state().await?;
        }
        if oauth_identity_changed
            || advertise_read_only_changed
            || overrides_changed
            || permissions_changed
            || prompts_changed
        {
            self.persist_control(
                enabled,
                advertise_read_only,
                configured_resource.clone(),
                configured_issuer.clone(),
                plugin_overrides.clone(),
                permissions.clone(),
                prompts.clone(),
            )
            .await?;
            self.control.enabled.store(enabled, Ordering::Release);
            self.control
                .advertise_read_only
                .store(advertise_read_only, Ordering::Release);
            *self
                .control
                .configured_resource
                .write()
                .expect("MCP configured URL lock poisoned") = configured_resource;
            *self
                .control
                .configured_issuer
                .write()
                .expect("MCP OAuth issuer lock poisoned") = configured_issuer;
            *self
                .control
                .plugin_overrides
                .write()
                .expect("MCP plugin overrides lock poisoned") = plugin_overrides;
            *self
                .control
                .permissions
                .write()
                .expect("MCP permissions lock poisoned") = permissions;
            *self
                .control
                .prompts
                .write()
                .expect("MCP prompts lock poisoned") = prompts;
        }
        drop(_guard);
        Ok(())
    }
}

pub(crate) use agena_api::server_control::{
    McpOAuthControlStatus, McpServerControlResponse, McpServerPermissionConfig,
    McpServerPluginControl, PromptLayer, UpdateMcpServerControlRequest,
};

struct McpServerControlBridge {
    state: std::sync::Weak<McpServerState>,
}

impl agena_application::server_control::ServerControlPort for McpServerControlBridge {
    fn mcp_status(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<McpServerControlResponse, agena_application::ApplicationError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(|| {
                agena_application::ApplicationError::service_unavailable(
                    "The MCP server listener has stopped.",
                )
            })?;
            Ok(state.control_status(&HeaderMap::new()).await)
        })
    }

    fn update_mcp(
        &self,
        request: UpdateMcpServerControlRequest,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<McpServerControlResponse, agena_application::ApplicationError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(|| {
                agena_application::ApplicationError::service_unavailable(
                    "The MCP server listener has stopped.",
                )
            })?;
            state.apply_control_request(request).await
        })
    }
}

#[derive(Debug)]
struct McpControlValidationError(String);

impl std::fmt::Display for McpControlValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for McpControlValidationError {}

impl McpServerState {
    /// The listener owns this state; the application keeps only a weak adapter.
    pub(crate) fn install_application_control(self: &Arc<Self>) {
        self.application
            .install_server_control(Arc::new(McpServerControlBridge {
                state: Arc::downgrade(self),
            }));
    }

    async fn apply_control_request(
        &self,
        request: UpdateMcpServerControlRequest,
    ) -> Result<McpServerControlResponse, agena_application::ApplicationError> {
        let invalid = |error| {
            agena_application::ApplicationError::bad_request_error(&McpControlValidationError(
                error,
            ))
        };
        let enabled = request.enabled.unwrap_or_else(|| self.is_enabled());
        let advertise_read_only = request
            .advertise_read_only
            .unwrap_or_else(|| self.advertise_read_only());
        let (configured_resource, configured_issuer) = resolve_control_identity(
            &request,
            self.configured_public_url(),
            self.configured_oauth_issuer_url(),
        )
        .map_err(invalid)?;
        let headers = HeaderMap::new();
        if enabled {
            let effective_resource =
                self.public_resource_with_configured(&headers, configured_resource.as_deref());
            validate_managed_oauth_identity(
                effective_resource.as_str(),
                configured_issuer.as_deref(),
            )
            .map_err(invalid)?;
        }
        let mut plugin_overrides = self.plugin_overrides();
        if let Some(updates) = request.plugin_overrides {
            let supported_defaults: HashMap<String, bool> = self
                .build_mcp_plugin_controls(&BTreeMap::new())
                .await
                .into_iter()
                .map(|plugin| (plugin.plugin_id, plugin.default_enabled))
                .collect();
            for (plugin_id, desired) in updates {
                let Some(&default_enabled) = supported_defaults.get(&plugin_id) else {
                    return Err(invalid(format!(
                        "plugin '{plugin_id}' does not support MCP exposure"
                    )));
                };
                if desired == default_enabled {
                    plugin_overrides.remove(&plugin_id);
                } else {
                    plugin_overrides.insert(plugin_id, desired);
                }
            }
        }
        let permissions = match request.permissions {
            Some(permissions) => {
                permissions.validate().map_err(invalid)?;
                permissions
            }
            None => self.permissions(),
        };
        let prompts = match request.prompts {
            Some(prompts) => {
                prompts
                    .validate()
                    .map_err(|error| invalid(error.to_string()))?;
                self.application
                    .resolve_mcp_instructions(&prompts)
                    .map_err(|error| invalid(error.to_string()))?;
                prompts
            }
            None => self.prompts(),
        };
        self.update_control(
            enabled,
            advertise_read_only,
            configured_resource,
            configured_issuer,
            plugin_overrides,
            permissions,
            prompts,
        )
        .await
        .map_err(agena_application::ApplicationError::internal)?;
        Ok(self.control_status(&headers).await)
    }
}

pub(crate) async fn get_mcp_server_control(State(state): State<Arc<crate::AppState>>) -> Response {
    match state.application.mcp_server_control().await {
        Ok(status) => json_no_store(StatusCode::OK, status),
        Err(error) => application_control_error(error),
    }
}

pub(crate) async fn update_mcp_server_control(
    State(state): State<Arc<crate::AppState>>,
    Json(request): Json<UpdateMcpServerControlRequest>,
) -> Response {
    match state.application.update_mcp_server_control(request).await {
        Ok(status) => json_no_store(StatusCode::OK, status),
        Err(error) => application_control_error(error),
    }
}

fn application_control_error(error: agena_application::ApplicationError) -> Response {
    let status = match error.failure.category {
        agena_failure::FailureCategory::InvalidInput => StatusCode::BAD_REQUEST,
        agena_failure::FailureCategory::DependencyUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    control_error(status, error.failure.user.fallback.clone())
}

fn resolve_control_identity(
    request: &UpdateMcpServerControlRequest,
    current_resource: Option<String>,
    current_issuer: Option<String>,
) -> Result<(Option<String>, Option<String>), String> {
    if let Some(server_url) = &request.server_url {
        if request.public_url.is_some() || request.oauth_issuer_url.is_some() {
            return Err("serverUrl cannot be combined with publicUrl or oauthIssuerUrl".to_owned());
        }
        let resource = server_url
            .as_deref()
            .map(normalize_agena_server_url)
            .transpose()?
            .map(|url| append_public_endpoint(&url, MCP_PATH));
        return Ok((resource, None));
    }
    let configured_resource = match &request.public_url {
        None => current_resource,
        Some(None) => None,
        Some(Some(value)) => Some(normalize_public_mcp_url(value)?),
    };
    let configured_issuer = match &request.oauth_issuer_url {
        None => current_issuer,
        Some(None) => None,
        Some(Some(value)) => Some(normalize_oauth_issuer_url(value)?),
    };
    Ok((configured_resource, configured_issuer))
}

fn control_error(status: StatusCode, error: String) -> Response {
    json_no_store(
        status,
        serde_json::json!({
            "error": error,
            "code": "mcp_server_control_error",
        }),
    )
}

fn mcp_auth_disabled() -> Response {
    let mut response = StatusCode::NOT_FOUND.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Build the MCP Streamable HTTP route and its OAuth surface.
///
/// The route table is fixed and always serves the same protocol surface: OAuth
/// discovery, the built-in authorization server, and `/mcp`. There is no
/// authentication mode to switch at runtime; whether a given tool call needs a
/// bearer token is decided per tool (see `mcp_tool_access`). The only remaining
/// runtime switch is the MCP kill switch, which removes the whole surface when
/// the server is disabled.
pub(crate) fn router(state: Arc<McpServerState>) -> Router {
    // MCP 2024-11-05 and 2025 clients omit the 2026-07-28 protocolVersion
    // metadata. rmcp still requires metadata for server/discover and declared
    // 2026-07-28 requests, and enforces SEP-2243 headers for 2026-07-28.
    let stream_config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        // Agena checks Host and Origin against the live public URL.
        .disable_allowed_hosts();

    let service = agena_mcp_server::streamable_http_service(
        ApplicationMcpBackend {
            state: Arc::clone(&state),
        },
        stream_config,
    );
    let protected_mcp = Router::new()
        .nest_service(MCP_PATH, service)
        .layer(middleware::from_fn(normalize_mcp_post_headers))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_mcp_bearer,
        ))
        // The standard MCP tool model still does not include the Apps SDK's
        // top-level `securitySchemes` extension. Rewrite only tools/list at the
        // HTTP boundary; all protocol negotiation and modern stateless
        // discovery are handled by rmcp 3.x itself.
        .layer(middleware::from_fn(rewrite_tool_security_schemes))
        // Keep a safe request/response breadcrumb at the MCP boundary (inside
        // enable/host guards so disabled or untrusted requests never buffer a
        // body, and outside auth/media normalization so 401/406/400/405/200
        // statuses are all visible in stderr logs without leaking secrets).
        .layer(middleware::from_fn(trace_mcp_http_request))
        .with_state(Arc::clone(&state));

    let oauth_routes = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            axum::routing::get(protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            axum::routing::get(protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/{*path}",
            axum::routing::get(protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            axum::routing::get(authorization_server_metadata),
        )
        .route("/.well-known/jwks.json", axum::routing::get(jwks))
        .route("/oauth/jwks.json", axum::routing::get(jwks))
        .route(
            "/oauth/authorize",
            axum::routing::get(authorize_get).post(authorize_post),
        )
        .route("/oauth/token", axum::routing::post(token))
        .route("/oauth/revoke", axum::routing::post(revoke))
        .route("/register", axum::routing::post(register_client))
        .with_state(Arc::clone(&state));

    let media_routes = Router::new()
        .route(MCP_MEDIA_ROUTE, axum::routing::get(serve_mcp_media))
        .with_state(Arc::clone(&state));

    Router::new()
        .merge(oauth_routes)
        .merge(media_routes)
        .merge(protected_mcp)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            validate_mcp_host_origin,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_mcp_enabled,
        ))
        .with_state(state)
}
