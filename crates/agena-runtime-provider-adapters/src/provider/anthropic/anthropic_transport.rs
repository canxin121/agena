use reqwest::{Method, RequestBuilder, Response};
use tokio::sync::Mutex;

use super::{
    ADAPTER_KIND, AnthropicAdapter, AnthropicProfile, AuthData, BTreeMap, ProviderError,
    anthropic_setup::merge_headers, utils,
};
use agena_domain::Role;
use agena_provider::{CompletionRequest, ProviderErrorKind};
use agena_runtime_provider::provider::should_retry_credential;

impl AnthropicAdapter {
    pub(super) async fn post_messages(
        &self,
        operation: &str,
        headers: &BTreeMap<String, String>,
        body: &utils::PreparedJsonBody,
    ) -> Result<Response, ProviderError> {
        self.send_authenticated(
            operation,
            Method::POST,
            &self.messages_endpoint()?,
            self.uses_credential_endpoint(self.messages_url.as_deref()),
            headers,
            Some(body),
        )
        .await
    }

    pub(super) async fn send_authenticated(
        &self,
        operation: &str,
        method: Method,
        endpoint: &str,
        credential_endpoint: bool,
        headers: &BTreeMap<String, String>,
        body: Option<&utils::PreparedJsonBody>,
    ) -> Result<Response, ProviderError> {
        let protected = [self.auth_header.as_str(), "anthropic-version"];
        let with_credential = |key: &str| {
            let mut headers = headers.clone();
            headers.insert(
                self.auth_header.clone(),
                utils::auth_header_value(self.auth_scheme.as_deref(), key),
            );
            headers
        };
        let build = |endpoint: &str, headers: &BTreeMap<String, String>| {
            utils::adapter_log_http_request_prepared(
                &self.id,
                ADAPTER_KIND,
                operation,
                method.as_str(),
                endpoint,
                headers
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
                body,
            );
            let builder = utils::apply_resolved_request_headers(
                self.client.request(method.clone(), endpoint),
                headers,
            );
            match body {
                Some(body) => builder.body(body.bytes()),
                None => builder,
            }
        };

        if let Some(auth) = self.auth_data.as_deref().filter(|_| credential_endpoint) {
            // The shared retry builder receives only the secret. Copilot also
            // needs the enterprise origin belonging to that secret.
            let send = async |key: &str, endpoint: &str| {
                let headers = utils::resolved_request_headers_with_protected_async(
                    &self.id,
                    with_credential(key),
                    &protected,
                )
                .await?;
                Ok::<_, ProviderError>(build(endpoint, &headers).send().await?)
            };
            let (key, url) = self
                .copilot_request_target(auth, self.api_key.resolve().await?, endpoint)
                .await?;
            let response = send(&key, &url).await?;
            if should_retry_credential(response.status())
                && let Some(next) = self.api_key.refresh_rejected(&key).await?
            {
                drop(response);
                let (key, url) = self.copilot_request_target(auth, next, endpoint).await?;
                return send(&key, &url).await;
            }
            return Ok(response);
        }

        utils::send_with_credential_refresh_protected(
            &self.id,
            &self.api_key,
            &protected,
            |key| -> RequestBuilder { build(endpoint, &with_credential(key)) },
        )
        .await
    }

    pub(super) fn request_headers(
        &self,
        request: &mut CompletionRequest,
    ) -> BTreeMap<String, String> {
        let mut headers = self.extra_headers.clone();
        merge_headers(
            &mut headers,
            std::mem::take(&mut request.request_override.headers),
            &self.auth_header,
        );
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        if self.profile == AnthropicProfile::GithubCopilot {
            let initiator = match request.turns.last().map(|run| run.role) {
                Some(Role::User) => "user",
                _ => "agent",
            };
            headers.insert("x-initiator".to_owned(), initiator.to_owned());
        }
        headers
    }

    pub(super) async fn copilot_request_target(
        &self,
        auth: &Mutex<AuthData>,
        mut key: String,
        endpoint: &str,
    ) -> Result<(String, String), ProviderError> {
        for _ in 0..3 {
            {
                let snapshot = auth.lock().await;
                // A concurrent store reload can publish new auth between
                // resolving the secret and acquiring this lock. Re-resolve
                // in that case before attaching a secret to an origin.
                let matches = match &*snapshot {
                    AuthData::OAuth {
                        access, refresh, ..
                    } => key == access.trim() || key == refresh.trim(),
                    auth => auth.api_key().is_some_and(|stored| key == stored.trim()),
                };
                if matches {
                    let endpoint = match snapshot.enterprise_url() {
                        Some(domain) => enterprise_endpoint(endpoint, domain)?,
                        None => endpoint.to_owned(),
                    };
                    return Ok((key, endpoint));
                }
            }
            key = self.api_key.resolve().await?;
        }

        Err(ProviderError::classified(
            &self.id,
            ProviderErrorKind::Authentication,
            "Copilot credential changed while resolving its endpoint",
            true,
        ))
    }
}

fn enterprise_endpoint(endpoint: &str, domain: &str) -> Result<String, ProviderError> {
    let invalid = || ProviderError::Config("invalid Copilot enterprise domain".to_owned());
    let domain = domain.trim();
    let host_url = if domain.contains("://") {
        url::Url::parse(domain)
    } else {
        url::Url::parse(&format!("https://{domain}"))
    }
    .map_err(|_| invalid())?;
    let Some(url::Host::Domain(host)) = host_url.host() else {
        return Err(invalid());
    };
    if !matches!(host_url.scheme(), "http" | "https")
        || !host_url.username().is_empty()
        || host_url.password().is_some()
        || host_url.path() != "/"
        || host_url.query().is_some()
        || host_url.fragment().is_some()
    {
        return Err(invalid());
    }
    let mut target = url::Url::parse(endpoint)
        .map_err(|_| ProviderError::Config("invalid Copilot endpoint".to_owned()))?;
    target
        .set_host(Some(&format!("copilot-api.{host}")))
        .map_err(|_| invalid())?;
    target.set_port(host_url.port()).map_err(|()| invalid())?;
    Ok(target.into())
}
