//! REST client. Wraps `reqwest` and serializes [`agena_api`] commands/queries
//! into the current endpoints.

use portable_atomic::{AtomicBool, AtomicU64};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    sync::{Arc, RwLock, atomic::Ordering},
    time::{Duration, Instant},
};

use agena_api::{
    commands::{
        Command, CommandResult, ContinueRunParams, ReplyPermissionParams, ReplyUserInputParams,
        SubmitRunParams,
    },
    notifications::Notification,
    queries::{ListProviderAdapterModelsParams, Query, QueryResult},
    resource::{
        HealthResponse, ProviderAdapterModelsResource, ProviderAdapterModelsResponse, RunOptions,
        SavedProviderAdapterModelsRequest, SessionExecutionResource, SessionOverviewResource,
        SessionResource,
    },
};
use futures_util::{StreamExt, TryStreamExt as _};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_sse_codec::{Frame as SseFrame, SseDecoder};
use tokio_util::{codec::FramedRead, io::StreamReader};

use crate::error::ClientError;
use crate::ws::SubscriptionEvent;

mod archive;
mod content;
mod inline_ui;
pub use inline_ui::InlineUiSubscription;
mod assistant;
mod bot;
mod integrations;
mod mcp_connections;
mod skills;
#[cfg(test)]
mod tests;
pub use content::ContentSubscription;

const MAX_JSON_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_BINARY_RESPONSE_BYTES: usize = 100 * 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;

fn is_local_server(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
        }
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        None => false,
    }
}

fn response_json(
    bytes: &[u8],
    status: reqwest::StatusCode,
    context: &str,
) -> Result<serde_json::Value, ClientError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(ClientError::Protocol(format!(
            "{context} returned an empty response (HTTP {status}); expected JSON; check the server URL and proxy settings"
        )));
    }
    serde_json::from_slice(bytes).map_err(|error| {
        ClientError::Protocol(format!(
            "{context} returned invalid JSON (HTTP {status}): {error}"
        ))
    })
}

#[derive(Default)]
struct ClientAuthentication {
    /// Retained only for password-authenticated long-lived clients. It never
    /// enters endpoint discovery, DTOs, request diagnostics, or Debug output.
    password: Option<SecretString>,
    bearer: RwLock<Option<reqwest::header::HeaderValue>>,
    generation: AtomicU64,
    refresh: tokio::sync::Mutex<()>,
}

impl ClientAuthentication {
    fn anonymous() -> Self {
        Self::default()
    }

