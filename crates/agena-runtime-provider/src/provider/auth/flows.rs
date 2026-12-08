use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    fmt,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use agena_provider::{
    AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep, AuthMethodId, CredentialId,
    PublicAuthFlowStep,
};
use oauth2::CsrfToken;
use serde::Serialize;
use serde_json::Value;
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout_at},
};

use super::{
    AuthMethodRegistry, CredentialVault, DEFAULT_STAGED_CREDENTIAL_TTL_MS,
    StoredCredentialMetadata, registry::validate_method_config,
};
use crate::ProviderError;

const PENDING_FLOW_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_PENDING_FLOWS: usize = 256;

/// Errors returned by `AuthFlowEngine` when starting or continuing a login flow.
#[derive(Debug, thiserror::Error)]
pub enum AuthFlowError {
    /// The requested flow or existing credential was not found, expired, or cancelled.
    #[error("{0}")]
    NotFound(String),
    /// Invalid method ID, flow ID, config schema, or owner mismatch.
    #[error("{0}")]
    InvalidInput(String),
    /// The concurrent pending login flow limit has been reached.
    #[error("{0}")]
    TooManyFlows(String),
    /// Underlying provider or vault error.
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

impl AuthFlowError {
    fn from_input_error(error: ProviderError) -> Self {
        match error {
            ProviderError::Config(message) => Self::InvalidInput(message),
            error => Self::Provider(error),
        }
    }
}

/// Input parameters for starting a provider authentication login flow.
#[derive(Clone)]
pub struct AuthFlowStartInput {
    /// Registered authentication method identifier.
    pub method_id: AuthMethodId,
    /// ID of the login flow declared on the method descriptor.
    pub flow_id: String,
    /// Non-secret authentication method configuration values.
    pub config: BTreeMap<String, Value>,
    /// Initial form field values supplied by the caller.
    pub form_values: BTreeMap<String, Value>,
    /// OAuth redirect URI allocated by the host, if applicable.
    pub redirect_uri: Option<String>,
    /// Selected by the host when restarting authentication for a credential.
    pub existing_credential_id: Option<CredentialId>,
    /// Whether a completed credential should be stored as staged (with TTL) instead of active.
    pub staged: bool,
}

impl fmt::Debug for AuthFlowStartInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthFlowStartInput")
            .field("method_id", &self.method_id)
            .field("flow_id", &self.flow_id)
            .field("staged", &self.staged)
            .finish_non_exhaustive()
    }
}

/// Input parameters for advancing an in-progress provider authentication login flow.
#[derive(Clone, Default)]
pub struct AuthFlowContinueInput {
    /// Form field values submitted for the current step.
    pub form_values: BTreeMap<String, Value>,
    /// Full OAuth callback URL received by the host, if applicable.
    pub callback_url: Option<String>,
    /// Authorization code extracted from an OAuth callback, if applicable.
    pub code: Option<String>,
    /// OAuth state token extracted from a callback, if applicable.
    pub state: Option<String>,
    /// Whether this call is a polling tick (for example, device-code flow polling).
    pub poll: bool,
}

impl fmt::Debug for AuthFlowContinueInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthFlowContinueInput")
            .field("poll", &self.poll)
            .finish_non_exhaustive()
    }
}

/// Public result returned after starting or continuing a provider authentication flow.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthFlowExecutionResult {
    /// Opaque ID of this execution, used to continue or cancel it.
    pub flow_id: String,
    /// Authentication method identifier associated with this flow.
    pub method_id: AuthMethodId,
    /// Public, redacted step representation safe to return to UI/API clients.
    pub step: PublicAuthFlowStep,
    /// Stored credential metadata when the flow has completed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<StoredCredentialMetadata>,
}

struct FlowContext {
    method_id: AuthMethodId,
    owner_plugin: Option<String>,
    login_flow_id: String,
    config: BTreeMap<String, Value>,
    staged: bool,
    expires_at: Instant,
}

struct PendingAuthFlow {
    context: FlowContext,
    state: AsyncMutex<Value>,
    _slot: OwnedSemaphorePermit,
}

