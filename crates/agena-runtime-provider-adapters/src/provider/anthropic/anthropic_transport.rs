use reqwest::{Method, Response};

use super::{
    ADAPTER_KIND, AnthropicAdapter, AnthropicProfile, BTreeMap, ProviderError,
    anthropic_setup::merge_headers, utils,
};
use agena_domain::Role;
use agena_provider::CompletionRequest;

use crate::provider::authenticated;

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
            headers,
            Some(body),
            |endpoint_override| self.messages_endpoint(endpoint_override),
        )
        .await
    }

    pub(super) async fn send_authenticated(
        &self,
        operation: &str,
        method: Method,
        headers: &BTreeMap<String, String>,
        body: Option<&utils::PreparedJsonBody>,
        mut endpoint: impl FnMut(Option<&str>) -> Result<String, ProviderError>,
    ) -> Result<Response, ProviderError> {
        let protected = [self.auth_header.as_str(), "anthropic-version"];
        let allow_bearer_fallback = self.auth_header.eq_ignore_ascii_case("x-api-key")
            && self.auth_scheme.is_none()
            && !Self::is_bundled_base_url(&self.base_url)
            && !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization"));
        authenticated::send_with_bearer_fallback(
            &self.id,
            &self.api_key,
            authenticated::KeyPlacement::Header(&self.auth_header, self.auth_scheme.as_deref()),
            allow_bearer_fallback,
            &protected,
            |endpoint_override| {
                let endpoint = endpoint(endpoint_override)?;
                utils::adapter_log_http_request_prepared_with_protected(
                    &self.id,
                    ADAPTER_KIND,
                    operation,
                    method.as_str(),
                    &endpoint,
                    headers,
                    body,
                    &protected,
                );
                let builder = utils::apply_resolved_request_headers(
                    self.client.request(method.clone(), endpoint),
                    headers,
                );
                Ok(match body {
                    Some(body) => builder.body(body.bytes()),
                    None => builder,
                })
            },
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
        if let Some(name) = self
            .rules
            .initiator_header
            .as_deref()
            .or((self.profile == AnthropicProfile::GithubCopilot).then_some("x-initiator"))
        {
            let initiator = match request.turns.last().map(|run| run.role) {
                Some(Role::User) => "user",
                _ => "agent",
            };
            headers.insert(name.to_ascii_lowercase(), initiator.to_owned());
        }
        headers
    }
}
