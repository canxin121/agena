//! Bounded, revision-bound OAuth sign-in sessions for external MCP connections.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use agena_domain::mcp_connections::{McpOAuthDevicePollStatus, McpOAuthDeviceStart};
use chrono::{SecondsFormat, Utc};
use oauth2::CsrfToken;
use rmcp::transport::auth::{
    AuthorizationManager, AuthorizationRequest, OAuthState, OAuthTokenResponse,
};
use rmcp::transport::{CredentialStore, StoredCredentials};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::oauth_http::{AuthorizedOAuthHttpClient, OAuthAuthorizationSlot};
use crate::{
    FileOAuthCredentialStore, McpError, McpHttpNetworkAuthorizer, McpResult, credential_store_name,
};

const FLOW_LIFETIME: Duration = Duration::from_secs(600);
const AUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PENDING_FLOWS: usize = 32;
const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEFAULT_DEVICE_POLL_INTERVAL_SECS: u64 = 5;
const MAX_DEVICE_POLL_INTERVAL_SECS: u64 = 60;

/// Result of starting an interactive browser OAuth 2.1 authorization flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOAuthStart {
    pub flow_id: String,
    pub authorization_url: String,
    pub expires_at: String,
}

/// Outcome of a single OAuth 2.0 device-code polling attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOAuthDevicePollOutcome {
    pub status: McpOAuthDevicePollStatus,
    pub interval_secs: Option<u64>,
    pub message: Option<String>,
}

/// Optional client identity supplied before OAuth sign-in. Debug output never
/// includes registration credentials or a potentially sensitive metadata URL.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct McpOAuthRegistration {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub client_metadata_url: Option<String>,
}

impl std::fmt::Debug for McpOAuthRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpOAuthRegistration")
            .field("client_id_configured", &self.client_id.is_some())
            .field("client_secret_configured", &self.client_secret.is_some())
            .field(
                "client_metadata_url_configured",
                &self.client_metadata_url.is_some(),
            )
            .finish()
    }
}

impl McpOAuthRegistration {
    fn apply(self, mut request: AuthorizationRequest) -> McpResult<AuthorizationRequest> {
        if self.client_secret.is_some() && self.client_id.is_none() {
            return Err(McpError::Auth(
                "A pre-registered client ID is required with a client secret.".into(),
            ));
        }
        if let Some(client_id) = self.client_id {
            if client_id.trim().is_empty() || client_id.chars().any(char::is_control) {
                return Err(McpError::Auth(
                    "The OAuth client ID must be nonempty and contain no control characters."
                        .into(),
                ));
            }
            request = request.with_preregistered_client(client_id);
        }
        if let Some(secret) = self.client_secret {
            if secret.trim().is_empty() {
                return Err(McpError::Auth(
                    "The OAuth client secret must not be empty.".into(),
                ));
            }
            request = request.with_client_secret(secret);
        }
        if let Some(metadata_url) = self.client_metadata_url {
            let url = Url::parse(&metadata_url).map_err(|_| McpError::Auth("The OAuth client metadata URL must be an absolute HTTPS URL with a non-root path.".into()))?;
            validate_http_url(&url)?;
            if url.scheme() != "https" || url.path() == "/" {
                return Err(McpError::Auth(
                    "The OAuth client metadata URL must use HTTPS and have a non-root path.".into(),
                ));
            }
            request = request.with_client_metadata_url(metadata_url);
        }
        Ok(request)
    }
}

/// Durable binding of an OAuth record to the requested scopes and client
/// identity. Sorting scopes avoids unnecessary sign-in after reordering them;
/// changing any registration credential requires a fresh authorization.
pub fn oauth_credential_binding(scopes: &[String], registration: &McpOAuthRegistration) -> String {
    let mut digest = Sha256::new();
    digest.update(b"agena-mcp-oauth-binding-v1\0");
    let scopes = scopes.iter().collect::<std::collections::BTreeSet<_>>();
    digest.update((scopes.len() as u64).to_be_bytes());
    for scope in scopes {
        digest.update((scope.len() as u64).to_be_bytes());
        digest.update(scope.as_bytes());
    }
    for value in [
        &registration.client_id,
        &registration.client_secret,
        &registration.client_metadata_url,
    ] {
        digest.update([u8::from(value.is_some())]);
        if let Some(value) = value {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value.as_bytes());
        }
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct PendingAuthorization {
    server: String,
    endpoint: Url,
    redirect_uri: Url,
    binding_revision: String,
    deadline: tokio::time::Instant,
    state: OAuthState,
    network_authorization: Arc<OAuthAuthorizationSlot>,
    _permit: OwnedSemaphorePermit,
}

struct PendingDeviceAuthorization {
    server: String,
    endpoint: Url,
    token_endpoint: Url,
    issuer: Option<String>,
    client_id: String,
    client_secret: Option<String>,
    device_code: String,
    credential_binding: String,
    binding_revision: String,
    interval_secs: u64,
    deadline: tokio::time::Instant,
    network_authorization: Arc<OAuthAuthorizationSlot>,
    _permit: OwnedSemaphorePermit,
}

/// Orchestrates interactive PKCE and device-code OAuth login flows for MCP servers.
pub struct McpOAuthSessionManager {
    pending: Mutex<BTreeMap<String, PendingAuthorization>>,
    pending_device: Mutex<BTreeMap<String, PendingDeviceAuthorization>>,
    operations: Mutex<BTreeMap<String, Weak<Mutex<()>>>>,
    capacity: Arc<Semaphore>,
    shutdown: CancellationToken,
    secret_store: Option<Arc<dyn agena_secret_store::SecretStore>>,
}

impl Default for McpOAuthSessionManager {
    fn default() -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            pending_device: Mutex::new(BTreeMap::new()),
            operations: Mutex::new(BTreeMap::new()),
            capacity: Arc::new(Semaphore::new(MAX_PENDING_FLOWS)),
            shutdown: CancellationToken::new(),
            secret_store: None,
        }
    }
}

impl McpOAuthSessionManager {
    /// Creates an OAuth session manager backed by a custom `SecretStore`.
    pub fn with_secret_store(store: Arc<dyn agena_secret_store::SecretStore>) -> Self {
        Self {
            secret_store: Some(store),
            ..Self::default()
        }
    }