    fn static_bearer(token: &str) -> Result<Self, ClientError> {
        Ok(Self {
            password: None,
            bearer: RwLock::new(Some(bearer_header(token)?)),
            generation: AtomicU64::new(1),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    fn password_session(password: &str, token: &str) -> Result<Self, ClientError> {
        let password = password.trim();
        if password.is_empty() {
            return Err(ClientError::Protocol(
                "server password must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            password: Some(SecretString::from(password.to_owned())),
            bearer: RwLock::new(Some(bearer_header(token)?)),
            generation: AtomicU64::new(1),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    fn bearer(&self) -> Option<reqwest::header::HeaderValue> {
        self.bearer
            .read()
            .expect("server bearer lock poisoned")
            .clone()
    }

    fn replace_bearer(&self, token: &str) -> Result<(), ClientError> {
        let token = bearer_header(token)?;
        *self.bearer.write().expect("server bearer lock poisoned") = Some(token);
        self.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn kind(&self) -> &'static str {
        if self.password.is_some() {
            "password-refreshable"
        } else if self.bearer().is_some() {
            "static-bearer"
        } else {
            "anonymous"
        }
    }
}

fn bearer_header(token: &str) -> Result<reqwest::header::HeaderValue, ClientError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(ClientError::Protocol(
            "server bearer token must not be empty".to_owned(),
        ));
    }
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| {
            ClientError::Protocol(
                "server bearer token contains invalid header characters".to_owned(),
            )
        })?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

async fn read_response_text_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
    context: &str,
) -> Result<String, ClientError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(ClientError::Protocol(format!(
            "{context} exceeds the {max_bytes}-byte limit"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ClientError::Protocol(format!(
                "{context} exceeds the {max_bytes}-byte limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map_err(|_| ClientError::Protocol(format!("{context} is not UTF-8 text")))
}

/// Handle to an active HTTP notification subscription.
pub struct NotificationSubscription {
    rx: mpsc::Receiver<Result<SubscriptionEvent, ClientError>>,
    task: Option<JoinHandle<()>>,
    revision_lease: Arc<GlobalRevisionLease>,
}

pub struct BtwSubscription {
    rx: mpsc::Receiver<Result<agena_api::resource::BtwAnswer, ClientError>>,
    task: JoinHandle<()>,
}

impl BtwSubscription {
    pub async fn recv(&mut self) -> Option<Result<agena_api::resource::BtwAnswer, ClientError>> {
        self.rx.recv().await
    }
}

impl Drop for BtwSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Snapshot-plus-live attachment to one server-owned session.
///
/// The live subscription is established before the snapshot is read. Changes
/// committed during that read are therefore queued and the caller can safely
/// converge by applying them (or re-reading after a lag notification).
pub struct SessionConnection {
    pub snapshot: SessionExecutionResource,
    pub subscription: NotificationSubscription,
}

impl NotificationSubscription {
    pub async fn recv(&mut self) -> Option<Result<SubscriptionEvent, ClientError>> {
        self.rx.recv().await
    }

    pub fn close(&mut self) {
        self.revision_lease.release();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for NotificationSubscription {
    fn drop(&mut self) {
        self.close();
    }
}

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

#[derive(Clone)]
struct CachedRead {
    resource: String,
    token: String,
    etag: String,
    value: serde_json::Value,
    bytes: usize,
    used: u64,
    generation: u64,
}

#[derive(Default)]
struct ResourceReads {
    versions: HashMap<String, String>,
    bodies: HashMap<String, CachedRead>,
    locks: HashMap<String, std::sync::Weak<ResourceReadGate>>,
    checked_at: Option<Instant>,
    epoch: Option<String>,
    retired_epochs: VecDeque<String>,
    bytes: usize,
    sequence: u64,
    read_sequence: u64,
    global_live_users: Arc<AtomicU64>,
}

struct ResourceReadGate {
    lock: tokio::sync::Mutex<()>,
    requested: AtomicU64,
}

struct GlobalRevisionLease {
    users: Option<Arc<AtomicU64>>,
    active: AtomicBool,
}

impl GlobalRevisionLease {
    fn release(&self) {
        if self.active.swap(false, Ordering::AcqRel)
            && let Some(users) = &self.users
        {
            users.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for GlobalRevisionLease {
    fn drop(&mut self) {
        self.release();
    }
}

struct RevisionStreamGuard(Arc<GlobalRevisionLease>);

impl Drop for RevisionStreamGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl ResourceReads {
    fn observe(&mut self, key: &str, token: &str, expected: Option<&str>) -> bool {
        let Some((epoch, time)) = token.rsplit_once(':') else {
            return false;
        };
        let Ok(time) = time.parse::<i64>() else {
            return false;
        };
        if self.retired_epochs.iter().any(|retired| retired == epoch) {
            return false;
        }
        if self
            .epoch
            .as_deref()
            .is_some_and(|current| current != epoch)
        {
            if expected.is_some_and(|expected| {
                self.versions
                    .get(key)
                    .is_some_and(|current| expected != current)
            }) {
                return false;
            }
            if let Some(previous) = self.epoch.take() {
                self.retired_epochs.push_back(previous);
                if self.retired_epochs.len() > 16 {
                    self.retired_epochs.pop_front();
                }
            }
            self.versions.clear();
            self.checked_at = None;
        }
        self.epoch = Some(epoch.to_owned());
        if let Some(previous) = self.versions.get(key)
            && let Some((old_epoch, old_time)) = previous.rsplit_once(':')
            && old_epoch == epoch
            && old_time.parse::<i64>().unwrap_or(0) > time
        {
            return false;
        }
        if self.versions.len() >= 512 && !self.versions.contains_key(key) {
            self.versions.clear();
        }
        self.versions.insert(key.to_owned(), token.to_owned());
        true
    }

    fn touch(&mut self, path: &str) {
        self.sequence = self.sequence.saturating_add(1);
        if let Some(body) = self.bodies.get_mut(path) {
            body.used = self.sequence;
        }
    }

    fn forget(&mut self, path: &str) {
        if let Some(body) = self.bodies.remove(path) {
            self.bytes -= body.bytes;
        }
    }

    fn remember(&mut self, path: String, mut body: CachedRead) {
        self.forget(&path);
        self.sequence = self.sequence.saturating_add(1);
        body.used = self.sequence;
        if body.bytes > 2 * 1024 * 1024 {
            return;
        }
        self.bytes += body.bytes;
        self.bodies.insert(path, body);
        while self.bodies.len() > 64 || self.bytes > 4 * 1024 * 1024 {
            let Some(key) = self
                .bodies
                .iter()
                .min_by_key(|(_, body)| body.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(body) = self.bodies.remove(&key) {
                self.bytes -= body.bytes;
            }
        }
    }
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

    pub fn base_url(&self) -> &url::Url {
        &self.base_url
    }

    fn endpoint(&self, path: &str) -> url::Url {
        self.base_url
            .join(path.trim_start_matches('/'))
            .expect("valid endpoint")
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

    fn changes_stream_url(&self, scope: &agena_api::Scope) -> url::Url {
        let mut url = self.endpoint("/api/v1/changes/stream");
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
        let response = self
            .send_request(reqwest::Method::GET, self.endpoint(path), None, None)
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

    pub async fn session_plan(
        &self,
        session_id: i64,
        force: bool,
    ) -> Result<agena_api::resource::PluginToolInvokeResponse, ClientError> {
        self.conditional_json(
            &format!("session:{session_id}:plan"),
            self.endpoint(&format!("/api/v1/sessions/{session_id}/plan")),
            force,
        )
        .await
    }

    async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: impl serde::Serialize + Sync,
    ) -> Result<T, ClientError> {
        let response = self
            .send_request_with_headers(
                reqwest::Method::POST,
                self.endpoint(path),
                Some(&body),
                None,
                reqwest::header::HeaderMap::new(),
            )
            .await?;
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

    pub async fn health(&self) -> Result<HealthResponse, ClientError> {
        self.get_json("/api/v1/health").await
    }

    pub async fn list_working_directories(
        &self,
        session: i64,
    ) -> Result<Vec<std::path::PathBuf>, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/working-directories"))
            .await
    }

    pub async fn working_directories(
        &self,
        session: i64,
    ) -> Result<agena_domain::SessionWorkingDirectoriesView, ClientError> {
        self.get_json(&format!(
            "/api/v1/sessions/{session}/working-directories?detailed=true"
        ))
        .await
    }

    pub async fn register_working_directory(
        &self,
        session: i64,
        path: std::path::PathBuf,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, ClientError> {
        self.register_working_directory_with_access(
            session,
            path,
            agena_domain::SessionWorkingDirectoryAccess::Inherit,
        )
        .await
    }

    pub async fn register_working_directory_with_access(
        &self,
        session: i64,
        path: std::path::PathBuf,
        access: agena_domain::SessionWorkingDirectoryAccess,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session}/working-directories"),
            agena_domain::RegisterSessionWorkingDirectory { path, access },
        )
        .await
    }

    pub async fn remove_working_directory(
        &self,
        session: i64,
        path: std::path::PathBuf,
    ) -> Result<agena_domain::SessionWorkingDirectoryRemoval, ClientError> {
        let endpoint = self.endpoint(&format!("/api/v1/sessions/{session}/working-directories"));
        let body = serde_json::to_value(agena_domain::RemoveSessionWorkingDirectory { path })?;
        let response = self
            .send_request(reqwest::Method::DELETE, endpoint, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn claude_channels(
        &self,
        session: i64,
        action: Option<agena_domain::claude_channels::ClaudeChannelAction>,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelView>, ClientError> {
        let path = format!("/api/v1/sessions/{session}/claude-channels");
        match action {
            Some(action) => self.put_json(&path, serde_json::to_value(action)?).await,
            None => self.get_json(&path).await,
        }
    }

    pub async fn session_team(
        &self,
        session: i64,
    ) -> Result<agena_domain::agent_teams::AgentTeamSessionResponse, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/team"))
            .await
    }

    pub async fn shutdown_session_team(
        &self,
        session: i64,
        request: agena_domain::agent_teams::AgentTeamShutdownHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamSessionResponse, ClientError> {
        self.post_json(&format!("/api/v1/sessions/{session}/team/shutdown"), request)
            .await
    }

    pub async fn session_team_worktree_diff(
        &self,
        session: i64,
        target: &str,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.get_json(&format!(
            "/api/v1/sessions/{session}/team/members/{encoded}/worktree/diff"
        ))
        .await
    }

    pub async fn session_team_worktree_integrate(
        &self,
        session: i64,
        target: &str,
        request: agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.post_json(
            &format!("/api/v1/sessions/{session}/team/members/{encoded}/worktree/integrate"),
            request,
        )
        .await
    }

    pub async fn session_team_worktree_discard(
        &self,
        session: i64,
        target: &str,
        request: agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiscardResult, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.post_json(
            &format!("/api/v1/sessions/{session}/team/members/{encoded}/worktree/discard"),
            request,
        )
        .await
    }

    pub async fn list_session_checkpoints(
        &self,
        session: i64,
    ) -> Result<agena_domain::session_checkpoints::SessionCheckpointListResponse, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/checkpoints"))
            .await
    }

    pub async fn session_checkpoint_diff(
        &self,
        session: i64,
        entry_id: i64,
    ) -> Result<agena_domain::session_checkpoints::SessionCheckpointDiffResponse, ClientError> {
        self.get_json(&format!(
            "/api/v1/sessions/{session}/checkpoints/{entry_id}/diff"
        ))
        .await
    }

    pub async fn rewind_session_with_files(
        &self,
        session: i64,
        at_message_id: i64,
        mode: agena_domain::RewindMode,
        restore_files: bool,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session}/rewind"),
            serde_json::json!({
                "at_message_id": at_message_id,
                "mode": mode,
                "restore_files": restore_files,
            }),
        )
        .await
    }

    pub async fn claude_channel_catalog(
        &self,
        session: i64,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelDefinition>, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/claude-channels/catalog"))
            .await
    }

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

    pub async fn plugin_js_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("js-runtime");
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn update_plugin_js_runtime(
        &self,
        plugin_id: &str,
        js_runtime: Option<&str>,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("js-runtime");
        let body = serde_json::json!({ "js_runtime": js_runtime });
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

    pub async fn list_provider_adapter_models(
        &self,
        request: ListProviderAdapterModelsParams,
    ) -> Result<ProviderAdapterModelsResponse, ClientError> {
        self.post_json("/api/v1/providers/models", serde_json::to_value(request)?)
            .await
    }

    pub async fn list_saved_provider_adapter_models(
        &self,
        provider_id: &str,
        request: SavedProviderAdapterModelsRequest,
    ) -> Result<ProviderAdapterModelsResponse, ClientError> {
        self.post_json(
            &format!("/api/v1/providers/{provider_id}/models"),
            serde_json::to_value(request)?,
        )
        .await
    }

    /// Return the server's saved provider routing projection. Unlike the
    /// provider model listing, this excludes discovered but unconfigured
    /// models and preserves each adapter's enabled state.
    pub async fn configured_provider_adapter_models(
        &self,
        provider_id: &str,
    ) -> Result<Vec<ProviderAdapterModelsResource>, ClientError> {
        self.get_json(&format!(
            "/api/v1/providers/{provider_id}/configured-models"
        ))
        .await
    }

    /// Return only models implied by the server's saved provider
    /// configuration, without triggering live provider discovery.
    pub async fn configured_provider_models(
        &self,
        provider_id: &str,
    ) -> Result<agena_api::resource::ProviderModelsResponse, ClientError> {
        self.get_json(&format!(
            "/api/v1/providers/{provider_id}/configured-local-models"
        ))
        .await
    }

    /// Fetch, persist, and activate the server's current provider client
    /// versions.
    pub async fn refresh_provider_client_versions(&self) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            "/api/v1/providers/client-versions/refresh",
            serde_json::json!({}),
        )
        .await
    }

    pub async fn aws_profile_names(
        &self,
    ) -> Result<agena_api::resource::AwsProfileNamesResponse, ClientError> {
        self.get_json("/api/v1/providers/aws-profiles").await
    }

    /// Read a server-owned workspace file tree.
    pub async fn workspace_file_tree(
        &self,
        workspace_id: i64,
        path: Option<&str>,
        depth: usize,
        limit: usize,
        respect_ignores: bool,
    ) -> Result<agena_api::resource::WorkspaceFileTreeResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/workspaces/{workspace_id}/files"));
        {
            let mut query = url.query_pairs_mut();
            if let Some(path) = path.filter(|path| !path.trim().is_empty()) {
                query.append_pair("path", path);
            }
            query.append_pair("depth", &depth.to_string());
            query.append_pair("limit", &limit.to_string());
            if respect_ignores {
                query.append_pair("respect_ignores", "true");
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Upload one client-local file into the server-owned workspace's managed
    /// upload directory. The returned resource contains the server-managed path
    /// clients should preserve verbatim as a `WorkspacePath` reference.
    pub async fn upload_workspace_file(
        &self,
        workspace_id: i64,
        filename: &str,
        data_base64: &str,
        mime: Option<&str>,
    ) -> Result<agena_api::resource::WorkspaceFileUploadResource, ClientError> {
        self.post_json(
            &format!("/api/v1/workspaces/{workspace_id}/files"),
            serde_json::json!({
                "filename": filename,
                "data_base64": data_base64,
                "mime": mime,
            }),
        )
        .await
    }

    pub async fn upload_session_file(
        &self,
        session_id: i64,
        filename: &str,
        data_base64: &str,
        mime: Option<&str>,
    ) -> Result<agena_api::resource::WorkspaceFileUploadResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/attachments"),
            serde_json::json!({
                "filename": filename,
                "data_base64": data_base64,
                "mime": mime,
            }),
        )
        .await
    }

    /// Download bytes from the server-owned workspace. The returned filename
    /// is reduced to a client-safe final path component even if the remote
    /// server sends an unsafe Content-Disposition header.
    pub async fn download_workspace_file(
        &self,
        workspace_id: i64,
        path: &str,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/workspaces/{workspace_id}/download"));
        url.query_pairs_mut().append_pair("path", path);
        self.download_binary_file(url).await
    }

    /// Download a session-visible attachment. `path` may be a workspace file,
    /// generated artifact path, or opaque `agena:media:v1:` reference. The server
    /// checks the appropriate workspace/history membership before reading.
    pub async fn download_session_media_file(
        &self,
        session_id: i64,
        path: &str,
    ) -> Result<(String, Vec<u8>), ClientError> {
        self.download_session_media_file_with_limit(session_id, path, MAX_BINARY_RESPONSE_BYTES)
            .await
    }

    /// Download session-visible media with a caller-selected response-byte
    /// budget. The effective limit is the smaller of `max_bytes` and the
    /// client's 100 MiB hard limit. Both declared lengths and streamed chunks
    /// are checked before being accumulated; an oversized file is an error,
    /// never a successful truncated download.
    pub async fn download_session_media_file_with_limit(
        &self,
        session_id: i64,
        path: &str,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/media"));
        url.query_pairs_mut().append_pair("path", path);
        self.download_binary_file_with_limit(url, max_bytes).await
    }

    async fn download_binary_file(&self, url: url::Url) -> Result<(String, Vec<u8>), ClientError> {
        self.download_binary_file_with_limit(url, MAX_BINARY_RESPONSE_BYTES)
            .await
    }

    async fn download_binary_file_with_limit(
        &self,
        url: url::Url,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let max_bytes = max_bytes.min(MAX_BINARY_RESPONSE_BYTES);
        let limit_error = || {
            ClientError::Protocol(if max_bytes == MAX_BINARY_RESPONSE_BYTES {
                "workspace download exceeds the 100 MiB client limit".to_owned()
            } else {
                format!("media download exceeds the {max_bytes} byte client limit")
            })
        };
        let mut response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        if !response.status().is_success() {
            let _: serde_json::Value = self.parse_json(response).await?;
            unreachable!("a non-success response cannot decode as success JSON");
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(limit_error());
        }
        let filename = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(download_filename)
            .unwrap_or_else(|| "workspace-file".to_owned());
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(limit_error());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((filename, bytes))
    }

    pub async fn provider_studio_draft(
        &self,
        provider_id: Option<&str>,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/provider-studio/draft");
        if let Some(provider_id) = provider_id {
            url.query_pairs_mut()
                .append_pair("provider_id", provider_id);
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn provider_studio_operation(
        &self,
        operation: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            &format!("/api/v1/provider-studio/{}", operation.trim_matches('/')),
            body,
        )
        .await
    }

    pub async fn create_session(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_with_auto_title(workspace_id, title, parent_id, false)
            .await
    }

    /// Create a session whose placeholder may be replaced by the title worker.
    pub async fn create_session_with_auto_title(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
        auto_title: bool,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_with_profile(workspace_id, title, parent_id, auto_title, None)
            .await
    }

    /// Create a session with a named agent profile. An empty profile uses the
    /// automatic main role; omission inherits the parent or configured default.
    pub async fn create_session_with_profile(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
        auto_title: bool,
        profile: Option<String>,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_configured(agena_api::commands::CreateSessionParams {
            workspace_id,
            title: title.into(),
            parent_id,
            auto_title,
            profile,
            prompts: None,
            setup: None,
            worktree: None,
            team_name: None,
            task_list_id: None,
            external_agent: None,
        })
        .await
    }

    pub async fn create_session_with_options(
        &self,
        options: agena_api::commands::CreateSessionParams,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_configured(options).await
    }

    pub async fn create_session_configured(
        &self,
        params: agena_api::commands::CreateSessionParams,
    ) -> Result<SessionResource, ClientError> {
        self.post_json("/api/v1/sessions", serde_json::to_value(params)?)
            .await
    }

    /// Select a named agent profile; None clears the saved selection and restores
    /// the automatic role: main for ordinary sessions or worker for subagents.
    pub async fn set_session_profile(
        &self,
        session_id: i64,
        profile: Option<String>,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}"),
            serde_json::json!({ "profile": profile.unwrap_or_default() }),
        )
        .await
    }

    /// Update the durable favorite marker without changing the session title
    /// or pin state.
    pub async fn set_session_favorite(
        &self,
        session_id: i64,
        favorite: bool,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}"),
            serde_json::json!({ "favorite": favorite }),
        )
        .await
    }

    /// Replace the session prompt layer.
    pub async fn set_session_prompts(
        &self,
        session_id: i64,
        prompts: Option<agena_prompt_layers::PromptLayer>,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}"),
            serde_json::json!({ "prompts": prompts }),
        )
        .await
    }

    pub async fn list_external_agents(
        &self,
    ) -> Result<Vec<agena_domain::ExternalAgentCatalogEntry>, ClientError> {
        self.get_json("/api/v1/acp/agents").await
    }

    pub async fn external_agent_options(
        &self,
        session_id: i64,
        change: Option<agena_domain::ExternalAgentOptionChange>,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.request_external_agent_options(
            session_id,
            agena_api::commands::ExternalAgentOptionsParams {
                change,
                preview: false,
            },
        )
        .await
    }

    pub async fn preview_external_agent_options(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.request_external_agent_options(
            session_id,
            agena_api::commands::ExternalAgentOptionsParams {
                change: None,
                preview: true,
            },
        )
        .await
    }

    async fn request_external_agent_options(
        &self,
        session_id: i64,
        params: agena_api::commands::ExternalAgentOptionsParams,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/agent-options"),
            serde_json::to_value(params)?,
        )
        .await
    }

    pub async fn external_agent_auth(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/agent-auth"),
            serde_json::to_value(action)?,
        )
        .await
    }

    pub async fn external_agent_live_auth(
        &self,
        session_id: i64,
    ) -> Result<Option<agena_domain::ExternalAgentAuthStatus>, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/agent-auth"))
            .await
    }

    pub async fn external_agent_providers(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentProviders, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/agent-providers"))
            .await
    }

    pub async fn external_agent_workspace(
        &self,
        workspace_id: i64,
        action: agena_domain::ExternalAgentWorkspaceAction,
    ) -> Result<agena_domain::ExternalAgentWorkspaceResult, ClientError> {
        self.post_json(
            &format!("/api/v1/workspaces/{workspace_id}/agent-sessions"),
            serde_json::to_value(action)?,
        )
        .await
    }

    pub async fn steer_external_agent(
        &self,
        session_id: i64,
        text: &str,
    ) -> Result<(), ClientError> {
        self.post_json::<serde_json::Value>(
            &format!("/api/v1/sessions/{session_id}/agent-steer"),
            serde_json::json!({"text": text}),
        )
        .await?;
        Ok(())
    }

    pub async fn external_agent_work(
        &self,
        session_id: i64,
        cancel_id: Option<uuid::Uuid>,
    ) -> Result<Vec<agena_domain::ExternalAgentWorkItem>, ClientError> {
        let path = format!("/api/v1/sessions/{session_id}/agent-work");
        match cancel_id {
            Some(cancel_id) => {
                self.post_json(&path, serde_json::json!({"cancel_id": cancel_id}))
                    .await
            }
            None => self.get_json(&path).await,
        }
    }

    pub async fn external_agent_session(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentSessionAction,
    ) -> Result<agena_domain::ExternalAgentSessionResult, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/agent-session"),
            serde_json::to_value(action)?,
        )
        .await
    }

    /// Read the fully resolved prompt for one session without starting a run.
    pub async fn session_prompt_preview(
        &self,
        session_id: i64,
    ) -> Result<agena_prompt_layers::PromptResolution, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/prompts/preview"))
            .await
    }

    pub async fn builtin_prompts(
        &self,
    ) -> Result<Vec<agena_prompt_layers::BuiltinPrompt>, ClientError> {
        self.get_json("/api/v1/prompts/builtins").await
    }

    pub async fn builtin_prompt_catalog(
        &self,
    ) -> Result<Vec<agena_prompt_layers::BuiltinPrompt>, ClientError> {
        self.get_json("/api/v1/prompts/builtins?include_reusable=true")
            .await
    }

    /// Update the independent durable navigation pin.
    pub async fn set_session_pinned(
        &self,
        session_id: i64,
        pinned: bool,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}"),
            serde_json::json!({ "pinned": pinned }),
        )
        .await
    }

