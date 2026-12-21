use std::sync::Arc;

use agena_plugin_contracts::SettingsNodeKind;
use agena_provider::{
    AdapterDialectPatch, AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse, GatewayDriverKind,
    OAuthTokenResponse, ProviderCapabilityFamilyConfig,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{
    ProviderAuthMethod,
    provider::{
        auth::oauth::shared::{
            OAuthClient, exchange_oauth_code, oauth_authorize_start, oauth_client,
            oauth_http_client, refresh_oauth_token,
        },
        utils::{append_provider_url_path, same_provider_origin},
    },
};
use async_trait::async_trait;
use serde_json::{Value, json};

use super::{
    BROWSER_FLOW, Values, auth_error, bearer, browser_code, browser_step, default_field,
    descriptor, env_value, field, fingerprint, flow, flow_text, oauth_summary, payload_text,
    required_text, secret_field, settings, should_refresh, start_form, summary, text, text_field,
    token_expiry, unsupported_flow,
};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_GITLAB_DUO;
const PAT: &str = "pat";
const DEFAULT_REDIRECT: &str = "http://localhost:18324/oauth/callback";
pub(crate) const DEFAULT_INSTANCE: &str = "https://gitlab.com";
pub(crate) const DEFAULT_GATEWAY: &str = "https://cloud.gitlab.com";

pub(super) struct GitlabAuth {
    descriptor: AuthMethodDescriptor,
    env: Arc<dyn ConfigEnvironment>,
}

impl GitlabAuth {
    pub(super) fn new(env: Arc<dyn ConfigEnvironment>) -> Self {
        fn record(
            name: &str,
            title: &str,
            kind: SettingsNodeKind,
        ) -> agena_plugin_contracts::SettingsNode {
            let mut value = field("value", "Value", kind);
            value.path = format!("/{name}/value");
            field(
                name,
                title,
                SettingsNodeKind::Record {
                    value: Box::new(value),
                },
            )
        }
        let mut descriptor = descriptor(
            AuthMethodId::builtin_gitlab_duo(),
            "GitLab Duo",
            "Authenticate to a GitLab instance using OAuth or a personal access token.",
            &[
                "openai_responses",
                "openai_chat_completions",
                "anthropic",
                "gitlab",
            ],
        );
        descriptor.config_schema = settings(
            "GitLab Duo settings",
            vec![
                default_field("instance_url", "GitLab instance URL", DEFAULT_INSTANCE),
                default_field("ai_gateway_url", "AI Gateway URL", DEFAULT_GATEWAY),
                text_field("env_var", "Personal access token environment variable"),
                record(
                    "ai_gateway_headers",
                    "AI Gateway headers",
                    SettingsNodeKind::Text,
                ),
                record(
                    "feature_flags",
                    "GitLab feature flags",
                    SettingsNodeKind::Boolean,
                ),
            ],
        );
        descriptor.login_flows = vec![
            flow(
                PAT,
                "Personal Access Token",
                AuthFlowKind::Form,
                Some(settings(
                    "Personal Access Token",
                    vec![secret_field("token", "Token", true)],
                )),
            ),
            flow(
                BROWSER_FLOW,
                "GitLab OAuth",
                AuthFlowKind::OAuthBrowser,
                Some(settings(
                    "GitLab OAuth",
                    vec![text_field("instance_url", "GitLab instance URL")],
                )),
            ),
        ];
        descriptor.allowed_auth_origins = vec![DEFAULT_INSTANCE.into()];
        descriptor.allowed_endpoint_hosts = vec!["gitlab.com".into()];
        descriptor.supports_refresh = true;
        descriptor.dialect = Some(AdapterDialectPatch {
            gateway_driver: Some(GatewayDriverKind::GitlabDuo),
            capability_family: Some(ProviderCapabilityFamilyConfig::Gitlab),
            ..Default::default()
        });
        Self { descriptor, env }
    }

    fn oauth(
        &self,
        instance: &url::Url,
        redirect: &str,
        use_secret: bool,
    ) -> Result<OAuthClient, ProviderError> {
        let client_id = env_value(self.env.as_ref(), "GITLAB_CLIENT_ID")
            .ok_or_else(|| ProviderError::Config("GITLAB_CLIENT_ID is not set".into()))?;
        let client_secret = use_secret
            .then(|| env_value(self.env.as_ref(), "GITLAB_CLIENT_SECRET"))
            .flatten();
        oauth_client(
            "gitlab",
            client_id,
            client_secret,
            append_provider_url_path(instance.as_str(), "oauth/authorize")?,
            append_provider_url_path(instance.as_str(), "oauth/token")?,
            Some(redirect),
        )
    }

    fn pat(&self, values: &Values) -> Result<AuthFlowStep, ProviderError> {
        if let Some(prompt) = start_form(&self.descriptor, PAT, values)? {
            return Ok(prompt);
        }
        let token = required_text(values, "token")?;
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({"kind": "pat", "token": token}),
            summary: summary("GitLab Personal Access Token"),
            principal_fingerprint: fingerprint(ID, token),
        })
    }
}

pub(crate) fn instance_url(raw: &str) -> Result<url::Url, ProviderError> {
    let invalid = || ProviderError::Config("invalid GitLab instance URL".into());
    let mut url = url::Url::parse(raw.trim()).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    url.path_segments_mut()
        .map_err(|_| invalid())?
        .pop_if_empty();
    Ok(url)
}