    fn credential_store(
        &self,
        server: &str,
        endpoint: &Url,
    ) -> McpResult<FileOAuthCredentialStore> {
        let server = credential_store_name(server, endpoint);
        match self.secret_store.as_ref() {
            Some(store) => FileOAuthCredentialStore::with_secret_store(&server, Arc::clone(store)),
            None => FileOAuthCredentialStore::new(&server),
        }
        .map_err(|_| McpError::Auth("Could not open the MCP OAuth credential store.".into()))
    }

    /// Begins a browser PKCE OAuth flow using dynamic client registration.
    pub async fn begin(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        redirect_uri: &str,
        binding_revision: String,
    ) -> McpResult<McpOAuthStart> {
        self.begin_with_registration(
            server,
            endpoint,
            scopes,
            redirect_uri,
            binding_revision,
            McpOAuthRegistration::default(),
        )
        .await
    }

    /// Begins a browser PKCE OAuth flow with an explicit client registration mode.
    pub async fn begin_with_registration(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        redirect_uri: &str,
        binding_revision: String,
        registration: McpOAuthRegistration,
    ) -> McpResult<McpOAuthStart> {
        self.begin_internal(
            server,
            endpoint,
            scopes,
            redirect_uri,
            binding_revision,
            registration,
            None,
        )
        .await
    }

    /// Begins a browser PKCE OAuth flow guarded by a per-request network authorizer.
    pub async fn begin_authorized(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        redirect_uri: &str,
        binding_revision: String,
        registration: McpOAuthRegistration,
        authorizer: Arc<dyn McpHttpNetworkAuthorizer>,
    ) -> McpResult<McpOAuthStart> {
        self.begin_internal(
            server,
            endpoint,
            scopes,
            redirect_uri,
            binding_revision,
            registration,
            Some(authorizer),
        )
        .await
    }