/// Owns private, short-lived state for each provider login in progress.
pub struct AuthFlowEngine {
    pending: Mutex<HashMap<String, Arc<PendingAuthFlow>>>,
    slots: Arc<Semaphore>,
}

impl Default for AuthFlowEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthFlowEngine {
    /// Creates a new `AuthFlowEngine` with bounded concurrent flow slots.
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            slots: Arc::new(Semaphore::new(MAX_PENDING_FLOWS)),
        }
    }

    /// Validates inputs, starts a login flow, and stores any private flow state until completion.
    pub async fn start_flow(
        &self,
        registry: &AuthMethodRegistry,
        vault: &CredentialVault,
        req: AuthFlowStartInput,
    ) -> Result<AuthFlowExecutionResult, AuthFlowError> {
        let method = registry
            .require(&req.method_id)
            .map_err(AuthFlowError::from_input_error)?;
        let descriptor = method.descriptor();
        if !descriptor
            .login_flows
            .iter()
            .any(|flow| flow.id == req.flow_id)
        {
            return Err(AuthFlowError::InvalidInput(format!(
                "auth method {} does not declare login flow {}",
                descriptor.id, req.flow_id
            )));
        }
        validate_method_config(descriptor, &req.config).map_err(AuthFlowError::from_input_error)?;

        drop(self.current_flows());
        let slot = self.slots.clone().try_acquire_owned().map_err(|_| {
            AuthFlowError::TooManyFlows("too many pending provider auth flows".into())
        })?;
        let context = FlowContext {
            method_id: req.method_id,
            owner_plugin: descriptor.owner_plugin.clone(),
            login_flow_id: req.flow_id,
            config: req.config,
            staged: req.staged,
            expires_at: Instant::now() + PENDING_FLOW_TTL,
        };
        let existing_credential_payload = if let Some(id) = req.existing_credential_id {
            let lookup_id = id.clone();
            let method_id = context.method_id.clone();
            let owner = context.owner_plugin.clone();
            let credential = vault
                .run(move |vault| vault.get_for_owner(&lookup_id, &method_id, owner.as_deref()))
                .await
                .map_err(AuthFlowError::from_input_error)?
                .ok_or_else(|| {
                    AuthFlowError::NotFound(format!("credential {id} is missing or expired"))
                })?;
            Some(credential.payload)
        } else {
            None
        };
        let step = timeout_at(
            context.expires_at,
            method.flow_start(AuthFlowStartRequest {
                method_id: context.method_id.clone(),
                flow_id: context.login_flow_id.clone(),
                config: context.config.clone(),
                form_values: req.form_values,
                redirect_uri: req.redirect_uri,
                existing_credential_payload,
            }),
        )
        .await
        .map_err(|_| missing_flow())?;

        if context.expires_at <= Instant::now() {
            return Err(missing_flow());
        }
        let mut step = step.map_err(AuthFlowError::from_input_error)?;
        let flow_id = format!("flow_{}", CsrfToken::new_random().secret());
        if let Some(state) = take_flow_state(&mut step) {
            let result = project_step(&flow_id, &context, step, vault).await?;
            match self.current_flows().entry(flow_id) {
                Entry::Vacant(entry) => {
                    entry.insert(Arc::new(PendingAuthFlow {
                        context,
                        state: AsyncMutex::new(state),
                        _slot: slot,
                    }));
                }
                Entry::Occupied(_) => {
                    return Err(
                        ProviderError::Internal("duplicate provider auth flow ID".into()).into(),
                    );
                }
            }
            Ok(result)
        } else {
            project_step(&flow_id, &context, step, vault).await
        }
    }

    /// Advances a pending login flow identified by `flow_id` and persists credentials upon completion.
    pub async fn continue_flow(
        &self,
        registry: &AuthMethodRegistry,
        vault: &CredentialVault,
        flow_id: &str,
        req: AuthFlowContinueInput,
    ) -> Result<AuthFlowExecutionResult, AuthFlowError> {
        let flow = self
            .current_flows()
            .get(flow_id)
            .cloned()
            .ok_or_else(missing_flow)?;
        let mut state = flow.state.lock().await;
        if !self.current_flows().contains_key(flow_id) {
            return Err(missing_flow());
        }
        let context = &flow.context;
        let method = registry
            .require(&context.method_id)
            .map_err(AuthFlowError::from_input_error)?;
        if method.descriptor().owner_plugin != context.owner_plugin {
            return Err(AuthFlowError::InvalidInput(
                "provider auth flow owner has changed".into(),
            ));
        }

        let step = timeout_at(
            context.expires_at,
            method.flow_continue(AuthFlowContinueRequest {
                method_id: context.method_id.clone(),
                flow_id: context.login_flow_id.clone(),
                flow_state: state.clone(),
                config: context.config.clone(),
                form_values: req.form_values,
                callback_url: req.callback_url,
                code: req.code,
                state: req.state,
                poll: req.poll,
            }),
        )
        .await
        .map_err(|_| missing_flow())?;

        // Check cancellation and expiry again after the RPC. A terminal step
        // claims the entry before persisting so completion and cancellation
        // cannot both succeed.
        let step = {
            let mut pending = self.current_flows();
            let Entry::Occupied(entry) = pending.entry(flow_id.to_owned()) else {
                return Err(missing_flow());
            };
            let mut step = step.map_err(AuthFlowError::from_input_error)?;
            if let Some(next_state) = take_flow_state(&mut step) {
                *state = next_state;
            } else if !matches!(
                step,
                AuthFlowStep::Failed {
                    retryable: true,
                    ..
                }
            ) {
                entry.remove();
                *state = Value::Null;
            }
            step
        };
        project_step(flow_id, context, step, vault).await
    }

    /// Cancels and removes a pending login flow, returning `true` if it was present.
    pub async fn cancel_flow(&self, flow_id: &str) -> bool {
        self.current_flows().remove(flow_id).is_some()
    }

    fn current_flows(&self) -> MutexGuard<'_, HashMap<String, Arc<PendingAuthFlow>>> {
        let now = Instant::now();
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pending.retain(|_, flow| flow.context.expires_at > now);
        pending
    }
}

