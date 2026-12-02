use agena_domain::ModelId;
use agena_provider_bedrock_auth::{BedrockCredentialProvider, BedrockCredentialProviderError};
use agena_provider_bedrock_signing::BedrockSigningError;
use http::{Method, header::HeaderName};
use reqwest::Url;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, RwLock},
};

use crate::provider::utils;

use super::{
    ADAPTER_KIND, AmazonBedrockAdapter, BedrockRoute, Credentials, EVENTSTREAM_CONTENT_TYPE,
    PROVIDER_ID, ProviderError, discovery::BedrockModelInventory, errors::classify_http_error,
    is_native_anthropic_model,
};

const SIGNER_HEADERS: &[&str] = &[
    "authorization",
    "host",
    "x-amz-date",
    "x-amz-security-token",
    "x-amz-content-sha256",
    "content-length",
    "transfer-encoding",
];

impl AmazonBedrockAdapter {
    pub fn new_sigv4(
        client: reqwest::Client,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        region: impl Into<String>,
        profile: Option<String>,
        static_credentials: Option<Credentials>,
    ) -> Self {
        let region = bedrock_region(&region.into()).to_owned();
        let base_url = runtime_base_url(&base_url.into(), &region);
        Self {
            client,
            base_url,
            default_model: ModelId::new(default_model),
            region,
            profile: utils::normalize_optional_text(profile),
            static_credentials,
            resolved_sigv4_shape: Arc::new(Mutex::new(None)),
            inventory: Arc::new(RwLock::new(BedrockModelInventory::default())),
        }
    }

    pub(super) fn prompt_cache_sigv4_static_credentials_shape(
        credentials: &Credentials,
    ) -> agena_provider::PromptCacheShape {
        let mut shape =
            agena_provider::PromptCacheShape::from_fields(PROVIDER_ID, [("configured", "true")]);

        if let Some(account_id) = credentials
            .account_id()
            .map(|value| value.as_str().trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            shape.insert_string("account_id", account_id);
        }

        if let Some(access_key_id) =
            utils::normalize_optional_text(Some(credentials.access_key_id().to_owned()))
        {
            shape.insert_string(
                "access_key_id_fingerprint",
                utils::request_shape_fingerprint(&access_key_id),
            );
        }

        shape
    }

