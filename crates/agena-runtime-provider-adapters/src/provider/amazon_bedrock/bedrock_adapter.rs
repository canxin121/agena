use agena_domain::ModelId;
use agena_provider::AuthResolveReason;
use http::{Method, header::HeaderName};
use reqwest::Url;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

use crate::provider::{ManagedCredential, authenticated, utils};

use super::{
    ADAPTER_KIND, AmazonBedrockAdapter, AmazonBedrockAdapterOptions, BedrockRoute,
    EVENTSTREAM_CONTENT_TYPE, PROVIDER_ID, ProviderError, discovery::BedrockModelInventory,
    errors::classify_http_error, is_native_anthropic_model,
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
    pub fn new_managed_with_options(
        client: reqwest::Client,
        credential: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: AmazonBedrockAdapterOptions,
    ) -> Self {
        let region = bedrock_region(&options.region).to_owned();
        let base_url = runtime_base_url(&base_url.into(), &region);
        Self {
            client,
            credential,
            base_url,
            default_model: ModelId::new(default_model),
            region,
            capability_family: options.capability_family,
            static_aws_credentials: options.static_aws_credentials,
            models_url: options.models_url,
            extra_headers: options.extra_headers,
            inventory: Arc::new(RwLock::new(BedrockModelInventory::default())),
        }
    }

    pub(super) fn route(&self, model: &str) -> BedrockRoute {
        self.route_for(model, None)
    }

    pub(super) fn route_for(&self, model: &str, endpoint_override: Option<&str>) -> BedrockRoute {
        if self
            .runtime_url(endpoint_override)
            .is_ok_and(|url| is_chat_path(url.path()))
        {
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

    pub(super) fn runtime_url(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<Url, ProviderError> {
        parse_runtime_url(endpoint_override.unwrap_or(&self.base_url))
    }

    pub(super) fn completions_endpoint(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<Url, ProviderError> {
        let mut url = self.runtime_url(endpoint_override)?;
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
        endpoint_override: Option<&str>,
    ) -> Result<Url, ProviderError> {
        let mut url = self.runtime_url(endpoint_override)?;
        url.path_segments_mut()
            .map_err(|_| ProviderError::Config("Amazon Bedrock runtime URL has no path".into()))?
            .pop_if_empty()
            .extend(["model", model.as_ref(), operation]);
        Ok(url)
    }

    pub(super) async fn send_request(
        &self,
        operation: &str,
        method: Method,
        body: Option<&utils::PreparedJsonBody>,
        headers: Vec<(String, String)>,
        mut endpoint: impl FnMut(Option<&str>) -> Result<Url, ProviderError>,
    ) -> Result<reqwest::Response, ProviderError> {
        let mut canonical = self.extra_headers.clone();
        canonical
            .entry("user-agent".into())
            .or_insert_with(|| agena_domain::AGENA_USER_AGENT.into());
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ProviderError::Config("invalid Amazon Bedrock header name".into()))?;
            if !SIGNER_HEADERS.contains(&name.as_str()) {
                canonical.insert(name.as_str().to_owned(), value);
            }
        }
        canonical.retain(|name, _| !SIGNER_HEADERS.contains(&name.as_str()));

        let mut auth = self
            .credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await?;
        let protected: Vec<_> = SIGNER_HEADERS
            .iter()
            .copied()
            .chain(auth.headers.keys().map(String::as_str))
            .collect();
        let resolved = utils::resolved_request_headers_with_protected_async(
            PROVIDER_ID,
            canonical,
            &protected,
        )
        .await?;
        // A mixed-case replacement from the hook wins over the original
        // canonical name, and the same headers are signed on each replay.
        let (lower, mixed): (Vec<_>, Vec<_>) = resolved
            .into_iter()
            .partition(|(name, _)| !name.bytes().any(|byte| byte.is_ascii_uppercase()));
        let canonical: BTreeMap<_, _> = lower
            .into_iter()
            .chain(mixed)
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        let bytes = body.map(utils::PreparedJsonBody::bytes);
        let refreshable =
            self.credential.descriptor().supports_refresh && !self.static_aws_credentials;
        let mut refreshed = false;
        let mut force_sign = false;
        for _ in 0..4 {
            let url = endpoint(auth.endpoint_override.as_deref())?;
            utils::adapter_log_http_request_prepared_with_protected(
                PROVIDER_ID,
                ADAPTER_KIND,
                operation,
                method.as_str(),
                url.as_str(),
                &canonical,
                body,
                SIGNER_HEADERS,
            );
            let builder = utils::apply_resolved_request_headers(
                self.client.request(method.clone(), url),
                &canonical,
            );
            let mut request = match &bytes {
                Some(bytes) => builder.body(bytes.clone()).build()?,
                None => builder.build()?,
            };
            authenticated::insert_auth_headers(request.headers_mut(), auth.headers.clone())?;
            authenticated::apply_query(request.url_mut(), &auth.query_params);
            request.url_mut().set_fragment(None);
            let url = request.url().to_string();
            authenticated::apply_signature(
                &self.credential,
                method.as_str(),
                &url,
                request.headers_mut(),
                bytes.as_deref().unwrap_or_default(),
                force_sign,
            )
            .await?;
            force_sign = false;
            if self.credential.credential_id().is_some() {
                let current = self
                    .credential
                    .resolve_auth(false, AuthResolveReason::Initial)
                    .await?;
                if current.credential_version != auth.credential_version {
                    auth = current;
                    continue;
                }
            }
            let response = self.client.execute(request).await?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let (error, rejected) =
                classify_http_error(operation, response, self.static_aws_credentials).await?;
            if refreshed
                || !refreshable
                || !(rejected || status == reqwest::StatusCode::UNAUTHORIZED)
            {
                return Err(error);
            }
            let next = self
                .credential
                .resolve_auth(true, AuthResolveReason::Unauthorized401)
                .await?;
            force_sign = auth == next && self.credential.supports_request_signing();
            auth = next;
            refreshed = true;
        }
        Err(ProviderError::Provider(
            "credential changed repeatedly while signing the Bedrock request".into(),
        ))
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