pub(crate) fn oauth_instance(payload: &Value) -> Result<Option<url::Url>, ProviderError> {
    if payload_text(Some(payload), "kind") != Some("oauth") && payload.get("access_token").is_none()
    {
        return Ok(None);
    }
    let issuer = payload_text(Some(payload), "enterprise_url")
        .ok_or_else(|| auth_error(ID, "GitLab OAuth credential has no issuing instance"))?;
    instance_url(issuer).map(Some)
}

fn oauth_fingerprint(token: &OAuthTokenResponse, instance: &url::Url) -> String {
    let subject = token
        .user
        .as_ref()
        .map(|user| user.id.as_str())
        .or(token.account_id.as_deref())
        .unwrap_or(&token.access);
    fingerprint(ID, &format!("{instance}\0{subject}"))
}

fn oauth_fields(
    token: &OAuthTokenResponse,
    instance: &url::Url,
) -> (Value, agena_provider::CredentialSummary) {
    let mut summary = oauth_summary("GitLab OAuth", token);
    summary.enterprise_host = instance.host_str().map(str::to_owned);
    let payload = json!({
        "kind": "oauth",
        "enterprise_url": instance.as_str().trim_end_matches('/'),
        "access_token": token.access,
        "refresh_token": token.refresh,
        "expires_at_ms": token.expires_at_ms,
        "user": token.user,
        "account_id": token.account_id,
    });
    (payload, summary)
}

#[async_trait]
impl ProviderAuthMethod for GitlabAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    fn static_principal_fingerprint(&self, config: &Values) -> Option<String> {
        text(config, "env_var")
            .and_then(|name| env_value(self.env.as_ref(), name))
            .map(|token| fingerprint(ID, &token))
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            PAT => self.pat(&req.form_values),
            BROWSER_FLOW => {
                let instance = instance_url(
                    text(&req.form_values, "instance_url")
                        .or_else(|| text(&req.config, "instance_url"))
                        .unwrap_or(DEFAULT_INSTANCE),
                )?;
                if let Some(configured) = text(&req.config, "instance_url")
                    && !same_provider_origin(&instance, &instance_url(configured)?)
                {
                    return Err(ProviderError::Config(
                        "GitLab OAuth flow instance differs from the configured origin".into(),
                    ));
                }
                let redirect = req.redirect_uri.as_deref().unwrap_or(DEFAULT_REDIRECT);
                let client = self.oauth(&instance, redirect, false)?;
                let start = oauth_authorize_start(&client, &["read_user", "ai_features"], &[]);
                Ok(browser_step(
                    start,
                    redirect,
                    json!({"enterprise_url": instance.as_str()}),
                ))
            }
            _ => Err(unsupported_flow()),
        }
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            PAT => self.pat(&req.form_values),
            BROWSER_FLOW => {
                let instance = instance_url(flow_text(&req.flow_state, "enterprise_url")?)?;
                let client =
                    self.oauth(&instance, flow_text(&req.flow_state, "redirect_uri")?, true)?;
                let token = exchange_oauth_code(
                    client,
                    &browser_code(&req)?,
                    flow_text(&req.flow_state, "pkce_verifier")?,
                    oauth_http_client()?,
                    "GitLab OAuth token exchange failed",
                    |_| None,
                )
                .await?;
                let (credential_payload, summary) = oauth_fields(&token, &instance);
                Ok(AuthFlowStep::Completed {
                    credential_payload,
                    summary,
                    principal_fingerprint: oauth_fingerprint(&token, &instance),
                })
            }
            _ => Err(unsupported_flow()),
        }
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let payload = req.credential_payload.as_ref();
        let oauth = payload.map(oauth_instance).transpose()?.flatten();
        let Some(instance) = oauth else {
            let token = payload_text(payload, "token")
                .map(str::to_owned)
                .or_else(|| {
                    text(&req.config, "env_var").and_then(|name| env_value(self.env.as_ref(), name))
                })
                .ok_or_else(|| auth_error(ID, "GitLab personal access token is unavailable"))?;
            return Ok(bearer(&token, fingerprint(ID, &token)));
        };
        if let Some(configured) = text(&req.config, "instance_url")
            && !same_provider_origin(&instance, &instance_url(configured)?)
        {
            return Err(auth_error(
                ID,
                "GitLab OAuth credential was issued by a different origin",
            ));
        }
        let payload = payload.expect("OAuth instance comes from the credential payload");
        let access = payload_text(Some(payload), "access_token")
            .ok_or_else(|| auth_error(ID, "GitLab OAuth access token is unavailable"))?;
        let mut token = OAuthTokenResponse {
            access: access.into(),
            refresh: payload_text(Some(payload), "refresh_token")
                .unwrap_or_default()
                .into(),
            expires_at_ms: payload
                .get("expires_at_ms")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            account_id: payload_text(Some(payload), "account_id").map(str::to_owned),
            user: payload
                .get("user")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            id_token: None,
            chatgpt_account_is_fedramp: false,
        };
        let refresh = should_refresh(req.force_refresh, token.expires_at_ms);
        if refresh {
            let client = self.oauth(&instance, DEFAULT_REDIRECT, true)?;
            let next = refresh_oauth_token(
                client,
                &token.refresh,
                oauth_http_client()?,
                "GitLab OAuth token refresh failed",
                |_| None,
            )
            .await?;
            token = OAuthTokenResponse {
                user: next.user.or(token.user),
                account_id: next.account_id.or(token.account_id),
                ..next
            };
        }
        let mut response = bearer(&token.access, oauth_fingerprint(&token, &instance));
        response.expires_at_ms = token_expiry(token.expires_at_ms);
        if refresh {
            let (payload, summary) = oauth_fields(&token, &instance);
            response.updated_credential_payload = Some(payload);
            response.updated_summary = Some(summary);
        }
        Ok(response)
    }
}