    pub(super) fn prompt_cache_sigv4_runtime_shape_from_credentials(
        credentials: &Credentials,
    ) -> Option<agena_provider::PromptCacheShape> {
        credentials
            .account_id()
            .map(|value| value.as_str().trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(|account_id| {
                agena_provider::PromptCacheShape::from_fields(
                    PROVIDER_ID,
                    [("account_id", account_id)],
                )
            })
    }

    pub(super) fn prompt_cache_sigv4_env_shape() -> Option<agena_provider::PromptCacheShape> {
        let mut shape = agena_provider::PromptCacheShape::new(PROVIDER_ID);
        let mut has_fields = false;

        for (env_key, field_key) in [
            ("AWS_PROFILE", "aws_profile"),
            ("AWS_DEFAULT_PROFILE", "aws_default_profile"),
            ("AWS_ROLE_ARN", "aws_role_arn"),
            ("AWS_WEB_IDENTITY_TOKEN_FILE", "aws_web_identity_token_file"),
            ("AWS_SHARED_CREDENTIALS_FILE", "aws_shared_credentials_file"),
            ("AWS_CONFIG_FILE", "aws_config_file"),
            (
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
                "aws_container_credentials_relative_uri",
            ),
            ("AWS_EC2_METADATA_DISABLED", "aws_ec2_metadata_disabled"),
        ] {
            if let Some(value) = std::env::var(env_key)
                .ok()
                .and_then(|value| utils::normalize_optional_text(Some(value)))
            {
                shape.insert_string(field_key, value);
                has_fields = true;
            }
        }

        if let Some(access_key_id) = std::env::var("AWS_ACCESS_KEY_ID")
            .ok()
            .and_then(|value| utils::normalize_optional_text(Some(value)))
        {
            shape.insert_string(
                "aws_access_key_id_fingerprint",
                utils::request_shape_fingerprint(&access_key_id),
            );
            has_fields = true;
        }

        has_fields.then_some(shape)
    }

    pub(super) fn update_prompt_cache_sigv4_runtime_shape(&self, credentials: &Credentials) {
        let mut runtime_shape = match self.resolved_sigv4_shape.lock() {
            Ok(runtime_shape) => runtime_shape,
            Err(error) => {
                tracing::error!(
                    operation = "update Bedrock prompt-cache SigV4 shape",
                    error = %error,
                    "recovering poisoned Bedrock prompt-cache lock"
                );
                error.into_inner()
            }
        };
        *runtime_shape = Self::prompt_cache_sigv4_runtime_shape_from_credentials(credentials);
    }

    pub(super) fn route(&self, model: &str) -> BedrockRoute {
        if self.runtime_url().is_ok_and(|url| is_chat_path(url.path())) {
            BedrockRoute::ChatCompletions
        } else if is_native_anthropic_model(model)
            && !self
                .inventory
                .read()
                .is_ok_and(|inventory| inventory.is_application_profile(model))
        {
            BedrockRoute::InvokeAnthropic
        } else {
            BedrockRoute::Converse
        }
    }

    pub(super) fn runtime_url(&self) -> Result<Url, ProviderError> {
        parse_runtime_url(&self.base_url)
    }

    pub(super) fn completions_endpoint(&self) -> Result<Url, ProviderError> {
        let mut url = self.runtime_url()?;
        if is_aws_bedrock_origin(&url) {
            url.set_path("/openai/v1/chat/completions");
        } else if !url
            .path()
            .trim_end_matches('/')
            .ends_with("/chat/completions")
        {
            utils::append_url_path_segments(&mut url, "chat/completions")?;
        }
        Ok(url)
    }

    pub(super) fn model_endpoint(
        &self,
        model: &ModelId,
        operation: &str,
    ) -> Result<Url, ProviderError> {
        let mut url = self.runtime_url()?;
        url.path_segments_mut()
            .map_err(|_| ProviderError::Config("Amazon Bedrock runtime URL has no path".into()))?
            .pop_if_empty()
            .extend(["model", model.as_ref(), operation]);
        Ok(url)
    }

    pub(super) async fn send_sigv4_request(
        &self,
        operation: &str,
        method: Method,
        url: Url,
        body: Option<&utils::PreparedJsonBody>,
        headers: Vec<(String, String)>,
    ) -> Result<reqwest::Response, ProviderError> {
        self.send_with_credentials(operation, method, url, body, headers, |refresh| {
            self.resolve_sigv4_credentials(refresh)
        })
        .await
    }

    async fn resolve_sigv4_credentials(&self, refresh: bool) -> Result<Credentials, ProviderError> {
        use agena_provider::ProviderErrorKind as Kind;

        let credentials = if let Some(credentials) = &self.static_credentials {
            credentials.clone()
        } else {
            BedrockCredentialProvider::cached(&self.region, self.profile.as_deref())
                .resolve(refresh)
                .await
                .map_err(|error| {
                    let (kind, retryable) = match &error {
                        BedrockCredentialProviderError::Configuration(_) => {
                            (Kind::Misconfiguration, false)
                        }
                        BedrockCredentialProviderError::Authentication(_) => {
                            (Kind::Authentication, false)
                        }
                        BedrockCredentialProviderError::Transient(_) => (Kind::Unavailable, true),
                    };
                    ProviderError::classified(PROVIDER_ID, kind, error.to_string(), retryable)
                })?
        };
        self.update_prompt_cache_sigv4_runtime_shape(&credentials);
        Ok(credentials)
    }

    pub(super) async fn send_with_credentials<F>(
        &self,
        operation: &str,
        method: Method,
        mut url: Url,
        body: Option<&utils::PreparedJsonBody>,
        headers: Vec<(String, String)>,
        mut credentials: impl FnMut(bool) -> F,
    ) -> Result<reqwest::Response, ProviderError>
    where
        F: Future<Output = Result<Credentials, ProviderError>>,
    {
        url.set_fragment(None);
        let mut headers = resolve_sigv4_headers(headers).await?;
        let body_bytes = body.map(utils::PreparedJsonBody::bytes);
        static SIGNING: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

        let mut refresh = false;
        loop {
            let credentials = credentials(refresh).await?;
            let signing_method = method.clone();
            let signing_url = url.clone();
            let signing_body = body_bytes.clone();
            let region = self.region.clone();
            let (unsigned, signed) = SIGNING
                .run(move || {
                    let signed = agena_provider_bedrock_signing::signed_headers(
                        signing_method.as_str(),
                        signing_url.as_str(),
                        signing_body.as_deref().unwrap_or(&[]),
                        &headers,
                        &credentials,
                        &region,
                    );
                    (headers, signed)
                })
                .await
                .map_err(|error| {
                    ProviderError::Internal(format!("Bedrock signing worker failed: {error}"))
                })?;
            headers = unsigned;
            let signed = signed.map_err(signing_error)?;
            utils::adapter_log_http_request_prepared_with_protected(
                PROVIDER_ID,
                ADAPTER_KIND,
                operation,
                method.as_str(),
                url.as_str(),
                signed
                    .iter()
                    .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
                body,
                SIGNER_HEADERS,
            );
            let mut request = self
                .client
                .request(method.clone(), url.clone())
                .headers(signed);
            if let Some(bytes) = &body_bytes {
                request = request.body(bytes.clone());
            }
            let response = request.send().await?;
            if response.status().is_success() {
                return Ok(response);
            }

            let is_static = self.static_credentials.is_some();
            let (error, credentials_rejected) =
                classify_http_error(operation, response, is_static).await?;
            if !credentials_rejected || is_static || refresh {
                return Err(error);
            }
            refresh = true;
        }
    }
}

pub(super) fn bedrock_region(region: &str) -> &str {
    let region = region.trim();
    if region.is_empty() {
        "us-east-1"
    } else {
        region
    }
}

pub(super) fn runtime_base_url(base_url: &str, region: &str) -> String {
    let base_url = base_url.trim();
    if base_url.is_empty() {
        aws_endpoint("bedrock-runtime", region)
    } else {
        base_url.to_owned()
    }
}

pub(super) fn parse_runtime_url(base_url: &str) -> Result<Url, ProviderError> {
    let mut url = Url::parse(base_url).map_err(|error| {
        ProviderError::Config(format!("invalid Amazon Bedrock runtime URL: {error}"))
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err(ProviderError::Config(
            "Amazon Bedrock runtime URL must have an HTTP origin".into(),
        ));
    }
    if url.path() != "/" && url.path().ends_with('/') {
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
    }
    Ok(url)
}

pub(super) fn aws_endpoint(service: &str, region: &str) -> String {
    let suffix = if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    format!("https://{service}.{region}.{suffix}")
}

pub(super) fn is_aws_bedrock_origin(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let service_and_region = [
        ".amazonaws.com.cn",
        ".amazonaws.com",
        ".api.aws",
        ".api.amazonwebservices.com.cn",
    ]
    .into_iter()
    .find_map(|suffix| host.strip_suffix(suffix));
    service_and_region.is_some_and(|name| {
        let mut labels = name.split('.');
        matches!(
            labels.next(),
            Some("bedrock-runtime" | "bedrock-runtime-fips" | "bedrock" | "bedrock-fips")
        ) && labels.next().is_some_and(|region| !region.is_empty())
            && labels.next().is_none()
    })
}

pub(super) fn is_chat_path(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    path.ends_with("/v1") || path.ends_with("/openai") || path.ends_with("/chat/completions")
}

pub(super) fn open_event_stream(
    operation: &str,
    response: &reqwest::Response,
) -> Result<(), ProviderError> {
    utils::ensure_response_content_type(PROVIDER_ID, response, EVENTSTREAM_CONTENT_TYPE)?;
    utils::adapter_log_http_response_open(
        PROVIDER_ID,
        ADAPTER_KIND,
        operation,
        response.status(),
        response.headers(),
    );
    Ok(())
}

async fn resolve_sigv4_headers(
    headers: Vec<(String, String)>,
) -> Result<Vec<(String, String)>, ProviderError> {
    let mut canonical = BTreeMap::from([(
        "user-agent".to_owned(),
        agena_domain::AGENA_USER_AGENT.to_owned(),
    )]);
    for (name, value) in headers {
        let name = canonical_header_name(&name)?;
        if !SIGNER_HEADERS.contains(&name.as_str()) {
            canonical.insert(name, value);
        }
    }
    let resolved = utils::resolved_request_headers_with_protected_async(
        PROVIDER_ID,
        canonical,
        SIGNER_HEADERS,
    )
    .await?;
    // Preserve a hook's mixed-case replacement of an existing lower-case entry.
    let mut canonical = BTreeMap::new();
    for (name, value) in resolved
        .iter()
        .filter(|(name, _)| !name.bytes().any(|b| b.is_ascii_uppercase()))
        .chain(
            resolved
                .iter()
                .filter(|(name, _)| name.bytes().any(|b| b.is_ascii_uppercase())),
        )
    {
        canonical.insert(canonical_header_name(name)?, value.clone());
    }
    Ok(canonical.into_iter().collect())
}

fn canonical_header_name(name: &str) -> Result<String, ProviderError> {
    HeaderName::from_bytes(name.as_bytes())
        .map(|name| name.as_str().to_owned())
        .map_err(|error| {
            ProviderError::Config(format!("invalid Amazon Bedrock header name: {error}"))
        })
}

fn signing_error(error: BedrockSigningError) -> ProviderError {
    match error {
        BedrockSigningError::HeaderName { .. } | BedrockSigningError::HeaderValue { .. } => {
            ProviderError::Config(format!("Amazon Bedrock {error}"))
        }
        _ => ProviderError::Provider(format!("Amazon Bedrock SigV4: {error}")),
    }
}