fn take_flow_state(step: &mut AuthFlowStep) -> Option<Value> {
    match step {
        AuthFlowStep::PromptForm { flow_state, .. }
        | AuthFlowStep::OpenBrowser { flow_state, .. }
        | AuthFlowStep::ShowDeviceCode { flow_state, .. }
        | AuthFlowStep::Pending { flow_state, .. } => Some(std::mem::take(flow_state)),
        AuthFlowStep::Completed { .. } | AuthFlowStep::Failed { .. } => None,
    }
}

async fn project_step(
    flow_id: &str,
    context: &FlowContext,
    step: AuthFlowStep,
    vault: &CredentialVault,
) -> Result<AuthFlowExecutionResult, AuthFlowError> {
    let (step, credential) = match step {
        AuthFlowStep::Completed {
            credential_payload,
            summary,
            principal_fingerprint,
        } => {
            let method_id = context.method_id.clone();
            let owner = context.owner_plugin.clone();
            let staged = context.staged;
            let credential = vault
                .run(move |vault| {
                    if staged {
                        vault.create_staged(
                            method_id,
                            owner,
                            summary,
                            principal_fingerprint,
                            credential_payload,
                            DEFAULT_STAGED_CREDENTIAL_TTL_MS,
                        )
                    } else {
                        vault.create_active(
                            method_id,
                            owner,
                            summary,
                            principal_fingerprint,
                            credential_payload,
                        )
                    }
                })
                .await?
                .metadata();
            (
                PublicAuthFlowStep::Completed {
                    credential_id: credential.id.clone(),
                    summary: credential.summary.clone(),
                },
                Some(credential),
            )
        }
        step => (
            step.into_public(None)
                .expect("non-completed auth step has a public projection"),
            None,
        ),
    };
    Ok(AuthFlowExecutionResult {
        flow_id: flow_id.to_owned(),
        method_id: context.method_id.clone(),
        step,
        credential,
    })
}

fn missing_flow() -> AuthFlowError {
    AuthFlowError::NotFound("provider auth flow is missing, expired, or cancelled".into())
}
