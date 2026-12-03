use std::sync::Arc;

use agena_provider::{
    AdapterDialectPatch, AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse, AuthSignRequest,
    AuthSignResponse, ProviderCapabilityFamilyConfig, ProviderErrorKind,
};
use agena_provider_bedrock_auth::{
    AwsCredentials, BedrockCredentialProvider, BedrockCredentialProviderError, static_credentials,
};
use agena_provider_bedrock_signing::signed_headers_for_payload_hash;
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::ProviderAuthMethod;
use async_trait::async_trait;
use serde_json::{Value, json};

use super::{
    Values, auth_error, default_field, descriptor, env_value, fingerprint, flow, payload_text,
    required_text, resolved, secret_field, settings, start_form, summary, system_expiry, text,
    text_field, unsupported_flow,
};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_AWS_SIGV4;
const STATIC_KEYS: &str = "static_keys";
const AWS_CHAIN: &str = "aws_chain";
pub(crate) const DEFAULT_REGION: &str = "us-east-1";

pub(super) struct AwsAuth {
    descriptor: AuthMethodDescriptor,
    env: Arc<dyn ConfigEnvironment>,
}

impl AwsAuth {
    pub(super) fn new(env: Arc<dyn ConfigEnvironment>) -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_aws_sigv4(),
            "AWS Signature Version 4",
            "Sign Amazon Bedrock requests using static credentials or the AWS credential chain.",
            &["amazon_bedrock"],
        );
        descriptor.config_schema = settings(
            "AWS settings",
            vec![
                default_field("region", "AWS region", DEFAULT_REGION),
                text_field("profile", "AWS profile"),
            ],
        );
        let mut access_key = text_field("access_key_id", "Access key ID");
        access_key.required = true;
        descriptor.login_flows = vec![
            flow(
                STATIC_KEYS,
                "AWS Static Credentials",
                AuthFlowKind::Form,
                Some(settings(
                    "AWS credentials",
                    vec![
                        access_key,
                        secret_field("secret_access_key", "Secret access key", true),
                        secret_field("session_token", "Session token", false),
                    ],
                )),
            ),
            flow(
                AWS_CHAIN,
                "Verify AWS Credential Chain",
                AuthFlowKind::ExternalProbe,
                None,
            ),
        ];
        descriptor.supports_request_signing = true;
        descriptor.supports_refresh = true;
        descriptor.dialect = Some(AdapterDialectPatch {
            capability_family: Some(ProviderCapabilityFamilyConfig::Bedrock),
            ..Default::default()
        });
        Self { descriptor, env }
    }

    async fn credentials(
        &self,
        config: &Values,
        payload: Option<&Value>,
        force: bool,
    ) -> Result<AwsCredentials, ProviderError> {
        if let Some(payload) = payload
            && payload_text(Some(payload), "kind") != Some("chain")
        {
            let key = payload_text(Some(payload), "access_key_id");
            let secret = payload_text(Some(payload), "secret_access_key");
            return match (key, secret) {
                (Some(key), Some(secret)) => Ok(static_credentials(
                    key.into(),
                    secret.into(),
                    payload_text(Some(payload), "session_token").map(str::to_owned),
                )),
                _ => Err(auth_error(
                    ID,
                    "AWS static credentials require an access key ID and secret access key",
                )),
            };
        }
        BedrockCredentialProvider::cached(region(config), text(config, "profile"))
            .resolve(force)
            .await
            .map_err(|error| {
                let (kind, retryable) = match error {
                    BedrockCredentialProviderError::Configuration(_) => {
                        (ProviderErrorKind::Misconfiguration, false)
                    }
                    BedrockCredentialProviderError::Authentication(_) => {
                        (ProviderErrorKind::Authentication, false)
                    }
                    BedrockCredentialProviderError::Transient(_) => {
                        (ProviderErrorKind::Unavailable, true)
                    }
                };
                ProviderError::classified(ID, kind, error.to_string(), retryable)
            })
    }

    fn principal(&self, credentials: &AwsCredentials, from_chain: bool) -> String {
        let account = credentials
            .account_id()
            .map(|id| id.as_str().to_owned())
            .or_else(|| {
                from_chain
                    .then(|| env_value(self.env.as_ref(), "AWS_ACCOUNT_ID"))
                    .flatten()
            });
        fingerprint(
            ID,
            &format!(
                "{}\0{}",
                account.as_deref().unwrap_or_default(),
                credentials.access_key_id()
            ),
        )
    }

    fn static_form(&self, values: &Values) -> Result<AuthFlowStep, ProviderError> {
        if let Some(prompt) = start_form(&self.descriptor, STATIC_KEYS, values)? {
            return Ok(prompt);
        }
        let key = required_text(values, "access_key_id")?;
        let secret = required_text(values, "secret_access_key")?;
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({
                "kind": "static_keys",
                "access_key_id": key,
                "secret_access_key": secret,
                "session_token": text(values, "session_token"),
            }),
            summary: summary("AWS Static Credentials"),
            principal_fingerprint: fingerprint(ID, &format!("\0{key}")),
        })
    }
}

