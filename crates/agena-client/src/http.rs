//! REST client. Wraps `reqwest` and serializes [`agena_api`] commands/queries
//! into the current endpoints.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

#[cfg(test)]
use agena_api::resource::{
    SavedProviderAdapterModelsRequest,
    auth::{
        CredentialId, ProviderConfigDraft, ProviderStudioDraftModelsRequest,
        ProviderStudioSaveResult,
    },
};
use agena_api::{
    commands::{Command, CommandResult},
    notifications::Notification,
    queries::{Query, QueryResult},
    resource::{HealthResponse, auth::ProviderStudioSaveValidationResponse},
};
use futures_util::{StreamExt, TryStreamExt as _};
use portable_atomic::AtomicU64;
use secrecy::ExposeSecret as _;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_sse_codec::{Frame as SseFrame, SseDecoder};
use tokio_util::{codec::FramedRead, io::StreamReader};

use crate::error::ClientError;
use crate::ws::SubscriptionEvent;

mod archive;
mod assistant;
mod auth;
mod bot;
mod config;
mod content;
mod inline_ui;
mod integrations;
mod mcp_connections;
mod providers;
mod sessions;
mod skills;
mod subscriptions;
#[cfg(test)]
mod tests;
mod workspace;

pub use content::ContentSubscription;
pub use inline_ui::InlineUiSubscription;
pub use subscriptions::{BtwSubscription, NotificationSubscription, SessionConnection};

use auth::{ClientAuthentication, is_local_server, read_response_text_bounded, response_json};
use subscriptions::{CachedRead, ResourceReadGate, ResourceReads};
#[cfg(test)]
use workspace::{download_filename, sanitize_download_filename};

const MAX_JSON_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_BINARY_RESPONSE_BYTES: usize = 100 * 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// REST client with bounded shared read caches. Holds a `reqwest::Client` and the base URL like
/// `http://localhost:7878`.
#[derive(Clone)]
/// HTTP client for the Agena runtime API.
pub struct AgenaClient {
    base_url: url::Url,
    http: reqwest::Client,
    authentication: Arc<ClientAuthentication>,
    reads: Arc<tokio::sync::Mutex<ResourceReads>>,
    revision_check: Arc<tokio::sync::Mutex<()>>,
    read_limit: Arc<tokio::sync::Semaphore>,
}

impl fmt::Debug for AgenaClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgenaClient")
            .field("base_url", &self.base_url)
            .field("authentication", &self.authentication.kind())
            .finish_non_exhaustive()
    }
}

impl AgenaClient {
    /// Creates a new `AgenaClient` targeting `base_url` without verifying connectivity yet.
    pub fn new(base_url: impl AsRef<str>) -> Result<Self, ClientError> {
        let base_url = url::Url::parse(base_url.as_ref())
            .map_err(|e| ClientError::Transport(format!("invalid base url: {e}")))?;
        let mut http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
        // Local control-plane traffic must reach this machine even when a
        // shell has HTTP(S)/ALL_PROXY set without NO_PROXY. Keep the normal
        // proxy behavior for explicitly configured remote Agena servers.
        if is_local_server(&base_url) {
            http = http.no_proxy();
        }
        Ok(Self {
            base_url,
            http: http.build()?,
            authentication: Arc::new(ClientAuthentication::anonymous()),
            reads: Arc::new(tokio::sync::Mutex::new(ResourceReads::default())),
            revision_check: Arc::new(tokio::sync::Mutex::new(())),
            read_limit: Arc::new(tokio::sync::Semaphore::new(4)),
        })
    }

    /// Attaches a bearer token used to authenticate subsequent HTTP requests.
    pub fn with_bearer_token(mut self, token: impl AsRef<str>) -> Result<Self, ClientError> {
        self.authentication = Arc::new(ClientAuthentication::static_bearer(token.as_ref())?);
        self.reads = Arc::new(tokio::sync::Mutex::new(ResourceReads::default()));
        Ok(self)
    }

    fn with_password_session(mut self, password: &str, token: &str) -> Result<Self, ClientError> {
        self.authentication = Arc::new(ClientAuthentication::password_session(password, token)?);
        self.reads = Arc::new(tokio::sync::Mutex::new(ResourceReads::default()));
        Ok(self)
    }