    async fn begin_internal(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        redirect_uri: &str,
        binding_revision: String,
        registration: McpOAuthRegistration,
        authorizer: Option<Arc<dyn McpHttpNetworkAuthorizer>>,
    ) -> McpResult<McpOAuthStart> {
        if self.shutdown.is_cancelled() {
            return Err(McpError::Shutdown);
        }
        if server.trim().is_empty() || binding_revision.is_empty() {
            return Err(McpError::Auth(
                "The OAuth connection binding is missing.".into(),
            ));
        }
        validate_http_url(&endpoint)?;
        let redirect = Url::parse(redirect_uri).map_err(|_| {
            McpError::Auth("The OAuth redirect URI must be an absolute HTTP(S) URL.".into())
        })?;
        validate_http_url(&redirect)?;
        if redirect.query().is_some() {
            return Err(McpError::Auth(
                "The OAuth redirect URI must not contain a query string.".into(),
            ));
        }
        let credential_binding = oauth_credential_binding(&scopes, &registration);
        let request = registration.apply(
            AuthorizationRequest::new(redirect.as_str())
                .with_scopes(scopes)
                .with_client_name("Agena")
                .with_application_type(if is_loopback(&redirect) {
                    "native"
                } else {
                    "web"
                }),
        )?;
        self.expire().await;
        let permit = Arc::clone(&self.capacity)
            .try_acquire_owned()
            .map_err(|_| {
                McpError::Auth(
                    "Too many pending MCP sign-ins. Complete or cancel an existing sign-in.".into(),
                )
            })?;
        let operation = self.operation(server).await;
        let _operation_guard = operation.lock().await;
        let network_authorization = Arc::new(OAuthAuthorizationSlot::default());
        let _authorization_scope = network_authorization.install(authorizer);
        let prepared = async {
            let client = Arc::new(AuthorizedOAuthHttpClient::new(Arc::clone(
                &network_authorization,
            ))?);
            let mut manager =
                AuthorizationManager::new_with_oauth_http_client(endpoint.clone(), client)
                    .await
                    .map_err(|_| McpError::Auth("Could not initialize MCP OAuth.".into()))?;
            manager.set_credential_store(
                self.credential_store(server, &endpoint)?
                    .with_binding(credential_binding),
            );
            let mut state = OAuthState::Unauthorized(manager);
            state.start_authorization(request).await
                .map_err(|_| McpError::Auth("OAuth discovery or client registration failed. Check the server and its configured OAuth client identity.".into()))?;
            let authorization_url = state.get_authorization_url().await.map_err(|_| {
                McpError::Auth("The OAuth provider did not return an authorization URL.".into())
            })?;
            let parsed_authorization_url = Url::parse(&authorization_url).map_err(|_| {
                McpError::Auth("The OAuth provider returned an invalid authorization URL.".into())
            })?;
            validate_http_url(&parsed_authorization_url)?;
            Ok::<_, McpError>((state, authorization_url))
        };
        let prepared = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(McpError::Shutdown),
            result = tokio::time::timeout(AUTH_REQUEST_TIMEOUT, prepared) => result
                .map_err(|_| McpError::Auth("MCP OAuth sign-in preparation timed out.".into()))?,
        };
        if let Some(error) = network_authorization.take_failure() {
            return Err(error);
        }
        let (state, authorization_url) = prepared?;
        let flow_id = CsrfToken::new_random().secret().clone();
        let expires_at = (Utc::now() + chrono::Duration::seconds(FLOW_LIFETIME.as_secs() as i64))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut pending = self.pending.lock().await;
        if self.shutdown.is_cancelled() {
            return Err(McpError::Shutdown);
        }
        // A new sign-in for the same connection replaces its old pending flow.
        // Different connections never evict one another silently.
        pending.retain(|_, flow| flow.server != server);
        pending.insert(
            flow_id.clone(),
            PendingAuthorization {
                server: server.to_owned(),
                endpoint,
                redirect_uri: redirect,
                binding_revision,
                deadline: tokio::time::Instant::now() + FLOW_LIFETIME,
                state,
                network_authorization,
                _permit: permit,
            },
        );
        Ok(McpOAuthStart {
            flow_id,
            authorization_url,
            expires_at,
        })
    }

    /// Completes a pending browser PKCE OAuth flow with the returned authorization code and state.
    pub async fn complete(
        &self,
        flow_id: &str,
        callback_url: &str,
        expected_binding_revision: &str,
    ) -> McpResult<()> {
        self.complete_internal(flow_id, callback_url, expected_binding_revision, None)
            .await
    }

    /// Completes a pending browser PKCE OAuth flow under an explicit network authorizer.
    pub async fn complete_authorized(
        &self,
        flow_id: &str,
        callback_url: &str,
        expected_binding_revision: &str,
        authorizer: Arc<dyn McpHttpNetworkAuthorizer>,
    ) -> McpResult<()> {
        self.complete_internal(
            flow_id,
            callback_url,
            expected_binding_revision,
            Some(authorizer),
        )
        .await
    }

    async fn complete_internal(
        &self,
        flow_id: &str,
        callback_url: &str,
        expected_binding_revision: &str,
        authorizer: Option<Arc<dyn McpHttpNetworkAuthorizer>>,
    ) -> McpResult<()> {
        self.expire().await;
        let server = self
            .pending
            .lock()
            .await
            .get(flow_id)
            .map(|flow| flow.server.clone())
            .ok_or_else(expired_flow)?;
        let operation = self.operation(&server).await;
        let _operation_guard = operation.lock().await;
        let mut flow = {
            let mut pending = self.pending.lock().await;
            let flow = pending.get(flow_id).ok_or_else(expired_flow)?;
            if flow.deadline <= tokio::time::Instant::now() {
                pending.remove(flow_id);
                return Err(expired_flow());
            }
            if flow.binding_revision != expected_binding_revision {
                return Err(McpError::Auth(
                    "The MCP connection changed during sign-in. Start sign-in again.".into(),
                ));
            }
            let callback = Url::parse(callback_url)
                .map_err(|_| McpError::Auth("Paste the complete OAuth callback URL.".into()))?;
            if !same_redirect(&flow.redirect_uri, &callback) {
                return Err(McpError::Auth(
                    "The OAuth callback does not match the registered redirect URI.".into(),
                ));
            }
            // Check that the stored endpoint remains valid without returning it
            // in diagnostics; the revision binds it to the current definition.
            validate_http_url(&flow.endpoint)?;
            pending
                .remove(flow_id)
                .expect("validated pending OAuth flow")
        };
        let _authorization_scope = flow.network_authorization.install(authorizer);
        let result = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(McpError::Shutdown),
            result = tokio::time::timeout(AUTH_REQUEST_TIMEOUT, flow.state.handle_callback_url(callback_url)) => {
                result.map_err(|_| McpError::Auth("MCP OAuth token exchange timed out. Start sign-in again.".into()))?
                    .map_err(|_| McpError::Auth("OAuth callback validation or token exchange failed. Start sign-in again.".into()))
            }
        };
        match flow.network_authorization.take_failure() {
            Some(error) => Err(error),
            None => result,
        }
    }

    /// Begins an OAuth 2.0 device authorization grant flow for `server`.
    pub async fn begin_device(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        binding_revision: String,
        registration: McpOAuthRegistration,
    ) -> McpResult<McpOAuthDeviceStart> {
        self.begin_device_internal(
            server,
            endpoint,
            scopes,
            binding_revision,
            registration,
            None,
        )
        .await
    }

    /// Begins an OAuth 2.0 device authorization grant flow under an explicit network authorizer.
    pub async fn begin_device_authorized(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        binding_revision: String,
        registration: McpOAuthRegistration,
        authorizer: Arc<dyn McpHttpNetworkAuthorizer>,
    ) -> McpResult<McpOAuthDeviceStart> {
        self.begin_device_internal(
            server,
            endpoint,
            scopes,
            binding_revision,
            registration,
            Some(authorizer),
        )
        .await
    }

    async fn begin_device_internal(
        &self,
        server: &str,
        endpoint: Url,
        scopes: Vec<String>,
        binding_revision: String,
        registration: McpOAuthRegistration,
        authorizer: Option<Arc<dyn McpHttpNetworkAuthorizer>>,
    ) -> McpResult<McpOAuthDeviceStart> {
        if self.shutdown.is_cancelled() {
            return Err(McpError::Shutdown);
        }
        if server.trim().is_empty() || binding_revision.is_empty() {
            return Err(McpError::Auth(
                "The OAuth connection binding is missing.".into(),
            ));
        }
        validate_http_url(&endpoint)?;
        if registration.client_secret.is_some() && registration.client_id.is_none() {
            return Err(McpError::Auth(
                "A pre-registered client ID is required with a client secret.".into(),
            ));
        }
        if let Some(client_id) = &registration.client_id
            && (client_id.trim().is_empty() || client_id.chars().any(char::is_control))
        {
            return Err(McpError::Auth(
                "The OAuth client ID must be nonempty and contain no control characters.".into(),
            ));
        }
        if let Some(secret) = &registration.client_secret
            && secret.trim().is_empty()
        {
            return Err(McpError::Auth(
                "The OAuth client secret must not be empty.".into(),
            ));
        }
        let credential_binding = oauth_credential_binding(&scopes, &registration);
        self.expire().await;
        let permit = Arc::clone(&self.capacity)
            .try_acquire_owned()
            .map_err(|_| {
                McpError::Auth(
                    "Too many pending MCP sign-ins. Complete or cancel an existing sign-in.".into(),
                )
            })?;
        let operation = self.operation(server).await;
        let _operation_guard = operation.lock().await;
        let network_authorization = Arc::new(OAuthAuthorizationSlot::default());
        let _authorization_scope = network_authorization.install(authorizer);
        let prepared = async {
            let client = AuthorizedOAuthHttpClient::new(Arc::clone(&network_authorization))?;
            let metadata = discover_device_metadata(&client, &endpoint).await?;
            let client_id = match registration.client_id.clone() {
                Some(id) => id,
                None => {
                    if let Some(reg_endpoint) = &metadata.registration_endpoint {
                        register_device_client(&client, reg_endpoint).await?
                    } else {
                        return Err(McpError::Auth(
                            "OAuth device authorization requires a configured client ID or dynamic client registration endpoint."
                                .into(),
                        ));
                    }
                }
            };
            let mut form = vec![("client_id", client_id.as_str())];
            let scope_value = scopes
                .iter()
                .map(String::as_str)
                .filter(|scope| !scope.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !scope_value.is_empty() {
                form.push(("scope", scope_value.as_str()));
            }
            if let Some(secret) = registration.client_secret.as_deref() {
                form.push(("client_secret", secret));
            }
            let (status, body) =
                oauth_post_form(&client, &metadata.device_authorization_endpoint, &form).await?;
            if !(200..300).contains(&status) {
                return Err(McpError::Auth(
                    "The OAuth authorization server rejected the device authorization request."
                        .into(),
                ));
            }
            let payload: DeviceAuthorizationResponse = serde_json::from_slice(&body).map_err(|_| {
                McpError::Auth(
                    "The OAuth authorization server returned an invalid device authorization response."
                        .into(),
                )
            })?;
            if payload.device_code.trim().is_empty()
                || payload.user_code.trim().is_empty()
                || payload.user_code.len() > 128
                || payload.user_code.chars().any(char::is_control)
            {
                return Err(McpError::Auth(
                    "The OAuth device authorization response is missing required codes.".into(),
                ));
            }
            let verification_uri = Url::parse(&payload.verification_uri).map_err(|_| {
                McpError::Auth("The OAuth provider returned an invalid verification URI.".into())
            })?;
            validate_http_url(&verification_uri)?;
            let verification_uri_complete = match payload.verification_uri_complete {
                Some(complete) => {
                    let parsed = Url::parse(&complete).map_err(|_| {
                        McpError::Auth(
                            "The OAuth provider returned an invalid verification URI.".into(),
                        )
                    })?;
                    validate_http_url(&parsed)?;
                    Some(parsed.to_string())
                }
                None => None,
            };
            let expires_in = payload
                .expires_in
                .unwrap_or(FLOW_LIFETIME.as_secs())
                .clamp(1, FLOW_LIFETIME.as_secs());
            let interval_secs = payload
                .interval
                .unwrap_or(DEFAULT_DEVICE_POLL_INTERVAL_SECS)
                .clamp(1, MAX_DEVICE_POLL_INTERVAL_SECS);
            Ok::<_, McpError>((
                metadata,
                client_id,
                payload.device_code,
                payload.user_code,
                verification_uri.to_string(),
                verification_uri_complete,
                expires_in,
                interval_secs,
            ))
        };
        let prepared = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(McpError::Shutdown),
            result = tokio::time::timeout(AUTH_REQUEST_TIMEOUT, prepared) => result
                .map_err(|_| McpError::Auth("MCP OAuth device authorization timed out.".into()))?,
        };
        if let Some(error) = network_authorization.take_failure() {
            return Err(error);
        }
        let (
            metadata,
            client_id,
            device_code,
            user_code,
            verification_uri,
            verification_uri_complete,
            expires_in,
            interval_secs,
        ) = prepared?;
        let flow_id = CsrfToken::new_random().secret().clone();
        let lifetime = Duration::from_secs(expires_in);
        let expires_at = (Utc::now() + chrono::Duration::seconds(expires_in as i64))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut pending_device = self.pending_device.lock().await;
        if self.shutdown.is_cancelled() {
            return Err(McpError::Shutdown);
        }
        pending_device.retain(|_, flow| flow.server != server);
        pending_device.insert(
            flow_id.clone(),
            PendingDeviceAuthorization {
                server: server.to_owned(),
                endpoint,
                token_endpoint: metadata.token_endpoint,
                issuer: metadata.issuer,
                client_id,
                client_secret: registration.client_secret,
                device_code,
                credential_binding,
                binding_revision,
                interval_secs,
                deadline: tokio::time::Instant::now() + lifetime,
                network_authorization,
                _permit: permit,
            },
        );
        Ok(McpOAuthDeviceStart {
            flow_id,
            verification_uri,
            verification_uri_complete,
            user_code,
            expires_at,
            interval_secs,
        })
    }

    /// Polls the token endpoint once for a pending device-code OAuth flow.
    pub async fn poll_device(
        &self,
        flow_id: &str,
        expected_binding_revision: &str,
    ) -> McpResult<McpOAuthDevicePollOutcome> {
        self.poll_device_internal(flow_id, expected_binding_revision, None)
            .await
    }

    /// Polls the token endpoint once for a pending device-code flow under a network authorizer.
    pub async fn poll_device_authorized(
        &self,
        flow_id: &str,
        expected_binding_revision: &str,
        authorizer: Arc<dyn McpHttpNetworkAuthorizer>,
    ) -> McpResult<McpOAuthDevicePollOutcome> {
        self.poll_device_internal(flow_id, expected_binding_revision, Some(authorizer))
            .await
    }

    async fn poll_device_internal(
        &self,
        flow_id: &str,
        expected_binding_revision: &str,
        authorizer: Option<Arc<dyn McpHttpNetworkAuthorizer>>,
    ) -> McpResult<McpOAuthDevicePollOutcome> {
        if self.shutdown.is_cancelled() {
            return Err(McpError::Shutdown);
        }
        self.expire().await;
        let server = self
            .pending_device
            .lock()
            .await
            .get(flow_id)
            .map(|flow| flow.server.clone())
            .ok_or_else(expired_flow)?;
        let operation = self.operation(&server).await;
        let _operation_guard = operation.lock().await;
        let (
            endpoint,
            token_endpoint,
            issuer,
            client_id,
            client_secret,
            device_code,
            credential_binding,
            interval_secs,
            network_authorization,
        ) = {
            let mut pending = self.pending_device.lock().await;
            let flow = pending.get(flow_id).ok_or_else(expired_flow)?;
            if flow.deadline <= tokio::time::Instant::now() {
                pending.remove(flow_id);
                return Ok(McpOAuthDevicePollOutcome {
                    status: McpOAuthDevicePollStatus::Expired,
                    interval_secs: None,
                    message: Some("The OAuth device code expired. Start sign-in again.".into()),
                });
            }
            if flow.binding_revision != expected_binding_revision {
                return Err(McpError::Auth(
                    "The MCP connection changed during sign-in. Start sign-in again.".into(),
                ));
            }
            validate_http_url(&flow.endpoint)?;
            validate_http_url(&flow.token_endpoint)?;
            (
                flow.endpoint.clone(),
                flow.token_endpoint.clone(),
                flow.issuer.clone(),
                flow.client_id.clone(),
                flow.client_secret.clone(),
                flow.device_code.clone(),
                flow.credential_binding.clone(),
                flow.interval_secs,
                Arc::clone(&flow.network_authorization),
            )
        };
        let _authorization_scope = network_authorization.install(authorizer);
        let polled = async {
            let client = AuthorizedOAuthHttpClient::new(Arc::clone(&network_authorization))?;
            let mut form = vec![
                ("grant_type", DEVICE_GRANT_TYPE),
                ("device_code", device_code.as_str()),
                ("client_id", client_id.as_str()),
            ];
            if let Some(secret) = client_secret.as_deref() {
                form.push(("client_secret", secret));
            }
            oauth_post_form(&client, &token_endpoint, &form).await
        };
        let polled = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(McpError::Shutdown),
            result = tokio::time::timeout(AUTH_REQUEST_TIMEOUT, polled) => result
                .map_err(|_| McpError::Auth("MCP OAuth device token poll timed out.".into()))?,
        };
        if let Some(error) = network_authorization.take_failure() {
            return Err(error);
        }
        let (status, body) = polled?;
        if (200..300).contains(&status) {
            let mut value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
                McpError::Auth("The OAuth token server returned an invalid token payload.".into())
            })?;
            let Some(object) = value.as_object_mut() else {
                return Err(McpError::Auth(
                    "The OAuth token server returned an invalid token payload.".into(),
                ));
            };
            let access_token = object
                .get("access_token")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if access_token.trim().is_empty() {
                return Err(McpError::Auth(
                    "The OAuth token response did not include an access token.".into(),
                ));
            }
            if !object.contains_key("token_type") {
                object.insert("token_type".into(), serde_json::json!("Bearer"));
            }
            let granted_scopes = object
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .map(|raw| {
                    raw.split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let token_response: OAuthTokenResponse = serde_json::from_value(value)
                .map_err(|_| McpError::Auth("Could not decode the OAuth token response.".into()))?;
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let store = self
                .credential_store(&server, &endpoint)?
                .with_binding(credential_binding);
            store
                .save(
                    StoredCredentials::new(
                        client_id,
                        Some(token_response),
                        granted_scopes,
                        Some(now_secs),
                    )
                    .with_issuer(issuer),
                )
                .await
                .map_err(|_| {
                    McpError::Auth("Could not persist the MCP OAuth credential.".into())
                })?;
            self.pending_device.lock().await.remove(flow_id);
            return Ok(McpOAuthDevicePollOutcome {
                status: McpOAuthDevicePollStatus::Authorized,
                interval_secs: None,
                message: None,
            });
        }
        let error_code = serde_json::from_slice::<DeviceTokenErrorResponse>(&body)
            .ok()
            .and_then(|err| err.error);
        match error_code.as_deref() {
            Some("authorization_pending") => Ok(McpOAuthDevicePollOutcome {
                status: McpOAuthDevicePollStatus::Pending,
                interval_secs: Some(interval_secs),
                message: Some("Waiting for authorization in the browser.".into()),
            }),
            Some("slow_down") => {
                let next_interval =
                    (interval_secs.saturating_add(5)).min(MAX_DEVICE_POLL_INTERVAL_SECS);
                if let Some(flow) = self.pending_device.lock().await.get_mut(flow_id) {
                    flow.interval_secs = next_interval;
                }
                Ok(McpOAuthDevicePollOutcome {
                    status: McpOAuthDevicePollStatus::SlowDown,
                    interval_secs: Some(next_interval),
                    message: Some("Polling interval increased per server request.".into()),
                })
            }
            Some("access_denied") => {
                self.pending_device.lock().await.remove(flow_id);
                Ok(McpOAuthDevicePollOutcome {
                    status: McpOAuthDevicePollStatus::Denied,
                    interval_secs: None,
                    message: Some("Device authorization was declined.".into()),
                })
            }
            Some("expired_token") => {
                self.pending_device.lock().await.remove(flow_id);
                Ok(McpOAuthDevicePollOutcome {
                    status: McpOAuthDevicePollStatus::Expired,
                    interval_secs: None,
                    message: Some("The OAuth device code expired. Start sign-in again.".into()),
                })
            }
            _ => {
                self.pending_device.lock().await.remove(flow_id);
                Err(McpError::Auth(
                    "OAuth device authorization failed. Start sign-in again.".into(),
                ))
            }
        }
    }

    /// Cancels and removes a pending PKCE or device-code flow by `flow_id`.
    pub async fn cancel(&self, flow_id: &str) -> bool {
        let removed_pkce = self.pending.lock().await.remove(flow_id).is_some();
        let removed_device = self.pending_device.lock().await.remove(flow_id).is_some();
        removed_pkce || removed_device
    }

    /// Cancel only a flow owned by the selected connection revision. A stale
    /// or wrong connection ID cannot cancel another connection's pending login.
    pub async fn cancel_checked(&self, flow_id: &str, binding_revision: &str) -> McpResult<bool> {
        self.expire().await;
        {
            let mut pending = self.pending.lock().await;
            if let Some(flow) = pending.get(flow_id) {
                if flow.binding_revision != binding_revision {
                    return Err(McpError::Auth(
                        "The MCP sign-in belongs to a different connection revision.".into(),
                    ));
                }
                return Ok(pending.remove(flow_id).is_some());
            }
        }
        let mut pending_device = self.pending_device.lock().await;
        let Some(flow) = pending_device.get(flow_id) else {
            return Ok(false);
        };
        if flow.binding_revision != binding_revision {
            return Err(McpError::Auth(
                "The MCP sign-in belongs to a different connection revision.".into(),
            ));
        }
        Ok(pending_device.remove(flow_id).is_some())
    }

    /// Clears persisted OAuth credentials and cancels pending flows for `server`.
    pub async fn logout(&self, server: &str, endpoint: &Url) -> McpResult<()> {
        let operation = self.operation(server).await;
        let _operation_guard = operation.lock().await;
        self.pending
            .lock()
            .await
            .retain(|_, flow| flow.server != server || flow.endpoint != *endpoint);
        self.pending_device
            .lock()
            .await
            .retain(|_, flow| flow.server != server || flow.endpoint != *endpoint);
        let store = self.credential_store(server, endpoint)?;
        crate::token_store::SECRET_STORE_WORKERS
            .run(move || store.delete())
            .await
            .map_err(|_| McpError::Auth("Could not access the MCP OAuth credential store.".into()))?
            .map_err(|_| McpError::Auth("Could not remove the MCP OAuth credential.".into()))
    }

    /// Cancels all in-flight OAuth flows and signals shutdown.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.pending.lock().await.clear();
        self.pending_device.lock().await.clear();
    }

    async fn expire(&self) {
        let now = tokio::time::Instant::now();
        self.pending
            .lock()
            .await
            .retain(|_, flow| flow.deadline > now);
        self.pending_device
            .lock()
            .await
            .retain(|_, flow| flow.deadline > now);
    }

    async fn operation(&self, server: &str) -> Arc<Mutex<()>> {
        let mut operations = self.operations.lock().await;
        operations.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = operations.get(server).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(Mutex::new(()));
            operations.insert(server.to_owned(), Arc::downgrade(&lock));
            lock
        }
    }
}

