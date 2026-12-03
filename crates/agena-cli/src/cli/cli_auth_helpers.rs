use std::{collections::BTreeMap, time::Duration};

use agena_api::resource::{
    AuthFlowDescriptor, AuthFlowKind, AuthMethodDescriptor, AuthMethodId, CredentialId,
    CredentialSummary, ProviderAuthCredentialResource, ProviderAuthFlowContinueRequest,
    ProviderAuthFlowStartRequest, ProviderSummaryResource, PublicAuthFlowStep,
};
use agena_client::AgenaClient;
use serde::Serialize;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use super::{AppError, LoginArgs, cli_server::client_error};

mod form;
mod oauth_callback;

use form::LoginInputs;
use oauth_callback::{BrowserStep, browser_redirect_uri};

pub(super) fn review_prompt(base: &str) -> String {
    format!(
        "Review the current workspace changes against `{base}`. Focus on correctness, regressions, security issues, and missing tests. Report findings first, then concise remediation guidance."
    )
}

pub(super) fn parse_auth_config(input: &str) -> Result<(String, String), String> {
    let (key, value) = input
        .split_once('=')
        .filter(|(key, _)| !key.trim().is_empty())
        .ok_or_else(|| "expected KEY=VALUE with a non-empty key".to_owned())?;
    Ok((key.trim().to_owned(), value.to_owned()))
}

fn auth_target(target: &str) -> &str {
    target.trim().trim_end_matches('/')
}

fn alias_method(target: &str) -> AuthMethodId {
    match target {
        "openai" | "codex" => AuthMethodId::builtin_openai_chatgpt(),
        "github-copilot" | "copilot" => AuthMethodId::builtin_github_copilot(),
        "gitlab" => AuthMethodId::builtin_gitlab_duo(),
        "bedrock" => AuthMethodId::builtin_aws_sigv4(),
        "cline" => AuthMethodId::builtin_cline(),
        _ => AuthMethodId::core_api_key(),
    }
}

fn select_login_method<'a>(
    args: &LoginArgs,
    methods: &'a [AuthMethodDescriptor],
    providers: &[ProviderSummaryResource],
) -> Result<(&'a AuthMethodDescriptor, Option<String>), AppError> {
    let target = auth_target(&args.provider_or_method);
    if target.is_empty() {
        return Err(AppError::Config(
            "a provider or authentication method ID is required".to_owned(),
        ));
    }

    let provider = providers
        .iter()
        .find(|provider| provider.provider_id == target);
    let named_method = methods.iter().find(|method| method.id.as_ref() == target);
    let target_provider_id =
        (provider.is_some() || named_method.is_none()).then(|| target.to_owned());
    let method_id = args
        .method
        .clone()
        .or_else(|| provider.and_then(|provider| provider.auth_method.clone()))
        .or_else(|| named_method.map(|method| method.id.clone()))
        .unwrap_or_else(|| alias_method(target));
    let method = methods
        .iter()
        .find(|method| method.id == method_id)
        .ok_or_else(|| {
            AppError::Config(format!(
                "authentication method {method_id} is unavailable. See `agena auth methods`."
            ))
        })?;
    Ok((method, target_provider_id))
}

pub(super) fn auth_flow_kind(kind: AuthFlowKind) -> &'static str {
    match kind {
        AuthFlowKind::Form => "form",
        AuthFlowKind::OAuthBrowser => "oauth_browser",
        AuthFlowKind::OAuthDevice => "oauth_device",
        AuthFlowKind::ExternalProbe => "external_probe",
    }
}

fn select_login_flow<'a>(
    args: &LoginArgs,
    method: &'a AuthMethodDescriptor,
) -> Result<&'a AuthFlowDescriptor, AppError> {
    if let Some(id) = args.flow.as_deref() {
        let flow = method
            .login_flows
            .iter()
            .find(|flow| flow.id == id)
            .ok_or_else(|| AppError::Config(format!("{} has no login flow {id}", method.id)))?;
        if args.api_key.is_some() && flow.kind != AuthFlowKind::Form {
            return Err(AppError::Config(
                "--api-key requires a form login flow".to_owned(),
            ));
        }
        return Ok(flow);
    }

    let kind = if args.browser {
        Some(AuthFlowKind::OAuthBrowser)
    } else if args.device {
        Some(AuthFlowKind::OAuthDevice)
    } else if args.api_key.is_some() {
        Some(AuthFlowKind::Form)
    } else {
        None
    };
    method
        .login_flows
        .iter()
        .find(|flow| kind.is_none_or(|kind| flow.kind == kind))
        .ok_or_else(|| {
            let kind = kind.map_or("advertised", auth_flow_kind);
            AppError::Config(format!(
                "{} has no {kind} login flow. See `agena auth methods`.",
                method.id,
            ))
        })
}

