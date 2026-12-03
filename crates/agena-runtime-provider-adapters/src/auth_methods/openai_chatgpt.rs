use agena_provider::{
    AdapterDialectPatch, AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse,
    DialectRequestRules, ModelListFormat, OAuthTokenResponse, OpenAiResponsesBackendConfig,
    ProviderCapabilityFamilyConfig,
};
use agena_runtime_provider::{
    ProviderAuthMethod,
    provider::auth::oauth::openai::{
        OpenAiRefreshTokenRequirement, exchange_openai_oauth_code,
        poll_openai_headless_device_code, refresh_openai_token, start_openai_browser_oauth,
        start_openai_headless_device_code,
    },
};
use async_trait::async_trait;
use serde_json::{Value, json};

use super::{
    BROWSER_FLOW, DEVICE_FLOW, auth_error, bearer, browser_code, browser_step, descriptor,
    device_step, fingerprint, flow, flow_text, oauth_summary, pending_device, should_refresh,
    token_expiry, unsupported_flow,
};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_OPENAI_CHATGPT;
const CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
const DEFAULT_REDIRECT: &str = "http://localhost:1455/auth/callback";

pub(super) struct ChatGptAuth(AuthMethodDescriptor);

impl ChatGptAuth {
    pub(super) fn new() -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_openai_chatgpt(),
            "OpenAI ChatGPT",
            "Sign in to access the ChatGPT Codex Responses backend.",
            &["openai_responses"],
        );
        descriptor.requires_credential = true;
        descriptor.supports_refresh = true;
        descriptor.login_flows = vec![
            flow(
                BROWSER_FLOW,
                "Sign in with ChatGPT",
                AuthFlowKind::OAuthBrowser,
                None,
            ),
            flow(
                DEVICE_FLOW,
                "ChatGPT Device Code",
                AuthFlowKind::OAuthDevice,
                None,
            ),
        ];
        descriptor.allowed_auth_origins = vec!["https://auth.openai.com".into()];
        descriptor.allowed_endpoint_hosts = vec!["chatgpt.com".into()];
        descriptor.dialect = Some(AdapterDialectPatch {
            default_base_url: Some(CODEX_BASE_URL.into()),
            lock_base_url: Some(true),
            openai_responses_backend: Some(OpenAiResponsesBackendConfig::ChatgptCodex),
            capability_family: Some(ProviderCapabilityFamilyConfig::OpenAi),
            request_rules: DialectRequestRules {
                force_stream: Some(true),
                require_instructions: Some(true),
                supports_compact: Some(false),
                model_list_format: Some(ModelListFormat::CodexModels),
                ..Default::default()
            },
            ..Default::default()
        });
        Self(descriptor)
    }
}

fn principal(token: &OAuthTokenResponse) -> String {
    let account = token
        .account_id
        .as_deref()
        .or_else(|| token.user.as_ref().map(|user| user.id.as_str()))
        .unwrap_or(&token.access);
    fingerprint(ID, account)
}

fn retain_refresh_identity(
    previous: &OAuthTokenResponse,
    mut next: OAuthTokenResponse,
) -> OAuthTokenResponse {
    if previous
        .account_id
        .as_ref()
        .zip(next.account_id.as_ref())
        .is_some_and(|(old, new)| old != new)
        || previous
            .user
            .as_ref()
            .zip(next.user.as_ref())
            .is_some_and(|(old, new)| old.id != new.id)
    {
        return next;
    }
    next.id_token = next.id_token.or_else(|| previous.id_token.clone());
    next.account_id = next.account_id.or_else(|| previous.account_id.clone());
    next.user = next.user.or_else(|| previous.user.clone());
    next.chatgpt_account_is_fedramp |= previous.chatgpt_account_is_fedramp;
    next
}

fn complete(token: &OAuthTokenResponse) -> AuthFlowStep {
    let summary = oauth_summary("ChatGPT OAuth", token);
    AuthFlowStep::Completed {
        principal_fingerprint: principal(token),
        credential_payload: encode(token),
        summary,
    }
}

fn encode(token: &OAuthTokenResponse) -> Value {
    // Use standard OAuth field names in the vault, including the full identity envelope.
    json!({
        "access_token": token.access,
        "refresh_token": token.refresh,
        "id_token": token.id_token,
        "expires_at_ms": token.expires_at_ms,
        "account_id": token.account_id,
        "chatgpt_account_is_fedramp": token.chatgpt_account_is_fedramp,
        "user": token.user,
    })
}