pub(crate) fn region(config: &Values) -> &str {
    text(config, "region").unwrap_or(DEFAULT_REGION)
}

fn from_chain(payload: Option<&Value>) -> bool {
    payload.is_none() || payload_text(payload, "kind") == Some("chain")
}

#[async_trait]
impl ProviderAuthMethod for AwsAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        match req.flow_id.as_str() {
            STATIC_KEYS => self.static_form(&req.form_values),
            AWS_CHAIN => {
                let credentials = self.credentials(&req.config, None, false).await?;
                let mut summary = summary("AWS Credential Chain");
                summary.expires_at_ms = credentials.expiry().and_then(system_expiry);
                Ok(AuthFlowStep::Completed {
                    credential_payload: json!({"kind": "chain"}),
                    principal_fingerprint: self.principal(&credentials, true),
                    summary,
                })
            }
            _ => Err(unsupported_flow()),
        }
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        if req.flow_id != STATIC_KEYS {
            return Err(unsupported_flow());
        }
        self.static_form(&req.form_values)
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let payload = req.credential_payload.as_ref();
        let credentials = self
            .credentials(&req.config, payload, req.force_refresh)
            .await?;
        let mut auth = resolved(self.principal(&credentials, from_chain(payload)));
        auth.expires_at_ms = credentials.expiry().and_then(system_expiry);
        Ok(auth)
    }

    async fn sign_request(&self, req: AuthSignRequest) -> Result<AuthSignResponse, ProviderError> {
        let payload = req.credential_payload.as_ref();
        let credentials = self
            .credentials(&req.config, payload, req.force_refresh)
            .await?;
        let headers = req.headers.into_iter().collect::<Vec<_>>();
        let signed = signed_headers_for_payload_hash(
            &req.method,
            &req.url,
            &req.body_sha256,
            &headers,
            &credentials,
            region(&req.config),
        )
        .map_err(|error| ProviderError::Config(error.to_string()))?;
        let set_headers = signed
            .iter()
            .map(|(name, value)| {
                value
                    .to_str()
                    .map(|value| (name.as_str().to_owned(), value.to_owned()))
                    .map_err(|_| ProviderError::Config(format!("invalid signed AWS header {name}")))
            })
            .collect::<Result<_, _>>()?;
        let remove_headers = headers
            .into_iter()
            .filter(|(name, _)| !signed.contains_key(name.as_str()))
            .map(|(name, _)| name)
            .collect();
        Ok(AuthSignResponse {
            set_headers,
            remove_headers,
            principal_fingerprint: self.principal(&credentials, from_chain(payload)),
            updated_credential_payload: None,
            updated_summary: None,
        })
    }
}