pub(super) fn resolve_auth_credentials<'a>(
    credentials: &'a [ProviderAuthCredentialResource],
    target: &str,
) -> Result<Vec<&'a ProviderAuthCredentialResource>, AppError> {
    let target = auth_target(target);
    if let Some(credential) = credentials
        .iter()
        .find(|credential| credential.credential_id.as_ref() == target)
    {
        return Ok(vec![credential]);
    }
    let matches: Vec<_> = credentials
        .iter()
        .filter(|credential| credential.bound_providers.iter().any(|id| id == target))
        .collect();
    if matches.is_empty() {
        return Err(AppError::Config(format!(
            "no stored credential matches {target:?}"
        )));
    }
    Ok(matches)
}

#[derive(Serialize)]
pub(super) struct LoginOutput {
    pub(super) credential_id: CredentialId,
    pub(super) summary: CredentialSummary,
}

const EMPTY_CONTINUATION: ProviderAuthFlowContinueRequest = ProviderAuthFlowContinueRequest {
    form_values: BTreeMap::new(),
    callback_url: None,
    code: None,
    state: None,
    poll: false,
};

pub(super) async fn run_provider_login(
    client: &AgenaClient,
    args: &LoginArgs,
) -> Result<LoginOutput, AppError> {
    let (methods, providers) = tokio::try_join!(
        async {
            client.list_provider_auth_methods().await.map_err(|error| {
                client_error("failed to list provider authentication methods", error)
            })
        },
        super::cli_server::server_providers(client),
    )?;
    let (method, target_provider_id) = select_login_method(args, &methods.methods, &providers)?;
    let flow = select_login_flow(args, method)?;
    let inputs = LoginInputs::new(args);
    let mut active_flow = None;
    let result = tokio::select! {
        result = async {
            let request = build_start_request(args, &inputs, method, flow, target_provider_id).await?;
            run_auth_flow(client, args, &inputs, request, &mut active_flow).await
        } => result,
        signal = tokio::signal::ctrl_c() => signal
            .map_err(AppError::from)
            .and(Err(AppError::Provider("login cancelled".to_owned()))),
    };
    if result.is_err()
        && let Some(flow_id) = active_flow
    {
        let _ = timeout(
            Duration::from_secs(5),
            client.cancel_provider_auth_flow(&flow_id),
        )
        .await;
    }
    result
}

async fn build_start_request(
    args: &LoginArgs,
    inputs: &LoginInputs<'_>,
    method: &AuthMethodDescriptor,
    flow: &AuthFlowDescriptor,
    target_provider_id: Option<String>,
) -> Result<ProviderAuthFlowStartRequest, AppError> {
    Ok(ProviderAuthFlowStartRequest {
        method_id: method.id.clone(),
        flow_id: flow.id.clone(),
        config: inputs.config(&method.config_schema)?,
        form_values: inputs.start_form(flow.input_schema.as_ref()).await?,
        // Callback mode is first advertised by OpenBrowser. Offer a loopback URI
        // at start so a method can include it in its authorization request.
        redirect_uri: (flow.kind == AuthFlowKind::OAuthBrowser)
            .then(|| browser_redirect_uri(args.port)),
        target_provider_id,
        staged: false,
    })
}

async fn run_auth_flow(
    client: &AgenaClient,
    args: &LoginArgs,
    inputs: &LoginInputs<'_>,
    request: ProviderAuthFlowStartRequest,
    active_flow: &mut Option<String>,
) -> Result<LoginOutput, AppError> {
    let mut response = client
        .start_provider_auth_flow(&request)
        .await
        .map_err(|error| client_error("failed to start provider authentication", error))?;
    let mut progress = FlowProgress::new(args);

    loop {
        let flow_id = active_flow.insert(response.flow_id);
        let continuation = match response.step {
            PublicAuthFlowStep::Completed {
                credential_id,
                summary,
            } => {
                *active_flow = None;
                return Ok(LoginOutput {
                    credential_id,
                    summary,
                });
            }
            PublicAuthFlowStep::Failed { message, retryable } => {
                if !retryable {
                    *active_flow = None;
                }
                return Err(AppError::Provider(message));
            }
            step => progress.next_request(step, inputs).await?,
        };
        let operation = client.continue_provider_auth_flow(flow_id, &continuation);
        response = match progress.deadline {
            Some(deadline) => timeout_at(deadline, operation)
                .await
                .map_err(|_| login_timeout())?,
            None => operation.await,
        }
        .map_err(|error| client_error("failed to continue provider authentication", error))?;
    }
}