    /// Connect to a server, validate its public identity, and
    /// optionally authenticate using an ephemeral bearer token or server password.
    /// Password login exchanges the password for an in-memory session token;
    /// neither secret is written to endpoint discovery metadata.
    pub async fn connect_server(
        base_url: impl AsRef<str>,
        bearer_token: Option<&str>,
        password: Option<&str>,
    ) -> Result<Self, ClientError> {
        if bearer_token.is_some() && password.is_some() {
            return Err(ClientError::Protocol(
                "pass either a server token or password, not both".to_owned(),
            ));
        }
        let client = Self::new(base_url)?;
        client.server_identity().await?;
        if let Some(token) = bearer_token {
            return client.with_bearer_token(token);
        }
        if let Some(password) = password {
            let token = client.create_server_session(password).await?;
            return client.with_password_session(password, token.as_str());
        }
        Ok(client)
    }

    async fn create_server_session(&self, password: &str) -> Result<String, ClientError> {
        if password.trim().is_empty() {
            return Err(ClientError::Protocol(
                "server password must not be empty".to_owned(),
            ));
        }
        let response = self
            .http
            .post(self.endpoint("/auth/session"))
            .json(&serde_json::json!({ "password": password }))
            .send()
            .await?;
        let status = response.status();
        let body = read_response_text_bounded(
            response,
            MAX_ERROR_RESPONSE_BYTES,
            "server authentication response",
        )
        .await?;
        let value = response_json(body.as_bytes(), status, "server authentication")?;
        if !status.is_success() {
            if let Ok(api) = serde_json::from_value::<agena_api::error::ApiError>(value.clone()) {
                return Err(ClientError::Api(api));
            }
            return Err(ClientError::Protocol(format!(
                "HTTP {status} authentication error did not use the shared API envelope"
            )));
        }
        value
            .get("token")
            .and_then(serde_json::Value::as_str)
            .filter(|token| !token.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                ClientError::Protocol("server authentication returned no bearer token".to_owned())
            })
    }

    fn request_builder<Body: serde::Serialize + ?Sized>(
        &self,
        method: reqwest::Method,
        url: url::Url,
        body: Option<&Body>,
        accept: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let bounded_read = method == reqwest::Method::GET
            && !matches!(accept, Some("text/event-stream" | "application/x-ndjson"));
        let mut request = self.http.request(method, url);
        // Ordinary snapshots must release in-flight UI guards even if a peer
        // stops sending. Streaming/long-running mutation requests have their
        // own lifecycle instead of this total timeout.
        if bounded_read {
            request = request.timeout(std::time::Duration::from_secs(30));
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        if let Some(accept) = accept {
            request = request.header(reqwest::header::ACCEPT, accept);
        }
        if let Some(bearer) = self.authentication.bearer() {
            request = request.header(reqwest::header::AUTHORIZATION, bearer);
        }
        request
    }

    /// Refresh a password-derived bearer token exactly once for a generation.
    ///
    /// A server restart invalidates every process-local session token. Many
    /// concurrent TUI refreshes may observe the resulting 401 together, so a
    /// shared mutex elects one password exchange while the generation check
    /// lets the remaining requests reuse its new token without repeating the
    /// login. Static bearer credentials are never reinterpreted as passwords.
    async fn refresh_password_session(
        &self,
        observed_generation: u64,
    ) -> Result<bool, ClientError> {
        let Some(password) = self.authentication.password.as_ref() else {
            return Ok(false);
        };
        let _refresh = self.authentication.refresh.lock().await;
        if self.authentication.generation.load(Ordering::Acquire) != observed_generation {
            return Ok(true);
        }
        let token = self.create_server_session(password.expose_secret()).await?;
        self.authentication.replace_bearer(token.as_str())?;
        Ok(true)
    }

    /// Send one replayable REST/SSE handshake request and, for clients created
    /// from a server password, reauthenticate and replay it once after HTTP 401.
    /// Authentication middleware rejects a request before its handler runs, so
    /// replaying a mutation after this specific response cannot duplicate an
    /// accepted write.
    async fn send_request(
        &self,
        method: reqwest::Method,
        url: url::Url,
        body: Option<&serde_json::Value>,
        accept: Option<&str>,
    ) -> Result<reqwest::Response, ClientError> {
        self.send_request_with_headers(method, url, body, accept, reqwest::header::HeaderMap::new())
            .await
    }

    async fn send_request_with_headers<Body: serde::Serialize + Sync + ?Sized>(
        &self,
        method: reqwest::Method,
        url: url::Url,
        body: Option<&Body>,
        accept: Option<&str>,
        headers: reqwest::header::HeaderMap,
    ) -> Result<reqwest::Response, ClientError> {
        let observed_generation = self.authentication.generation.load(Ordering::Acquire);
        let response = self
            .request_builder(method.clone(), url.clone(), body, accept)
            .headers(headers.clone())
            .send()
            .await?;
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        if !self.refresh_password_session(observed_generation).await? {
            return Ok(response);
        }
        drop(response);
        Ok(self
            .request_builder(method, url, body, accept)
            .headers(headers)
            .send()
            .await?)
    }

    /// Returns the parsed base URL of the target Agena server.
    pub fn base_url(&self) -> &url::Url {
        &self.base_url
    }

    fn endpoint(&self, path: &str) -> url::Url {
        self.base_url
            .join(path.trim_start_matches('/'))
            .expect("valid endpoint")
    }

    fn endpoint_with_id(
        &self,
        path: &str,
        id: &str,
        suffix: &str,
    ) -> Result<url::Url, ClientError> {
        // URL parsing normalizes dot segments, which would change the target.
        if matches!(id, "" | "." | "..") {
            return Err(ClientError::Protocol(
                "invalid endpoint path segment".into(),
            ));
        }
        let id: String = url::form_urlencoded::byte_serialize(id.as_bytes())
            .map(|piece| if piece == "+" { "%20" } else { piece })
            .collect();
        Ok(self.endpoint(&format!("{path}/{id}{suffix}")))
    }

    fn append_live_scope(url: &mut url::Url, scope: &agena_api::Scope) {
        let mut q = url.query_pairs_mut();
        match scope {
            agena_api::Scope::Global => {}
            agena_api::Scope::Workspace { workspace_id } => {
                q.append_pair("scope_kind", "workspace");
                q.append_pair("workspace_id", &workspace_id.to_string());
            }
            agena_api::Scope::Session { session_id } => {
                q.append_pair("scope_kind", "session");
                q.append_pair("session_id", &session_id.to_string());
            }
        }
    }

    fn session_path(session_id: i64, suffix: &str) -> String {
        if agena_domain::is_acp_session_id(session_id) {
            format!("/api/v1/acp/sessions/{session_id}{suffix}")
        } else {
            format!("/api/v1/sessions/{session_id}{suffix}")
        }
    }

    fn changes_stream_url(&self, scope: &agena_api::Scope) -> url::Url {
        let path = match scope {
            agena_api::Scope::Session { session_id }
                if agena_domain::is_acp_session_id(*session_id) =>
            {
                "/api/v1/acp/changes/stream"
            }
            _ => "/api/v1/changes/stream",
        };
        let mut url = self.endpoint(path);
        Self::append_live_scope(&mut url, scope);
        url
    }

    async fn parse_json<T: serde::de::DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T, ClientError> {
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_JSON_RESPONSE_BYTES as u64)
        {
            return Err(ClientError::Protocol(format!(
                "JSON response exceeds the {} MiB limit",
                MAX_JSON_RESPONSE_BYTES / 1024 / 1024
            )));
        }
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if bytes.len().saturating_add(chunk.len()) > MAX_JSON_RESPONSE_BYTES {
                return Err(ClientError::Protocol(format!(
                    "JSON response exceeds the {} MiB limit",
                    MAX_JSON_RESPONSE_BYTES / 1024 / 1024
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        // Validate the complete JSON before projecting the typed response:
        // this preserves numeric checks even in unknown fields, last-
        // duplicate-field behavior, and the Protocol/Decode error boundary.
        // Value stays inside this boundary; callers receive T directly.
        let value = response_json(&bytes, status, "server API")?;
        if !status.is_success() {
            if status == reqwest::StatusCode::BAD_REQUEST
                && value.get("validation").is_some()
                && let Ok(error) =
                    serde_json::from_value::<ProviderStudioSaveValidationResponse>(value.clone())
            {
                return Err(ClientError::ProviderStudioValidation(Box::new(error)));
            }
            if let Ok(api) = serde_json::from_value::<agena_api::error::ApiError>(value.clone()) {
                return Err(ClientError::Api(api));
            }
            return Err(ClientError::Protocol(format!(
                "HTTP {status} error response did not use the shared API envelope"
            )));
        }
        Ok(serde_json::from_value(value)?)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        self.get_json_at(self.endpoint(path)).await
    }

    async fn get_json_at<T: serde::de::DeserializeOwned>(
        &self,
        url: url::Url,
    ) -> Result<T, ClientError> {
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Bodies are shared across panes, with exact URL ownership and bounded
    /// retention. SSE updates the clocks; a shared metadata check closes gaps.
    async fn conditional_json<T: serde::de::DeserializeOwned>(
        &self,
        resource: &str,
        url: url::Url,
        force: bool,
    ) -> Result<T, ClientError> {
        let path = format!("{resource}\n{url}");
        let (gate, required_generation) = {
            let mut reads = self.reads.lock().await;
            reads.read_sequence = reads.read_sequence.saturating_add(1);
            let required_generation = reads.read_sequence;
            reads.locks.retain(|_, lock| lock.strong_count() > 0);
            let gate = if let Some(gate) = reads.locks.get(&path).and_then(std::sync::Weak::upgrade)
            {
                gate
            } else {
                let gate = Arc::new(ResourceReadGate {
                    lock: tokio::sync::Mutex::new(()),
                    requested: AtomicU64::new(0),
                });
                reads.locks.insert(path.clone(), Arc::downgrade(&gate));
                gate
            };
            gate.requested
                .fetch_max(required_generation, Ordering::AcqRel);
            (gate, required_generation)
        };
        let _gate = gate.lock.lock().await;
        let (cached, due, live) = {
            let reads = self.reads.lock().await;
            (
                reads.bodies.get(&path).cloned(),
                reads
                    .checked_at
                    .is_none_or(|time| time.elapsed() >= Duration::from_secs(30)),
                reads.global_live_users.load(Ordering::Acquire) > 0,
            )
        };
        // The global feed covers project lists, not every conversation: Bot
        // sessions have no workspace and are intentionally excluded. Never let
        // that lease suppress an explicit conversation/part read for 30s.
        // Conditional HTTP reads stay cheap when the representation is current.
        let conversation = resource.starts_with("session:") || resource.starts_with("part:");
        let reuse = !force && live && !conversation;
        if cached.is_some() && due && reuse {
            let _check = self.revision_check.lock().await;
            let (keys, observations, due) = {
                let reads = self.reads.lock().await;
                let mut keys = reads
                    .bodies
                    .values()
                    .map(|body| body.resource.clone())
                    .collect::<Vec<_>>();
                keys.sort_unstable();
                keys.dedup();
                (
                    keys,
                    reads.versions.clone(),
                    reads
                        .checked_at
                        .is_none_or(|time| time.elapsed() >= Duration::from_secs(30)),
                )
            };
            if due && !keys.is_empty() {
                // A failed probe has the same shared cooldown as a successful
                // one; callers cannot turn an outage into a request loop.
                self.reads.lock().await.checked_at = Some(Instant::now());
                let mut check_url = self.endpoint("/api/v1/changes/revisions");
                check_url
                    .query_pairs_mut()
                    .append_pair("resources", &serde_json::to_string(&keys)?);
                let response = self
                    .send_request(reqwest::Method::GET, check_url, None, None)
                    .await?;
                let versions: BTreeMap<String, String> = self.parse_json(response).await?;
                let mut reads = self.reads.lock().await;
                for (key, token) in versions {
                    reads.observe(&key, &token, observations.get(&key).map(String::as_str));
                }
                reads.checked_at = Some(Instant::now());
            }
        }
        let observation = self.reads.lock().await.versions.get(resource).cloned();
        if (reuse
            || cached
                .as_ref()
                .is_some_and(|body| body.generation >= required_generation))
            && let Some(cached) = &cached
            && observation.as_deref() == Some(cached.token.as_str())
        {
            self.reads.lock().await.touch(&path);
            return Ok(serde_json::from_value(cached.value.clone())?);
        }
        let _permit = self
            .read_limit
            .acquire()
            .await
            .map_err(|_| ClientError::Protocol("display read limiter closed".into()))?;
        // Calls queued before dispatch share this validated representation,
        // including forced reads. Calls arriving after dispatch revalidate.
        let generation = gate.requested.load(Ordering::Acquire);
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(cached) = &cached {
            headers.insert(
                reqwest::header::IF_NONE_MATCH,
                reqwest::header::HeaderValue::from_str(&cached.etag).map_err(|error| {
                    ClientError::Protocol(format!("invalid resource ETag: {error}"))
                })?,
            );
        }
        let response = self
            .send_request_with_headers(
                reqwest::Method::GET,
                url,
                None::<&serde_json::Value>,
                None,
                headers,
            )
            .await?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            let mut cached = cached.ok_or_else(|| {
                ClientError::Protocol("304 without a cached representation".into())
            })?;
            if let Some(token) = response
                .headers()
                .get("x-resource-revision")
                .and_then(|value| value.to_str().ok())
            {
                cached.token = token.to_owned();
            }
            if let Some(etag) = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
            {
                cached.etag = etag.to_owned();
            }
            let mut reads = self.reads.lock().await;
            if reads.observe(resource, &cached.token, observation.as_deref())
                && let Some(body) = reads.bodies.get_mut(&path)
            {
                body.generation = generation;
                body.token = cached.token.clone();
                body.etag = cached.etag.clone();
            }
            reads.touch(&path);
            return Ok(serde_json::from_value(cached.value)?);
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let token = response
            .headers()
            .get("x-resource-revision")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| etag.trim_start_matches("W/").trim_matches('"').to_owned());
        let value: serde_json::Value = self.parse_json(response).await?;
        if !token.is_empty() {
            let mut reads = self.reads.lock().await;
            if reads.observe(resource, &token, observation.as_deref()) {
                let bytes = serde_json::to_vec(&value)?.len();
                reads.remember(
                    path,
                    CachedRead {
                        resource: resource.to_owned(),
                        token,
                        etag,
                        value: value.clone(),
                        bytes,
                        used: 0,
                        generation,
                    },
                );
                reads.checked_at.get_or_insert_with(Instant::now);
            }
        } else {
            self.reads.lock().await.forget(&path);
        }
        Ok(serde_json::from_value(value)?)
    }

    async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: impl serde::Serialize + Sync,
    ) -> Result<T, ClientError> {
        self.post_json_at(self.endpoint(path), body).await
    }

    async fn post_json_at<T: serde::de::DeserializeOwned>(
        &self,
        url: url::Url,
        body: impl serde::Serialize + Sync,
    ) -> Result<T, ClientError> {
        let response = self
            .send_request_with_headers(
                reqwest::Method::POST,
                url,
                Some(&body),
                None,
                reqwest::header::HeaderMap::new(),
            )
            .await?;
        self.parse_json(response).await
    }

    async fn delete_no_content(&self, url: url::Url) -> Result<(), ClientError> {
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(());
        }
        self.parse_json(response).await
    }

    async fn put_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<T, ClientError> {
        let response = self
            .send_request(reqwest::Method::PUT, self.endpoint(path), Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    async fn send_notification_frame(
        tx: &mpsc::Sender<Result<SubscriptionEvent, ClientError>>,
        reads: &tokio::sync::Mutex<ResourceReads>,
        notification: Notification,
    ) -> bool {
        let item = match notification {
            Notification::SessionChanged {
                change, revisions, ..
            } => {
                let mut reads = reads.lock().await;
                for (key, token) in revisions {
                    reads.observe(&key, &token, None);
                }
                drop(reads);
                Ok(SubscriptionEvent::SessionChanged(*change))
            }
            Notification::RuntimeSignal {
                signal, revisions, ..
            } => {
                let mut reads = reads.lock().await;
                for (key, token) in revisions {
                    reads.observe(&key, &token, None);
                }
                drop(reads);
                Ok(SubscriptionEvent::RuntimeSignal(*signal))
            }
            Notification::Lagged { skipped, .. } => {
                reads.lock().await.checked_at = None;
                Ok(SubscriptionEvent::Lagged(skipped))
            }
            Notification::SubscriptionClosed { reason, .. } => Err(ClientError::Protocol(format!(
                "sse subscription closed: {reason}"
            ))),
        };
        tx.send(item).await.is_ok()
    }

    // ─── high-level conveniences ───

    /// Fetches the server's `/api/v1/health` status and identity payload.
    pub async fn health(&self) -> Result<HealthResponse, ClientError> {
        self.get_json("/api/v1/health").await
    }

    /// Validate the endpoint protocol and return its process-lifetime identity.
    pub async fn server_identity(
        &self,
    ) -> Result<agena_api::resource::ServerIdentityResource, ClientError> {
        let health = self.health().await?;
        let server = health.server;
        if server.protocol_version != agena_api::PROTOCOL_VERSION {
            return Err(ClientError::Protocol(format!(
                "server protocol {} is incompatible with client protocol {}",
                server.protocol_version,
                agena_api::PROTOCOL_VERSION
            )));
        }
        Ok(server)
    }

    /// Escape hatch: run any [`Command`] over REST where a dedicated route
    /// Execute any shared command through the common application dispatcher.
    pub async fn command(&self, command: impl Into<Command>) -> Result<CommandResult, ClientError> {
        self.post_json("/api/v1/commands", command.into()).await
    }

    /// Execute any shared query. Dedicated resource methods retain their ETag caches.
    pub async fn query(&self, query: impl Into<Query>) -> Result<QueryResult, ClientError> {
        self.post_json("/api/v1/queries", query.into()).await
    }

    /// Generic queries always observe the application directly.
    pub async fn query_revalidated(
        &self,
        query: impl Into<Query>,
    ) -> Result<QueryResult, ClientError> {
        self.query(query).await
    }
}