fn expired_flow() -> McpError {
    McpError::Auth(
        "This MCP sign-in is missing, expired, or already completed. Start sign-in again.".into(),
    )
}

fn validate_http_url(url: &Url) -> McpResult<()> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(McpError::Auth(
            "OAuth URLs must be absolute HTTP(S) URLs without user information or fragments."
                .into(),
        ));
    }
    Ok(())
}

fn same_redirect(expected: &Url, actual: &Url) -> bool {
    expected.scheme() == actual.scheme()
        && expected.host_str() == actual.host_str()
        && expected.port_or_known_default() == actual.port_or_known_default()
        && expected.path() == actual.path()
        && actual.username().is_empty()
        && actual.password().is_none()
        && actual.fragment().is_none()
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

struct DeviceMetadata {
    device_authorization_endpoint: Url,
    token_endpoint: Url,
    registration_endpoint: Option<Url>,
    issuer: Option<String>,
}

#[derive(Deserialize)]
struct ProtectedResourceMetadata {
    #[serde(default)]
    authorization_servers: Vec<String>,
}

#[derive(Deserialize)]
struct AuthorizationServerMetadata {
    #[serde(default)]
    issuer: Option<String>,
    #[serde(default)]
    device_authorization_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint: Option<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
}

#[derive(Deserialize)]
struct DeviceAuthorizationResponse {
    device_code: String,
    user_code: String,
    #[serde(alias = "verification_url")]
    verification_uri: String,
    #[serde(default, alias = "verification_url_complete")]
    verification_uri_complete: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct DeviceTokenErrorResponse {
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct DynamicClientRegistrationResponse {
    client_id: String,
}

async fn oauth_get_json(
    client: &AuthorizedOAuthHttpClient,
    url: &Url,
) -> McpResult<Option<(u16, Vec<u8>)>> {
    let request = oauth2::http::Request::builder()
        .method(oauth2::http::Method::GET)
        .uri(url.as_str())
        .header(oauth2::http::header::ACCEPT, "application/json")
        .body(Vec::new())
        .map_err(|_| McpError::Auth("Could not construct OAuth discovery request.".into()))?;
    let response = client
        .execute_request(request, true, Some(Duration::from_secs(30)))
        .await
        .map_err(|_| McpError::Auth("OAuth discovery request failed.".into()))?;
    let status = response.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    Ok(Some((status, response.into_body())))
}

async fn oauth_post_form(
    client: &AuthorizedOAuthHttpClient,
    url: &Url,
    form: &[(&str, &str)],
) -> McpResult<(u16, Vec<u8>)> {
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().copied())
        .finish();
    let request = oauth2::http::Request::builder()
        .method(oauth2::http::Method::POST)
        .uri(url.as_str())
        .header(oauth2::http::header::ACCEPT, "application/json")
        .header(
            oauth2::http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(encoded.into_bytes())
        .map_err(|_| McpError::Auth("Could not construct OAuth device request.".into()))?;
    let response = client
        .execute_request(request, false, Some(Duration::from_secs(30)))
        .await
        .map_err(|_| McpError::Auth("OAuth device HTTP request failed.".into()))?;
    Ok((response.status().as_u16(), response.into_body()))
}

async fn register_device_client(
    client: &AuthorizedOAuthHttpClient,
    registration_endpoint: &Url,
) -> McpResult<String> {
    let body = serde_json::to_vec(&serde_json::json!({
        "client_name": "Agena",
        "grant_types": [DEVICE_GRANT_TYPE, "refresh_token"],
        "token_endpoint_auth_method": "none",
    }))
    .map_err(|_| McpError::Auth("Could not serialize OAuth client registration.".into()))?;
    let request = oauth2::http::Request::builder()
        .method(oauth2::http::Method::POST)
        .uri(registration_endpoint.as_str())
        .header(oauth2::http::header::ACCEPT, "application/json")
        .header(oauth2::http::header::CONTENT_TYPE, "application/json")
        .body(body)
        .map_err(|_| McpError::Auth("Could not construct OAuth registration request.".into()))?;
    let response = client
        .execute_request(request, false, Some(Duration::from_secs(30)))
        .await
        .map_err(|_| McpError::Auth("OAuth client registration failed.".into()))?;
    if !(200..300).contains(&response.status().as_u16()) {
        return Err(McpError::Auth(
            "OAuth dynamic client registration for device flow was rejected.".into(),
        ));
    }
    let payload: DynamicClientRegistrationResponse = serde_json::from_slice(response.body())
        .map_err(|_| {
            McpError::Auth("OAuth client registration returned an invalid response.".into())
        })?;
    if payload.client_id.trim().is_empty() || payload.client_id.chars().any(char::is_control) {
        return Err(McpError::Auth(
            "OAuth client registration returned an invalid client ID.".into(),
        ));
    }
    Ok(payload.client_id)
}

fn origin_url(url: &Url) -> McpResult<Url> {
    let mut origin = url.clone();
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    Ok(origin)
}

async fn discover_device_metadata(
    client: &AuthorizedOAuthHttpClient,
    endpoint: &Url,
) -> McpResult<DeviceMetadata> {
    let mut auth_bases = Vec::new();
    let origin = origin_url(endpoint)?;
    let mut prm_candidates = Vec::new();
    let path = endpoint.path().trim_matches('/');
    if !path.is_empty()
        && let Ok(url) = origin.join(&format!("/.well-known/oauth-protected-resource/{path}"))
    {
        prm_candidates.push(url);
    }
    if let Ok(url) = origin.join("/.well-known/oauth-protected-resource") {
        prm_candidates.push(url);
    }
    for prm_url in prm_candidates {
        if let Some((status, body)) = oauth_get_json(client, &prm_url).await?
            && (200..300).contains(&status)
            && let Ok(metadata) = serde_json::from_slice::<ProtectedResourceMetadata>(&body)
        {
            for server in metadata.authorization_servers {
                if let Ok(parsed) = Url::parse(&server)
                    && validate_http_url(&parsed).is_ok()
                {
                    auth_bases.push(parsed);
                }
            }
            if !auth_bases.is_empty() {
                break;
            }
        }
    }
    if auth_bases.is_empty() {
        auth_bases.push(origin);
    }
    for base in auth_bases {
        let base_origin = origin_url(&base)?;
        let base_path = base.path().trim_matches('/');
        let mut metadata_urls = Vec::new();
        if !base_path.is_empty() {
            if let Ok(url) = base_origin.join(&format!(
                "/.well-known/oauth-authorization-server/{base_path}"
            )) {
                metadata_urls.push(url);
            }
            if let Ok(url) =
                base_origin.join(&format!("/.well-known/openid-configuration/{base_path}"))
            {
                metadata_urls.push(url);
            }
        }
        if let Ok(url) = base_origin.join("/.well-known/oauth-authorization-server") {
            metadata_urls.push(url);
        }
        if let Ok(url) = base_origin.join("/.well-known/openid-configuration") {
            metadata_urls.push(url);
        }
        for metadata_url in metadata_urls {
            let Some((status, body)) = oauth_get_json(client, &metadata_url).await? else {
                continue;
            };
            if !(200..300).contains(&status) {
                continue;
            }
            let Ok(meta) = serde_json::from_slice::<AuthorizationServerMetadata>(&body) else {
                continue;
            };
            let Some(device_raw) = meta.device_authorization_endpoint else {
                continue;
            };
            let Some(token_raw) = meta.token_endpoint else {
                continue;
            };
            let device_authorization_endpoint = Url::parse(&device_raw).map_err(|_| {
                McpError::Auth(
                    "OAuth authorization server returned an invalid device_authorization_endpoint."
                        .into(),
                )
            })?;
            validate_http_url(&device_authorization_endpoint)?;
            let token_endpoint = Url::parse(&token_raw).map_err(|_| {
                McpError::Auth(
                    "OAuth authorization server returned an invalid token_endpoint.".into(),
                )
            })?;
            validate_http_url(&token_endpoint)?;
            let registration_endpoint = match meta.registration_endpoint {
                Some(raw) => {
                    let parsed = Url::parse(&raw).map_err(|_| {
                        McpError::Auth(
                            "OAuth authorization server returned an invalid registration_endpoint."
                                .into(),
                        )
                    })?;
                    validate_http_url(&parsed)?;
                    Some(parsed)
                }
                None => None,
            };
            return Ok(DeviceMetadata {
                device_authorization_endpoint,
                token_endpoint,
                registration_endpoint,
                issuer: meta.issuer,
            });
        }
    }
    Err(McpError::Auth(
        "The OAuth authorization server does not advertise RFC 8628 device_authorization_endpoint."
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_secret_store::{SecretStore, SecretStoreError};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct MemorySecretStore {
        entries: std::sync::Mutex<HashMap<String, String>>,
    }

    impl SecretStore for MemorySecretStore {
        fn get_secret(&self, key: &str) -> Result<Option<String>, SecretStoreError> {
            Ok(self.entries.lock().unwrap().get(key).cloned())
        }

        fn set_secret(&self, key: &str, value: &str) -> Result<(), SecretStoreError> {
            self.entries
                .lock()
                .unwrap()
                .insert(key.to_owned(), value.to_owned());
            Ok(())
        }

        fn delete_secret(&self, key: &str) -> Result<(), SecretStoreError> {
            self.entries.lock().unwrap().remove(key);
            Ok(())
        }

        fn delete_secret_if_matches(
            &self,
            key: &str,
            expected: &str,
        ) -> Result<bool, SecretStoreError> {
            let mut entries = self.entries.lock().unwrap();
            if entries.get(key).map(String::as_str) == Some(expected) {
                entries.remove(key);
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }

    #[tokio::test]
    async fn rfc8628_device_flow_discovers_polls_and_persists_bound_credentials() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let poll_count = Arc::new(AtomicUsize::new(0));
        let server_polls = Arc::clone(&poll_count);
        let server_base = base.clone();
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let Ok(read) = stream.read(&mut chunk).await else {
                        break None;
                    };
                    if read == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                let Some(header_end) = header_end else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_length {
                    let Ok(read) = stream.read(&mut chunk).await else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                }
                let first_line = headers.lines().next().unwrap_or_default();
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let body = String::from_utf8_lossy(&buf[header_end..]);
                let (status, payload) = match (method, path) {
                    ("GET", "/.well-known/oauth-protected-resource/mcp") => (
                        "200 OK",
                        serde_json::json!({
                            "authorization_servers": [server_base]
                        })
                        .to_string(),
                    ),
                    ("GET", "/.well-known/oauth-authorization-server") => (
                        "200 OK",
                        serde_json::json!({
                            "issuer": server_base,
                            "device_authorization_endpoint": format!("{server_base}/oauth/device"),
                            "token_endpoint": format!("{server_base}/oauth/token")
                        })
                        .to_string(),
                    ),
                    ("POST", "/oauth/device") => {
                        assert!(body.contains("client_id=codex-cli"));
                        (
                            "200 OK",
                            serde_json::json!({
                                "device_code": "secret-device-code-999",
                                "user_code": "CDX-4242",
                                "verification_uri": format!("{server_base}/activate"),
                                "verification_uri_complete": format!("{server_base}/activate?user_code=CDX-4242"),
                                "expires_in": 300,
                                "interval": 2
                            })
                            .to_string(),
                        )
                    }
                    ("POST", "/oauth/token") => {
                        assert!(body.contains("device_code=secret-device-code-999"));
                        let attempt = server_polls.fetch_add(1, Ordering::SeqCst);
                        match attempt {
                            0 => (
                                "400 Bad Request",
                                serde_json::json!({"error": "authorization_pending"}).to_string(),
                            ),
                            1 => (
                                "400 Bad Request",
                                serde_json::json!({"error": "slow_down"}).to_string(),
                            ),
                            _ => (
                                "200 OK",
                                serde_json::json!({
                                    "access_token": "tok-super-secret-access",
                                    "token_type": "Bearer",
                                    "expires_in": 3600,
                                    "refresh_token": "tok-super-secret-refresh",
                                    "scope": "read write"
                                })
                                .to_string(),
                            ),
                        }
                    }
                    _ => ("404 Not Found", "{}".into()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let secret_store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
        let manager = McpOAuthSessionManager::with_secret_store(Arc::clone(&secret_store));
        let endpoint = Url::parse(&format!("{base}/mcp")).unwrap();
        let registration = McpOAuthRegistration {
            client_id: Some("codex-cli".into()),
            ..Default::default()
        };
        let scopes = vec!["read".into(), "write".into()];
        let start = manager
            .begin_device(
                "codex-mcp",
                endpoint.clone(),
                scopes.clone(),
                "conn:rev1".into(),
                registration.clone(),
            )
            .await
            .expect("device flow starts");
        assert_eq!(start.user_code, "CDX-4242");
        assert_eq!(start.verification_uri, format!("{base}/activate"));
        assert_eq!(start.interval_secs, 2);
        let serialized_start = serde_json::to_string(&start).unwrap();
        assert!(!serialized_start.contains("secret-device-code-999"));

        let first = manager
            .poll_device(&start.flow_id, "conn:rev1")
            .await
            .expect("pending poll");
        assert_eq!(first.status, McpOAuthDevicePollStatus::Pending);
        assert_eq!(first.interval_secs, Some(2));

        let second = manager
            .poll_device(&start.flow_id, "conn:rev1")
            .await
            .expect("slow_down poll");
        assert_eq!(second.status, McpOAuthDevicePollStatus::SlowDown);
        assert_eq!(second.interval_secs, Some(7));

        let third = manager
            .poll_device(&start.flow_id, "conn:rev1")
            .await
            .expect("authorized poll");
        assert_eq!(third.status, McpOAuthDevicePollStatus::Authorized);
        let serialized_poll = serde_json::to_string(&third).unwrap();
        assert!(!serialized_poll.contains("tok-super-secret"));

        let binding = oauth_credential_binding(&scopes, &registration);
        let store = FileOAuthCredentialStore::with_secret_store(
            credential_store_name("codex-mcp", &endpoint),
            secret_store,
        )
        .unwrap()
        .with_binding(binding);
        let health = store.health();
        assert_eq!(
            health.credential_state,
            crate::OAuthCredentialState::Configured
        );
        assert_eq!(health.refresh_available, Some(true));
        server.abort();
    }

    #[test]
    fn oauth_bindings_cover_scopes_and_registration_without_scope_order_sensitivity() {
        let scopes = vec!["read".into(), "write".into()];
        let base = oauth_credential_binding(&scopes, &McpOAuthRegistration::default());
        assert_eq!(
            base,
            oauth_credential_binding(
                &["write".into(), "read".into(), "read".into()],
                &McpOAuthRegistration::default()
            )
        );
        assert_ne!(
            base,
            oauth_credential_binding(&["read".into()], &McpOAuthRegistration::default())
        );
        for registration in [
            McpOAuthRegistration {
                client_id: Some("client".into()),
                ..Default::default()
            },
            McpOAuthRegistration {
                client_secret: Some("secret".into()),
                ..Default::default()
            },
            McpOAuthRegistration {
                client_metadata_url: Some("https://client.example/metadata.json".into()),
                ..Default::default()
            },
        ] {
            assert_ne!(base, oauth_credential_binding(&scopes, &registration));
        }
    }

    #[test]
    fn callbacks_match_the_registered_origin_and_path_without_echoing_codes() {
        let expected = Url::parse("http://localhost:4020/settings/mcp-connections").unwrap();
        let valid =
            Url::parse("http://localhost:4020/settings/mcp-connections?code=private&state=secret")
                .unwrap();
        assert!(same_redirect(&expected, &valid));
        for invalid in [
            "http://localhost:4021/settings/mcp-connections?code=private",
            "http://elsewhere/settings/mcp-connections?code=private",
            "http://localhost:4020/other?code=private",
            "http://user:private@localhost:4020/settings/mcp-connections",
            "http://localhost:4020/settings/mcp-connections#code=private",
        ] {
            assert!(!same_redirect(&expected, &Url::parse(invalid).unwrap()));
        }
    }

    #[tokio::test]
    async fn cancelled_or_unknown_flows_cannot_exchange_tokens() {
        let manager = McpOAuthSessionManager::default();
        assert!(!manager.cancel("unknown").await);
        let error = manager
            .complete("unknown", "https://callback/?code=private", "revision")
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("private"));
        manager.shutdown().await;
        let error = manager
            .begin(
                "example",
                Url::parse("https://example.test/mcp").unwrap(),
                Vec::new(),
                "https://callback.test/",
                "revision".into(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, McpError::Shutdown));
    }
}