struct FlowProgress {
    timeout_secs: u64,
    port: u16,
    deadline: Option<Instant>,
    poll_interval: u64,
    device_code_shown: bool,
    pending_message: Option<String>,
}

impl FlowProgress {
    fn new(args: &LoginArgs) -> Self {
        Self {
            timeout_secs: args.timeout_secs,
            port: args.port,
            deadline: None,
            poll_interval: 1,
            device_code_shown: false,
            pending_message: None,
        }
    }

    async fn next_request(
        &mut self,
        step: PublicAuthFlowStep,
        inputs: &LoginInputs<'_>,
    ) -> Result<ProviderAuthFlowContinueRequest, AppError> {
        match step {
            PublicAuthFlowStep::PromptForm {
                title,
                description,
                schema,
            } => {
                eprintln!("{title}");
                if let Some(description) = description {
                    eprintln!("{description}");
                }
                Ok(ProviderAuthFlowContinueRequest {
                    form_values: inputs.prompt_form(&schema).await?,
                    ..EMPTY_CONTINUATION
                })
            }
            PublicAuthFlowStep::OpenBrowser {
                authorize_url,
                state,
                callback_mode,
                callback_port_hint,
                instructions,
            } => {
                let deadline = self.set_deadline(self.timeout_secs)?;
                timeout_at(
                    deadline,
                    BrowserStep {
                        authorize_url: &authorize_url,
                        state: &state,
                        callback_mode,
                        callback_port_hint,
                        instructions: instructions.as_deref(),
                    }
                    .continuation(self.port),
                )
                .await
                .map_err(|_| login_timeout())?
            }
            PublicAuthFlowStep::ShowDeviceCode {
                verification_uri,
                verification_uri_complete,
                user_code,
                interval_secs,
                expires_in_secs,
            } => {
                if !self.device_code_shown {
                    eprintln!(
                        "Open {} to continue.",
                        verification_uri_complete
                            .as_deref()
                            .unwrap_or(&verification_uri)
                    );
                    eprintln!("Enter code {user_code}.");
                    self.device_code_shown = true;
                }
                self.set_deadline(self.timeout_secs.min(expires_in_secs))?;
                self.poll(Some(interval_secs)).await
            }
            PublicAuthFlowStep::Pending {
                interval_secs,
                message,
            } => {
                if message != self.pending_message
                    && let Some(message) = &message
                {
                    eprintln!("{message}");
                }
                self.pending_message = message;
                self.poll(interval_secs).await
            }
            PublicAuthFlowStep::Completed { .. } | PublicAuthFlowStep::Failed { .. } => {
                unreachable!("terminal auth flow steps are handled by the runner")
            }
        }
    }

    fn set_deadline(&mut self, seconds: u64) -> Result<Instant, AppError> {
        let candidate = Instant::now()
            .checked_add(Duration::from_secs(seconds))
            .ok_or_else(|| AppError::Config("login timeout is too large".to_owned()))?;
        let deadline = self
            .deadline
            .map_or(candidate, |deadline| deadline.min(candidate));
        self.deadline = Some(deadline);
        Ok(deadline)
    }

    async fn poll(
        &mut self,
        interval: Option<u64>,
    ) -> Result<ProviderAuthFlowContinueRequest, AppError> {
        let deadline = self.set_deadline(self.timeout_secs)?;
        if let Some(interval) = interval {
            self.poll_interval = interval.max(1);
        }
        let now = Instant::now();
        let delay =
            Duration::from_secs(self.poll_interval).min(deadline.saturating_duration_since(now));
        sleep_until(now + delay).await;
        if Instant::now() >= deadline {
            return Err(login_timeout());
        }
        Ok(ProviderAuthFlowContinueRequest {
            poll: true,
            ..EMPTY_CONTINUATION
        })
    }
}

fn login_timeout() -> AppError {
    AppError::Provider("login timed out".to_owned())
}

#[cfg(test)]
mod tests;
