use std::{collections::BTreeMap, sync::Arc};

use agena_provider::{
    AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse, ProviderErrorKind,
    SapAiCoreServiceKey,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{
    ProviderAuthMethod, parse_sap_ai_core_service_key,
    provider::{
        auth::oauth::shared::{expires_at_ms_from_seconds, response_json_bounded},
        utils,
    },
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Values, auth_error, bearer, default_field, descriptor, env_value, fingerprint, flow,
    payload_text, required_text, secret_field, settings, start_form, summary, text,
    unsupported_flow,
};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_SAP_AI_CORE;
const SERVICE_KEY: &str = "service_key";
const ENV_PROBE: &str = "env_probe";
const DEFAULT_ENV: &str = "AICORE_SERVICE_KEY";

pub(super) struct SapAuth {
    descriptor: AuthMethodDescriptor,
    http: reqwest::Client,
    env: Arc<dyn ConfigEnvironment>,
    tokens: tokio::sync::Mutex<BTreeMap<String, AuthResolveResponse>>,
}

impl SapAuth {
    pub(super) fn new(http: reqwest::Client, env: Arc<dyn ConfigEnvironment>) -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_sap_ai_core(),
            "SAP AI Core",
            "Exchange an SAP AI Core service key for an access token.",
            &["openai_chat_completions"],
        );
        descriptor.config_schema = settings(
            "SAP AI Core settings",
            vec![default_field(
                "service_key_env",
                "Service key environment variable",
                DEFAULT_ENV,
            )],
        );
        descriptor.login_flows = vec![
            flow(
                SERVICE_KEY,
                "SAP Service Key JSON",
                AuthFlowKind::Form,
                Some(settings(
                    "SAP AI Core service key",
                    vec![secret_field("service_key_json", "Service key JSON", true)],
                )),
            ),
            flow(
                ENV_PROBE,
                "Verify Environment Service Key",
                AuthFlowKind::ExternalProbe,
                None,
            ),
        ];
        descriptor.supports_refresh = true;
        Self {
            descriptor,
            http,
            env,
            tokens: Default::default(),
        }
    }

    async fn service_key_form(&self, values: &Values) -> Result<AuthFlowStep, ProviderError> {
        if let Some(prompt) = start_form(&self.descriptor, SERVICE_KEY, values)? {
            return Ok(prompt);
        }
        let raw = required_text(values, "service_key_json")?;
        let key = parse_key(raw)?;
        let auth = self.token(&key, true).await?;
        Ok(Self::completed(json!({"service_key_json": raw}), auth))
    }

    fn completed(credential_payload: Value, auth: AuthResolveResponse) -> AuthFlowStep {
        let mut summary = summary("SAP AI Core Service Key");
        summary.expires_at_ms = auth.expires_at_ms;
        AuthFlowStep::Completed {
            credential_payload,
            summary,
            principal_fingerprint: auth.principal_fingerprint,
        }
    }

    fn environment_key(&self, config: &Values) -> Result<SapAiCoreServiceKey, ProviderError> {
        let name = text(config, "service_key_env").unwrap_or(DEFAULT_ENV);
        let raw = env_value(self.env.as_ref(), name).ok_or_else(|| {
            ProviderError::Config(format!("SAP AI Core requires environment variable {name}"))
        })?;
        parse_key(&raw)
    }

    async fn token(
        &self,
        key: &SapAiCoreServiceKey,
        force_refresh: bool,
    ) -> Result<AuthResolveResponse, ProviderError> {
        let cache_key = fingerprint(
            ID,
            &format!("{}\0{}\0{}", key.url, key.clientid, key.clientsecret),
        );
        let mut tokens = self.tokens.lock().await;
        let now = chrono::Utc::now().timestamp_millis();
        tokens.retain(|_, token| token.expires_at_ms.is_some_and(|expiry| expiry > now));
        if !force_refresh && let Some(token) = tokens.get(&cache_key) {
            return Ok(token.clone());
        }
        let token = self.exchange(key).await?;
        tokens.insert(cache_key, token.clone());
        Ok(token)
    }

    async fn exchange(
        &self,
        key: &SapAiCoreServiceKey,
    ) -> Result<AuthResolveResponse, ProviderError> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: Option<u64>,
        }
        let response = self
            .http
            .post(utils::append_provider_url_path(&key.url, "oauth/token")?)
            .basic_auth(&key.clientid, Some(&key.clientsecret))
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("grant_type=client_credentials")
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(utils::http_status_error_from_response_logged(
                ID,
                "sap_ai_core",
                "service key exchange",
                response,
            )
            .await);
        }
        let token: Token = response_json_bounded(response).await?;
        if token.access_token.trim().is_empty() {
            return Err(ProviderError::classified(
                ID,
                ProviderErrorKind::MalformedResponse,
                "SAP token response contained an empty access token",
                false,
            ));
        }
        let mut auth = bearer(
            &token.access_token,
            fingerprint(ID, &format!("{}\0{}", key.url, key.clientid)),
        );
        // ManagedCredential shares the token until the expiry window and refreshes on a 401.
        auth.expires_at_ms = Some(expires_at_ms_from_seconds(Some(
            token.expires_in.unwrap_or(300).max(1),
        )));
        Ok(auth)
    }
}

fn parse_key(raw: &str) -> Result<SapAiCoreServiceKey, ProviderError> {
    let key = parse_sap_ai_core_service_key(raw)
        .map_err(|_| ProviderError::Config("invalid SAP AI Core service key JSON".into()))?;
    let url = url::Url::parse(&key.url)
        .map_err(|_| ProviderError::Config("invalid SAP token server URL".into()))?;
    let loopback = url.host_str().is_some_and(|host| host == "localhost")
        || url.host().is_some_and(|host| match host {
            url::Host::Ipv4(ip) => ip.is_loopback(),
            url::Host::Ipv6(ip) => ip.is_loopback(),
            _ => false,
        });
    if key.clientid.trim().is_empty()
        || key.clientsecret.trim().is_empty()
        || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(auth_error(
            ID,
            "invalid SAP service key credentials or token server",
        ));
    }
    Ok(key)
}

#[async_trait]
impl ProviderAuthMethod for SapAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    fn static_principal_fingerprint(&self, config: &Values) -> Option<String> {
        self.environment_key(config)
            .ok()
            .map(|key| fingerprint(ID, &format!("{}\0{}", key.url, key.clientid)))
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            SERVICE_KEY => self.service_key_form(&req.form_values).await,
            ENV_PROBE => {
                let auth = self
                    .token(&self.environment_key(&req.config)?, true)
                    .await?;
                Ok(Self::completed(json!({}), auth))
            }
            _ => Err(unsupported_flow()),
        }
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        if req.flow_id != SERVICE_KEY {
            return Err(unsupported_flow());
        }
        self.service_key_form(&req.form_values).await
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let key = payload_text(req.credential_payload.as_ref(), "service_key_json")
            .map(parse_key)
            .unwrap_or_else(|| self.environment_key(&req.config))?;
        self.token(&key, req.force_refresh).await
    }
}