    pub async fn delete_session(&self, session_id: i64) -> Result<(), ClientError> {
        let endpoint = self.endpoint(&format!("/api/v1/sessions/{session_id}"));
        let response = self
            .send_request(reqwest::Method::DELETE, endpoint, None, None)
            .await?;
        let _: serde_json::Value = self.parse_json(response).await?;
        Ok(())
    }

    pub async fn submit_message(
        &self,
        params: SubmitRunParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert(
                "document".to_string(),
                serde_json::to_value(params.document)?,
            );
            if let Some(command) = params.prompt_command {
                object.insert("prompt_command".to_string(), serde_json::to_value(command)?);
            }
            if params.literal_leading_slash {
                object.insert("literal_leading_slash".into(), serde_json::Value::Bool(true));
            }
        }
        self.post_json(
            &format!("/api/v1/sessions/{}/messages", params.session_id),
            body,
        )
        .await
    }

    pub async fn continue_run(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        let body = serde_json::to_value(options.clone())?;
        let _ = ContinueRunParams {
            session_id,
            options,
        };
        self.post_json(&format!("/api/v1/sessions/{session_id}/continue"), body)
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

    pub async fn plugin_surface_catalog_for_session(
        &self,
        session_id: i64,
    ) -> Result<agena_api::resource::PluginSurfaceCatalogResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins/surface");
        url.query_pairs_mut()
            .append_pair("session_id", &session_id.to_string());
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetch the unified live plugin architecture catalog: resolved profiles,
    /// dependency/service graph, reload decisions, effect ownership, typed
    /// pipeline handlers, and scoped registrations.
    pub async fn plugin_architecture_catalog(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/plugins/architecture").await
    }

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
        self.invoke_plugin_command_request(
            plugin_id,
            command_id,
            agena_api::resource::PluginCommandInvokeRequest {
                context: agena_api::resource::CommandRequestContext {
                    input,
                    session_id,
                    slash: slash.map(ToOwned::to_owned),
                    raw: raw.to_owned(),
                },
                composer: None,
            },
        )
        .await
    }

    pub async fn invoke_plugin_command_request(
        &self,
        plugin_id: &str,
        command_id: &str,
        request: agena_api::resource::PluginCommandInvokeRequest,
    ) -> Result<agena_api::resource::PluginCommandInvokeResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/plugins");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(plugin_id)
            .push("commands")
            .push(command_id)
            .push("invoke");
        let body = serde_json::to_value(request)
            .map_err(|error| ClientError::Protocol(error.to_string()))?;
        let response = self
            .send_request(reqwest::Method::POST, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn session_schedules(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_api::resource::ScheduledJobResource>, ClientError> {
        let endpoint = self.endpoint(&format!("/api/v1/sessions/{session_id}/schedules"));
        self.conditional_json(&format!("session:{session_id}:schedules"), endpoint, false)
            .await
    }

    pub async fn set_session_schedule_paused(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
        paused: bool,
    ) -> Result<agena_api::resource::ScheduledJobResource, ClientError> {
        let endpoint = self.endpoint(&format!(
            "/api/v1/sessions/{session_id}/schedules/{schedule_id}"
        ));
        let body = serde_json::json!({ "paused": paused });
        let response = self
            .send_request(reqwest::Method::PATCH, endpoint, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn delete_session_schedule(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
    ) -> Result<(), ClientError> {
        let endpoint = self.endpoint(&format!(
            "/api/v1/sessions/{session_id}/schedules/{schedule_id}"
        ));
        let response = self
            .send_request(reqwest::Method::DELETE, endpoint, None, None)
            .await?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(());
        }
        self.parse_json(response).await
    }

    pub async fn auth_providers(
        &self,
    ) -> Result<Vec<agena_api::resource::AuthProviderResource>, ClientError> {
        self.get_json("/api/v1/auth/providers").await
    }

    pub async fn auth_provider(
        &self,
        provider_id: &str,
    ) -> Result<agena_api::resource::AuthProviderResource, ClientError> {
        let mut url = self.endpoint("/api/v1/auth/providers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(provider_id);
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn start_openai_browser_auth(
        &self,
        provider_id: &str,
        redirect_uri: &str,
    ) -> Result<agena_api::resource::AuthBrowserStartResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/openai/browser/start",
            agena_api::resource::AuthRedirectRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                redirect_uri: redirect_uri.to_owned(),
            },
        )
        .await
    }

    pub async fn finish_openai_browser_auth(
        &self,
        provider_id: &str,
        code: String,
        pkce_verifier: String,
        redirect_uri: String,
    ) -> Result<agena_api::resource::AuthLoginResultResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/openai/browser/finish",
            agena_api::resource::AuthCodeExchangeRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                code,
                pkce_verifier,
                redirect_uri,
            },
        )
        .await
    }

    pub async fn start_gitlab_browser_auth(
        &self,
        provider_id: &str,
        redirect_uri: &str,
    ) -> Result<agena_api::resource::AuthBrowserStartResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/gitlab/browser/start",
            agena_api::resource::AuthRedirectRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                redirect_uri: redirect_uri.to_owned(),
            },
        )
        .await
    }

    pub async fn finish_gitlab_browser_auth(
        &self,
        provider_id: &str,
        code: String,
        pkce_verifier: String,
        redirect_uri: String,
    ) -> Result<agena_api::resource::AuthLoginResultResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/gitlab/browser/finish",
            agena_api::resource::AuthCodeExchangeRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                code,
                pkce_verifier,
                redirect_uri,
            },
        )
        .await
    }

    pub async fn start_openai_device_auth(
        &self,
        provider_id: &str,
    ) -> Result<agena_api::resource::AuthDeviceStartResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/openai/device/start",
            agena_api::resource::AuthProviderRequest {
                provider_id: Some(provider_id.to_owned()),
            },
        )
        .await
    }

    pub async fn poll_openai_device_auth(
        &self,
        provider_id: &str,
        device_code: String,
        user_code: String,
    ) -> Result<agena_api::resource::AuthLoginResultResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/openai/device/poll",
            agena_api::resource::AuthUserCodeDevicePollRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                device_code,
                user_code,
            },
        )
        .await
    }

    pub async fn start_copilot_device_auth(
        &self,
        provider_id: &str,
        enterprise_domain: Option<&str>,
    ) -> Result<agena_api::resource::AuthDeviceStartResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/github-copilot/device/start",
            agena_api::resource::AuthEnterpriseDeviceRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                enterprise_domain: enterprise_domain.map(str::to_owned),
            },
        )
        .await
    }

    pub async fn poll_copilot_device_auth(
        &self,
        provider_id: &str,
        device_code: String,
        enterprise_domain: Option<&str>,
    ) -> Result<agena_api::resource::AuthLoginResultResource, ClientError> {
        self.post_json(
            "/api/v1/auth/providers/github-copilot/device/poll",
            agena_api::resource::AuthEnterpriseDevicePollRequest {
                provider: agena_api::resource::AuthProviderRequest {
                    provider_id: Some(provider_id.to_owned()),
                },
                device_code,
                enterprise_domain: enterprise_domain.map(str::to_owned),
            },
        )
        .await
    }

    pub async fn set_auth_api_key(
        &self,
        provider_id: &str,
        api_key: String,
    ) -> Result<agena_api::resource::AuthProviderResource, ClientError> {
        let mut url = self.endpoint("/api/v1/auth/providers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(provider_id)
            .push("api-key");
        let body = agena_api::resource::AuthApiKeyWriteRequest { api_key };
        let response = self
            .send_request_with_headers(
                reqwest::Method::PUT,
                url,
                Some(&body),
                None,
                reqwest::header::HeaderMap::new(),
            )
            .await?;
        self.parse_json(response).await
    }

    pub async fn delete_auth_provider(
        &self,
        provider_id: &str,
    ) -> Result<agena_api::resource::AuthProviderResource, ClientError> {
        let mut url = self.endpoint("/api/v1/auth/providers");
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(provider_id);
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn git_status(&self) -> Result<agena_api::resource::GitStatusResource, ClientError> {
        self.get_json("/api/v1/git/status").await
    }

    /// Durable edits owned by this session, independent of current Git status.
    pub async fn session_file_changes(
        &self,
        session_id: i64,
        offset: usize,
        summary: bool,
        path: Option<&str>,
        max_bytes: usize,
    ) -> Result<agena_api::resource::SessionFileChangesResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/file-changes"));
        url.query_pairs_mut()
            .append_pair("offset", &offset.to_string())
            .append_pair("limit", "40")
            .append_pair("summary", if summary { "true" } else { "false" })
            .append_pair("max_bytes", &max_bytes.to_string());
        if let Some(path) = path {
            url.query_pairs_mut().append_pair("path", path);
        }
        self.conditional_json(&format!("session:{session_id}:files"), url, false)
            .await
    }

    /// Bounded workbench status shared by terminal and browser clients.
    pub async fn workspace_git_status(
        &self,
        directory: &str,
        offset: usize,
        summary: bool,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/workbench/git/status");
        url.query_pairs_mut()
            .append_pair("directory", directory)
            .append_pair("offset", &offset.to_string())
            .append_pair("limit", "40")
            .append_pair("summary", if summary { "true" } else { "false" })
            .append_pair("includeDiffStats", "false");
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// One file only; untracked files and binary patches use server semantics.
    pub async fn workspace_git_diff(
        &self,
        directory: &str,
        path: &str,
        staged: bool,
        max_bytes: usize,
        old_path: Option<&str>,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/workbench/git/diff");
        url.query_pairs_mut()
            .append_pair("directory", directory)
            .append_pair("path", path)
            .append_pair("staged", if staged { "true" } else { "false" })
            .append_pair("contextLines", "3")
            .append_pair("maxBytes", &max_bytes.to_string());
        if let Some(old_path) = old_path {
            url.query_pairs_mut().append_pair("oldPath", old_path);
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn runtime_status(
        &self,
    ) -> Result<agena_api::resource::RuntimeStatusResponse, ClientError> {
        self.get_json("/api/v1/runtime").await
    }

    pub async fn resolved_config(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/config/resolved").await
    }

    pub async fn validate_config(&self) -> Result<serde_json::Value, ClientError> {
        self.post_json("/api/v1/settings/validate", serde_json::json!({}))
            .await
    }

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

    /// List the resolved model catalog (optionally filtered by query and
    /// paginated) through `GET /api/v1/model-catalog`.
    pub async fn model_catalog(
        &self,
        query: &str,
        origin: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<agena_api::resource::ModelCatalogListResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/model-catalog");
        {
            let mut params = url.query_pairs_mut();
            if !query.is_empty() {
                params.append_pair("q", query);
            }
            if let Some(origin) = origin.filter(|origin| !origin.is_empty()) {
                params.append_pair("origin", origin);
            }
            params.append_pair("offset", &offset.to_string());
            params.append_pair("limit", &limit.to_string());
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Resolve display-only catalog suggestions for raw provider model IDs.
    pub async fn model_catalog_matches(
        &self,
        model_ids: &[String],
    ) -> Result<agena_api::resource::ModelCatalogMatchResponse, ClientError> {
        self.post_json(
            "/api/v1/model-catalog/match",
            serde_json::json!({ "model_ids": model_ids }),
        )
        .await
    }

    /// Request the server to refresh its model catalog through
    /// `POST /api/v1/model-catalog/refresh`.
    pub async fn refresh_model_catalog(
        &self,
    ) -> Result<agena_api::resource::ModelCatalogRefreshResponse, ClientError> {
        self.post_json("/api/v1/model-catalog/refresh", serde_json::json!({}))
            .await
    }

    /// Set the session's selected permission policy through
    /// `PUT /api/v1/sessions/{session_id}/permission`.
    pub async fn set_session_permission(
        &self,
        session_id: i64,
        permission: agena_api::resource::PermissionConfigResource,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}/permission"),
            serde_json::json!({ "permission": permission }),
        )
        .await
    }

    pub async fn memory_overview(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/memories/overview").await
    }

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

    pub async fn ensure_memory_index(&self) -> Result<serde_json::Value, ClientError> {
        self.post_json("/api/v1/memories/index", serde_json::json!({}))
            .await
    }

    pub async fn operator_tools(&self) -> Result<serde_json::Value, ClientError> {
        self.get_json("/api/v1/operator/tools").await
    }

    pub async fn invoke_operator_tool(
        &self,
        workspace_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ClientError> {
        self.invoke_operator_tool_with_sandbox(workspace_id, tool, input, true)
            .await
    }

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

    pub async fn create_git_commit(
        &self,
        message: String,
    ) -> Result<agena_api::resource::GitCommitResource, ClientError> {
        self.create_git_commit_in_workspace(None, message).await
    }

    pub async fn create_git_commit_in_workspace(
        &self,
        workspace_id: Option<i64>,
        message: String,
    ) -> Result<agena_api::resource::GitCommitResource, ClientError> {
        self.post_json(
            "/api/v1/git/commits",
            serde_json::json!({ "workspace_id": workspace_id, "message": message }),
        )
        .await
    }

    pub async fn create_git_pull_request(
        &self,
        title: String,
        body: Option<String>,
        base: Option<String>,
        head: Option<String>,
    ) -> Result<agena_api::resource::GitPullRequestResource, ClientError> {
        self.create_git_pull_request_in_workspace(None, title, body, base, head)
            .await
    }

    pub async fn create_git_pull_request_in_workspace(
        &self,
        workspace_id: Option<i64>,
        title: String,
        body: Option<String>,
        base: Option<String>,
        head: Option<String>,
    ) -> Result<agena_api::resource::GitPullRequestResource, ClientError> {
        self.post_json(
            "/api/v1/git/pull-requests",
            serde_json::json!({
                "workspace_id": workspace_id,
                "title": title,
                "body": body,
                "base": base,
                "head": head,
            }),
        )
        .await
    }

    pub async fn compact_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/compact"),
            serde_json::to_value(options)?,
        )
        .await
    }

    /// Start a conversation over without deleting its stored history.
    pub async fn clear_session(
        &self,
        session_id: i64,
        context_only: bool,
    ) -> Result<SessionResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/clear"),
            serde_json::json!({
                "mode": if context_only { "context_only" } else { "history" },
            }),
        )
        .await
    }

    pub async fn update_session_selection(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}/selection"),
            serde_json::to_value(options)?,
        )
        .await
    }

    pub async fn change_session_selection(
        &self,
        session_id: i64,
        options: RunOptions,
        model_switch: agena_domain::ModelSwitchInteraction,
    ) -> Result<agena_api::resource::SessionSelectionResponse, ClientError> {
        let body = agena_api::resource::SessionSelectionRequest {
            options,
            model_switch,
        };
        self.put_json(
            &format!("/api/v1/sessions/{session_id}/selection"),
            serde_json::to_value(body)?,
        )
        .await
    }

    /// Query one accepted attempt, retaining its identity across retry and
    /// explicitly distinguishing terminal, settled, recovered and superseded.
    pub async fn execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.get_json(&format!(
            "/api/v1/sessions/{session_id}/executions/{execution_id}/attempts/{attempt_generation}"
        ))
        .await
    }

    /// Atomically cancel one generation. ExecutionMismatch means a later
    /// attempt owns the execution and was left untouched. This does not pause
    /// the session's queue; use cancel_run for user-facing session stop.
    pub async fn cancel_execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<agena_domain::CancellationOutcome, ClientError> {
        let url = self.endpoint(&format!(
            "/api/v1/sessions/{session_id}/executions/{execution_id}/attempts/{attempt_generation}"
        ));
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Wait for a durable terminal decision. Inspect settlement separately;
    /// a recovered or superseded attempt can already have a terminal phase.
    pub async fn wait_execution_attempt_terminal(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.wait_execution_attempt(session_id, execution_id, attempt_generation, false, timeout)
            .await
    }

    /// Wait for this kernel to retire the exact attempt's owned effects.
    /// Recovery and retry supersession return an error rather than silently
    /// waiting for a replacement or treating interruption as successful drain.
    /// Dropping this wait does not cancel the server-owned execution.
    pub async fn wait_execution_attempt_settled(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.wait_execution_attempt(session_id, execution_id, attempt_generation, true, timeout)
            .await
    }

    async fn wait_execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        settled: bool,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        use agena_api::resource::ExecutionAttemptSettlement;
        tokio::time::timeout(timeout, async {
            loop {
                let attempt = self.execution_attempt(session_id, execution_id, attempt_generation).await?;
                if !settled && attempt.phase.is_terminal()
                    || settled && attempt.settlement == ExecutionAttemptSettlement::Settled
                {
                    return Ok(attempt);
                }
                if matches!(attempt.settlement,
                    ExecutionAttemptSettlement::Recovered | ExecutionAttemptSettlement::Superseded
                ) {
                    return Err(ClientError::Protocol(format!(
                        "attempt {execution_id}/{attempt_generation} cannot reach requested settlement: {:?}",
                        attempt.settlement,
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.map_err(|_| ClientError::Protocol(format!(
            "timed out waiting for attempt {execution_id}/{attempt_generation} to become {}",
            if settled { "settled" } else { "terminal" },
        )))?
    }

    pub async fn get_session_state(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.get_session_state_validated(session_id, false).await
    }

    /// Validate a snapshot after a known notification gap or page mismatch.
    /// A forced read still uses ETag and shares reads queued before dispatch.
    pub async fn get_session_state_validated(
        &self,
        session_id: i64,
        force: bool,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.conditional_json(
            &format!("session:{session_id}:state"),
            self.endpoint(&format!("/api/v1/sessions/{session_id}/state")),
            force,
        )
        .await
    }

    pub async fn session_cost_summary(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::SessionCostSummary, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/cost"))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn usage_stats(
        &self,
        period: agena_domain::UsagePeriod,
        from: Option<chrono::DateTime<chrono::Utc>>,
        to: Option<chrono::DateTime<chrono::Utc>>,
        provider_ids: &[String],
        model_ids: &[String],
        session_ids: &[i64],
        include_subagents: bool,
        timezone_offset_minutes: i32,
    ) -> Result<agena_domain::UsageStats, ClientError> {
        let mut url = self.endpoint("/api/v1/usage");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("period", period.label());
            if let Some(from) = from {
                query.append_pair("from", from.to_rfc3339().as_str());
            }
            if let Some(to) = to {
                query.append_pair("to", to.to_rfc3339().as_str());
            }
            if !provider_ids.is_empty() {
                query.append_pair("provider", provider_ids.join(",").as_str());
            }
            if !model_ids.is_empty() {
                query.append_pair("model", model_ids.join(",").as_str());
            }
            if !session_ids.is_empty() {
                query.append_pair(
                    "session",
                    session_ids
                        .iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                        .as_str(),
                );
            }
            query.append_pair("include_subagents", &include_subagents.to_string());
            query.append_pair(
                "timezone_offset_minutes",
                &timezone_offset_minutes.to_string(),
            );
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn session_overview(
        &self,
        workspace_id: Option<i64>,
        recent_limit: u64,
    ) -> Result<SessionOverviewResource, ClientError> {
        let mut url = self.endpoint("/api/v1/sessions/overview");
        {
            let mut query = url.query_pairs_mut();
            if let Some(workspace_id) = workspace_id {
                query.append_pair("workspace_id", &workspace_id.to_string());
            }
            query.append_pair("recent_limit", &recent_limit.to_string());
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetch one tool-call detail section. Transcript snapshots intentionally
    /// omit the collapsed raw sections, so callers should request this only
    /// when the corresponding disclosure row is opened.
    pub async fn session_tool_detail(
        &self,
        session_id: i64,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
    ) -> Result<agena_api::live::ToolDetailResource, ClientError> {
        let resource = if section == agena_api::live::ToolDetailSection::Presentation {
            format!("part:{part_id}")
        } else {
            format!("part:{part_id}:{}", section.as_str())
        };
        self.conditional_json(
            &resource,
            self.endpoint(&format!(
                "/api/v1/sessions/{session_id}/parts/{part_id}/tool-sections/{}",
                section.as_str()
            )),
            false,
        )
        .await
    }

    /// Fetch one bounded newest-first cursor page. The response rows are
    /// chronological, ready for transcript renderers. Tool-call input,
    /// metadata, and raw output remain omitted until `session_tool_detail`
    /// loads the corresponding disclosure section.
    pub async fn session_parts_page(
        &self,
        session_id: i64,
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/parts"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Reconcile a bounded set of already-loaded memberships. A requested id
    /// absent from the response has been removed or is no longer user-visible.
    pub async fn session_parts_by_ids(
        &self,
        session_id: i64,
        ids: &[i64],
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/parts"));
        url.query_pairs_mut().append_pair(
            "ids",
            &ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
        );
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetch the complete visible part history through the current bounded
    /// cursor-paged parts API. Pages are returned newest-first by cursor but
    /// each page is chronological, so page order is reversed before flattening.
    pub async fn session_all_parts(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_api::part::PartResource>, ClientError> {
        let mut cursor: Option<String> = None;
        let mut pages = Vec::new();
        loop {
            let page = self
                .session_parts_page(session_id, 200, cursor.as_deref())
                .await?;
            let next_cursor = page.page.next_cursor.clone();
            pages.push(page.parts);
            if !page.page.has_more {
                break;
            }
            let next_cursor = next_cursor.ok_or_else(|| {
                ClientError::Protocol(
                    "parts page reported has_more without a next cursor".to_owned(),
                )
            })?;
            if cursor.as_deref() == Some(next_cursor.as_str()) {
                return Err(ClientError::Protocol(
                    "parts pagination cursor did not advance".to_owned(),
                ));
            }
            cursor = Some(next_cursor);
        }
        pages.reverse();
        Ok(pages.into_iter().flatten().collect())
    }

    /// Read bounded run membership windows and factual summaries.
    pub async fn session_run_window(
        &self,
        session_id: i64,
        limit: u64,
        part_limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/runs"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            query.append_pair("part_limit", &part_limit.to_string());
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Read a bounded child range in one or more runs. Visual grouping is
    /// entirely the caller's responsibility.
    pub async fn session_run_parts_window(
        &self,
        session_id: i64,
        run_ids: &[i64],
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/parts"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            query.append_pair(
                "run_ids",
                &run_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            );
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn connect_session(&self, session_id: i64) -> Result<SessionConnection, ClientError> {
        let subscription = self
            .stream_changes(agena_api::Scope::Session { session_id })
            .await?;
        match self.get_session_state(session_id).await {
            Ok(snapshot) => Ok(SessionConnection {
                snapshot,
                subscription,
            }),
            Err(error) => {
                drop(subscription);
                Err(error)
            }
        }
    }

    pub async fn take_queued_message(
        &self,
        session_id: i64,
        execution_id: agena_domain::ExecutionId,
    ) -> Result<agena_domain::ComposerDocument, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/queue/{execution_id}/take"),
            serde_json::json!({"request_id": agena_domain::CommandId::new()}),
        )
        .await
    }

    pub async fn queued_message_for_edit(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
    ) -> Result<agena_api::resource::QueuedMessageEditResource, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/queue/{execution}"))
            .await
    }

    pub async fn edit_queued_message(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
        expected_revision: i64,
        document: agena_domain::ComposerDocument,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(&format!("/api/v1/sessions/{session_id}/queue/{execution}"),
            serde_json::json!({"request_id": agena_domain::CommandId::new(), "expected_revision":expected_revision,"document":document}),
        ).await
    }

    pub async fn delete_queued_message(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
    ) -> Result<SessionExecutionResource, ClientError> {
        let body = serde_json::json!({"request_id": agena_domain::CommandId::new()});
        let response = self
            .send_request(
                reqwest::Method::DELETE,
                self.endpoint(&format!("/api/v1/sessions/{session_id}/queue/{execution}")),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }

    pub async fn set_message_queue_paused(
        &self,
        session_id: i64,
        paused: bool,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/queue/pause"),
            serde_json::json!({"paused": paused}),
        )
        .await
    }

    pub async fn clear_message_queue(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/queue/clear"),
            serde_json::json!({"request_id": agena_domain::CommandId::new()}),
        )
        .await
    }

    pub async fn cancel_run(
        &self,
        session_id: i64,
        execution_id: Option<agena_domain::ExecutionId>,
    ) -> Result<agena_domain::CancellationOutcome, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/cancel"),
            serde_json::json!({ "execution_id": execution_id }),
        )
        .await
    }

    pub async fn reply_permission(
        &self,
        params: ReplyPermissionParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert("reply".to_string(), serde_json::to_value(params.reply)?);
        }
        self.post_json(
            &format!("/api/v1/sessions/{}/permission-replies", params.session_id),
            body,
        )
        .await
    }

    pub async fn reply_user_input(
        &self,
        params: ReplyUserInputParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert("reply".to_string(), serde_json::to_value(params.reply)?);
        }
        self.post_json(
            &format!("/api/v1/sessions/{}/user-input-replies", params.session_id),
            body,
        )
        .await
    }

    pub async fn mark_interactive_request_presented(
        &self,
        session_id: i64,
        request_id: &str,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/interactive"));
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(request_id)
            .push("present");
        let body = serde_json::json!({});
        let response = self
            .send_request(reqwest::Method::POST, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    pub async fn stream_changes(
        &self,
        scope: agena_api::Scope,
    ) -> Result<NotificationSubscription, ClientError> {
        let url = self.changes_stream_url(&scope);
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.send_request(reqwest::Method::GET, url, None, Some("text/event-stream")),
        )
        .await
        .map_err(|_| ClientError::Transport("live subscription handshake timed out".into()))??;
        let status = response.status();
        if !status.is_success() {
            let body = read_response_text_bounded(
                response,
                MAX_ERROR_RESPONSE_BYTES,
                "notification stream error response",
            )
            .await?;
            if let Ok(api) = serde_json::from_str::<agena_api::error::ApiError>(&body) {
                return Err(ClientError::Api(api));
            }
            return Err(ClientError::Transport(format!(
                "notification stream request failed ({status}): {}",
                body.trim()
            )));
        }

        let (tx, rx) = mpsc::channel(256);
        let reader = StreamReader::new(response.bytes_stream().map_err(std::io::Error::other));
        let mut frames = FramedRead::new(
            reader,
            SseDecoder::<String>::with_max_size(MAX_SSE_EVENT_BYTES),
        );
        let reads = self.reads.clone();
        reads.lock().await.checked_at = None;
        let lease = if matches!(scope, agena_api::Scope::Global) {
            let users = reads.lock().await.global_live_users.clone();
            users.fetch_add(1, Ordering::AcqRel);
            GlobalRevisionLease {
                users: Some(users),
                active: AtomicBool::new(true),
            }
        } else {
            GlobalRevisionLease {
                users: None,
                active: AtomicBool::new(false),
            }
        };
        let lease = Arc::new(lease);
        let stream_lease = RevisionStreamGuard(lease.clone());
        let task = tokio::spawn(async move {
            let _lease = stream_lease;
            while let Some(frame) = tokio::select! {
                _ = tx.closed() => None,
                frame = tokio::time::timeout(std::time::Duration::from_secs(60), frames.next()) => {
                    match frame {
                        Ok(frame) => frame,
                        Err(_) => {
                            let _ = tx.send(Err(ClientError::Transport("notification stream stalled".into()))).await;
                            None
                        }
                    }
                },
            } {
                let event = match frame {
                    Ok(SseFrame::Event(event)) => event,
                    Ok(SseFrame::Comment(_) | SseFrame::Retry(_)) => continue,
                    Err(error) => {
                        let _ = tx
                            .send(Err(ClientError::Protocol(format!(
                                "invalid or oversized notification event: {error}"
                            ))))
                            .await;
                        return;
                    }
                };
                if event.name != "notification" || event.data.trim().is_empty() {
                    continue;
                }
                let notification = match serde_json::from_str::<Notification>(&event.data) {
                    Ok(notification) => notification,
                    Err(error) => {
                        if let Err(send_error) = tx.send(Err(ClientError::Decode(error))).await {
                            tracing::debug!(
                                diagnostic = %send_error,
                                "notification decode failure receiver was dropped"
                            );
                        }
                        return;
                    }
                };
                if !Self::send_notification_frame(&tx, &reads, notification).await {
                    return;
                }
            }
        });

        Ok(NotificationSubscription {
            rx,
            task: Some(task),
            revision_lease: lease,
        })
    }

    pub async fn ask_btw(
        &self,
        session_id: i64,
        request: agena_api::resource::BtwRequest,
    ) -> Result<BtwSubscription, ClientError> {
        let body = serde_json::to_value(request)?;
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint(&format!("/api/v1/sessions/{session_id}/btw")),
                Some(&body),
                Some("text/event-stream"),
            )
            .await?;
        if !response.status().is_success() {
            return self
                .parse_json::<agena_api::resource::BtwAnswer>(response)
                .await
                .and_then(|_| Err(ClientError::Protocol("Expected a BTW stream".into())));
        }
        let (tx, rx) = mpsc::channel(2);
        let task = tokio::spawn(async move {
            let reader = StreamReader::new(response.bytes_stream().map_err(std::io::Error::other));
            let mut frames = FramedRead::new(
                reader,
                SseDecoder::<String>::with_max_size(MAX_SSE_EVENT_BYTES),
            );
            loop {
                let frame = tokio::select! {
                    _ = tx.closed() => return,
                    frame = tokio::time::timeout(std::time::Duration::from_secs(60), frames.next()) => frame,
                };
                let result = match frame {
                    Ok(Some(Ok(SseFrame::Event(event)))) if event.name == "btw" => {
                        serde_json::from_str::<agena_api::resource::BtwAnswer>(&event.data)
                            .map_err(ClientError::Decode)
                    }
                    Ok(Some(Ok(SseFrame::Comment(_) | SseFrame::Retry(_)))) => continue,
                    Ok(Some(Ok(SseFrame::Event(_)))) => {
                        Err(ClientError::Protocol("Unexpected BTW event".into()))
                    }
                    Ok(Some(Err(error))) => Err(ClientError::Protocol(format!(
                        "Invalid BTW stream: {error}"
                    ))),
                    Ok(None) => Err(ClientError::Protocol(
                        "BTW stream ended before completion".into(),
                    )),
                    Err(_) => Err(ClientError::Transport("BTW stream stalled".into())),
                };
                let done = result.as_ref().map_or(true, |answer| answer.done);
                if tx.send(result).await.is_err() || done {
                    return;
                }
            }
        });
        Ok(BtwSubscription { rx, task })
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

fn sanitize_download_filename(value: &str) -> String {
    let name = agena_domain::safe_attachment_filename(value);
    if name.is_empty() {
        "workspace-file".into()
    } else {
        name
    }
}

// RFC 6266: prefer UTF-8 filename*; percent decoding is NOT form decoding
// (a literal '+' in a filename must not become a space).
fn download_filename(value: &str) -> Option<String> {
    let mut fallback = None;
    for parameter in value.split(';').skip(1) {
        let Some((key, value)) = parameter.trim().split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if key.trim().eq_ignore_ascii_case("filename*") {
            let mut fields = value.splitn(3, '\'');
            let charset = fields.next().unwrap_or_default();
            let _language = fields.next();
            let Some(encoded) = fields.next() else {
                continue;
            };
            if !charset.eq_ignore_ascii_case("UTF-8") {
                continue;
            }
            let mut bytes = Vec::new();
            let mut input = encoded.as_bytes().iter().copied();
            let mut valid = true;
            while let Some(byte) = input.next() {
                if byte == b'%' {
                    let pair = input.next().zip(input.next()).and_then(|(a, b)| {
                        char::from(a)
                            .to_digit(16)
                            .zip(char::from(b).to_digit(16))
                            .map(|(a, b)| (a * 16 + b) as u8)
                    });
                    match pair {
                        Some(byte) => bytes.push(byte),
                        None => {
                            valid = false;
                            break;
                        }
                    }
                } else {
                    bytes.push(byte);
                }
            }
            if valid && let Ok(name) = String::from_utf8(bytes) {
                return Some(sanitize_download_filename(&name));
            }
        } else if key.trim().eq_ignore_ascii_case("filename") {
            fallback = Some(sanitize_download_filename(value));
        }
    }
    fallback
}