fn decode(payload: Value) -> Result<OAuthTokenResponse, ProviderError> {
    let invalid = || auth_error(ID, "ChatGPT OAuth credential is unavailable or invalid");
    let Value::Object(mut payload) = payload else {
        return Err(invalid());
    };
    let access = payload.remove("access_token").ok_or_else(invalid)?;
    let refresh = payload.remove("refresh_token").ok_or_else(invalid)?;
    payload.entry("expires_at_ms").or_insert(Value::from(0));
    payload.insert("access".into(), access);
    payload.insert("refresh".into(), refresh);
    serde_json::from_value(Value::Object(payload)).map_err(|_| invalid())
}

#[async_trait]
impl ProviderAuthMethod for ChatGptAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.0
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            BROWSER_FLOW => {
                let redirect = req.redirect_uri.as_deref().unwrap_or(DEFAULT_REDIRECT);
                let start = start_openai_browser_oauth(redirect)?;
                Ok(browser_step(start, redirect, json!({})))
            }
            DEVICE_FLOW => Ok(device_step(
                start_openai_headless_device_code().await?,
                json!({}),
            )),
            _ => Err(unsupported_flow()),
        }
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            BROWSER_FLOW => {
                let token = exchange_openai_oauth_code(
                    &browser_code(&req)?,
                    flow_text(&req.flow_state, "pkce_verifier")?,
                    flow_text(&req.flow_state, "redirect_uri")?,
                    OpenAiRefreshTokenRequirement::NonEmpty,
                )
                .await?;
                Ok(complete(&token))
            }
            DEVICE_FLOW => {
                let token = poll_openai_headless_device_code(
                    flow_text(&req.flow_state, "device_code")?,
                    flow_text(&req.flow_state, "user_code")?,
                )
                .await?;
                match token {
                    Some(token) => Ok(complete(&token)),
                    None => Ok(pending_device(req.flow_state)),
                }
            }
            _ => Err(unsupported_flow()),
        }
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let mut token = decode(req.credential_payload.unwrap_or_default())?;
        let refreshed = should_refresh(req.force_refresh, token.expires_at_ms);
        if refreshed {
            let next = refresh_openai_token(&token.refresh).await?;
            token = retain_refresh_identity(&token, next);
        }
        if token.access.trim().is_empty() {
            return Err(auth_error(ID, "ChatGPT OAuth access token is empty"));
        }
        let mut response = bearer(&token.access, principal(&token));
        response.expires_at_ms = token_expiry(token.expires_at_ms);
        if let Some(account_id) = &token.account_id {
            response
                .headers
                .insert("ChatGPT-Account-ID".into(), account_id.clone());
        }
        if token.chatgpt_account_is_fedramp {
            response
                .headers
                .insert("X-OpenAI-Fedramp".into(), "true".into());
        }
        if refreshed {
            response.updated_credential_payload = Some(encode(&token));
            response.updated_summary = Some(oauth_summary("ChatGPT OAuth", &token));
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_provider::OAuthUserInfo;

    #[test]
    fn oauth_payload_and_refresh_keep_identity_metadata() {
        let token = OAuthTokenResponse {
            access: "first".into(),
            refresh: "refresh".into(),
            expires_at_ms: 0,
            id_token: Some("identity".into()),
            account_id: Some("account".into()),
            chatgpt_account_is_fedramp: true,
            user: Some(OAuthUserInfo {
                id: "user".into(),
                username: "name".into(),
                name: None,
                email: None,
                avatar_url: None,
            }),
        };
        let AuthFlowStep::Completed {
            credential_payload, ..
        } = complete(&token)
        else {
            panic!("OAuth token did not complete the flow");
        };
        assert_eq!(decode(credential_payload).unwrap(), token);
        let refreshed = retain_refresh_identity(
            &token,
            OAuthTokenResponse {
                access: "rotated".into(),
                refresh: "rotated-refresh".into(),
                expires_at_ms: 1_000,
                id_token: None,
                account_id: None,
                chatgpt_account_is_fedramp: false,
                user: None,
            },
        );
        assert_eq!(refreshed.id_token, token.id_token);
        assert_eq!(refreshed.account_id, token.account_id);
        assert_eq!(refreshed.user, token.user);
        assert!(refreshed.chatgpt_account_is_fedramp);
        assert_eq!(refreshed.access, "rotated");
    }
}
