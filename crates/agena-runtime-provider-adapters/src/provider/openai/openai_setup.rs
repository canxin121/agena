use super::{
    AuthData, CHATGPT_CODEX_MODELS_CLIENT_VERSION, CapabilityFamily, DEFAULT_COPILOT_BASE_URL,
    DashscopeReasoningProfile, ManagedCredential, ModelId, OpenAiChatCompletionResponse,
    OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions, OpenAiProfile,
    OpenAiResponsesAdapter, OpenAiResponsesAdapterOptions, OpenAiResponsesBackend, OpenAiTransport,
    OpenAiTransportOptions, ProviderError, RequestHeaderContext, utils,
};
use crate::provider::chat_wire::ChatCompletionResponse;
use agena_domain::{AGENA_CLIENT_NAME, AGENA_USER_AGENT};

#[derive(Clone, Copy)]
pub(super) enum OpenAiEndpoint<'a> {
    Models(Option<&'a str>),
    Responses,
    Compact,
    Chat,
}

impl From<OpenAiResponsesAdapterOptions> for OpenAiTransportOptions {
    fn from(options: OpenAiResponsesAdapterOptions) -> Self {
        Self {
            backend: options.backend,
            auth_data: options.auth_data,
            profile: options.profile,
            models_url: options.models_url,
            auth_header: options.auth_header,
            auth_scheme: options.auth_scheme,
            capability_family: options.capability_family,
            extra_headers: options.extra_headers,
            top_level_prompt_cache_override: options.top_level_prompt_cache_override,
        }
    }
}

impl From<OpenAiChatCompletionsAdapterOptions> for OpenAiTransportOptions {
    fn from(options: OpenAiChatCompletionsAdapterOptions) -> Self {
        Self {
            backend: OpenAiResponsesBackend::Api,
            auth_data: options.auth_data,
            profile: options.profile,
            models_url: options.models_url,
            auth_header: options.auth_header,
            auth_scheme: options.auth_scheme,
            capability_family: options.capability_family,
            extra_headers: options.extra_headers,
            top_level_prompt_cache_override: options.top_level_prompt_cache_override,
        }
    }
}

impl OpenAiResponsesAdapter {
    pub fn new_managed_with_options(
        id: impl Into<String>,
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: OpenAiResponsesAdapterOptions,
    ) -> Self {
        Self {
            transport: OpenAiTransport::new_managed_with_options(
                id,
                client,
                api_key,
                base_url,
                default_model,
                options.into(),
            ),
        }
    }
}

impl OpenAiChatCompletionsAdapter {
    pub fn new_managed_with_options(
        id: impl Into<String>,
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: OpenAiChatCompletionsAdapterOptions,
    ) -> Self {
        Self {
            transport: OpenAiTransport::new_managed_with_options(
                id,
                client,
                api_key,
                base_url,
                default_model,
                options.into(),
            ),
        }
    }
}

impl OpenAiTransport {
    fn new_managed_with_options(
        id: impl Into<String>,
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: OpenAiTransportOptions,
    ) -> Self {
        let id = id.into();
        let mut transport = Self {
            id,
            client,
            api_key,
            base_url: utils::normalize_base_url(base_url.into().as_str()),
            default_model: ModelId::new(default_model),
            backend: options.backend,
            auth_data: options.auth_data,
            profile: options.profile,
            models_url: options
                .models_url
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            auth_header: options.auth_header,
            auth_scheme: options.auth_scheme,
            capability_family: options.capability_family,
            extra_headers: options.extra_headers,
            top_level_prompt_cache_override: options.top_level_prompt_cache_override,
        };
        utils::ensure_header_case_insensitive(
            &mut transport.extra_headers,
            reqwest::header::USER_AGENT.as_str(),
            || AGENA_USER_AGENT.to_owned(),
        );
        if matches!(transport.backend, OpenAiResponsesBackend::ChatgptCodex) {
            utils::ensure_header_case_insensitive(
                &mut transport.extra_headers,
                "originator",
                || AGENA_CLIENT_NAME.to_owned(),
            );
        }
        transport
    }

    fn uses_credential_routing(&self) -> bool {
        matches!(self.backend, OpenAiResponsesBackend::ChatgptCodex)
            || self.uses_enterprise_copilot_url()
    }

    fn uses_enterprise_copilot_url(&self) -> bool {
        self.profile == OpenAiProfile::GithubCopilot && self.base_url == DEFAULT_COPILOT_BASE_URL
    }

    fn resolved_base_url<'a>(
        &'a self,
        auth: Option<&AuthData>,
    ) -> Result<std::borrow::Cow<'a, str>, ProviderError> {
        let enterprise = auth
            .and_then(AuthData::enterprise_url)
            .map(str::trim)
            .filter(|domain| !domain.is_empty());
        if self.uses_enterprise_copilot_url()
            && let Some(domain) = enterprise
        {
            let domain = domain
                .strip_prefix("https://")
                .or_else(|| domain.strip_prefix("http://"))
                .unwrap_or(domain);
            let url = url::Url::parse(&format!(
                "https://copilot-api.{}",
                domain.trim_end_matches('/')
            ))
            .ok()
            .filter(|url| {
                url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or_else(|| ProviderError::Config("invalid GitHub Copilot enterprise URL".into()))?;
            return Ok(std::borrow::Cow::Owned(url.into()));
        }
        Ok(std::borrow::Cow::Borrowed(&self.base_url))
    }

    fn list_models_endpoint(&self, base_url: &str) -> Result<String, ProviderError> {
        let endpoint = match &self.models_url {
            Some(endpoint) => endpoint.clone(),
            None => utils::append_provider_url_path(base_url, "models")?,
        };
        let mut endpoint = url::Url::parse(&endpoint)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
            .ok_or_else(|| ProviderError::Config("invalid model discovery endpoint".into()))?;
        endpoint.set_fragment(None);
        if matches!(self.backend, OpenAiResponsesBackend::ChatgptCodex) {
            // ChatGPT filters the catalog by minimal_client_version. Agena's
            // own version would omit newer models.
            let query = endpoint
                .query_pairs()
                .into_owned()
                .filter(|(key, _)| key != "client_version")
                .collect::<Vec<_>>();
            endpoint
                .query_pairs_mut()
                .clear()
                .extend_pairs(query)
                .append_pair("client_version", CHATGPT_CODEX_MODELS_CLIENT_VERSION);
        }
        Ok(endpoint.into())
    }

    pub(super) fn endpoint(
        &self,
        target: OpenAiEndpoint<'_>,
        auth: Option<&AuthData>,
    ) -> Result<String, ProviderError> {
        let base_url = self.resolved_base_url(auth)?;
        match target {
            OpenAiEndpoint::Models(page) => {
                let initial = self.list_models_endpoint(&base_url)?;
                if let Some(page) = page {
                    let initial = url::Url::parse(&initial).map_err(|_| {
                        ProviderError::Config("invalid model discovery endpoint".into())
                    })?;
                    let page = url::Url::parse(page).map_err(|_| {
                        ProviderError::Config("invalid model discovery continuation".into())
                    })?;
                    if !utils::same_provider_origin(&initial, &page)
                        || initial.path() != page.path()
                    {
                        return Err(ProviderError::Config(
                            "OpenAI model discovery endpoint changed during pagination".into(),
                        ));
                    }
                    return Ok(page.into());
                }
                Ok(initial)
            }
            OpenAiEndpoint::Responses => utils::append_provider_url_path(&base_url, "responses"),
            OpenAiEndpoint::Compact => {
                utils::append_provider_url_path(&base_url, "responses/compact")
            }
            OpenAiEndpoint::Chat => utils::append_provider_url_path(&base_url, "chat/completions"),
        }
    }

    fn routed_secret<'a>(&self, auth: &'a AuthData) -> Option<&'a str> {
        let AuthData::OAuth {
            refresh, access, ..
        } = auth
        else {
            return None;
        };
        Some(match self.profile {
            OpenAiProfile::GithubCopilot if !refresh.trim().is_empty() => refresh.trim(),
            OpenAiProfile::GithubCopilot => access.trim(),
            OpenAiProfile::Standard => access,
        })
    }

    pub(super) async fn send_openai_request(
        &self,
        adapter_kind: &'static str,
        operation: &str,
        target: OpenAiEndpoint<'_>,
        body: Option<&utils::PreparedJsonBody>,
        context: RequestHeaderContext<'_>,
        stream: bool,
    ) -> Result<(reqwest::Response, String), ProviderError> {
        let protected_headers = [
            self.auth_header.as_str(),
            "chatgpt-account-id",
            "x-openai-fedramp",
        ];
        let protected = if self.backend == OpenAiResponsesBackend::ChatgptCodex {
            &protected_headers[..]
        } else {
            &protected_headers[..1]
        };
        let send = async |credential: &ManagedCredential,
                          endpoint: &str,
                          auth: Option<&AuthData>| {
            utils::send_with_credential_refresh_protected(
                self.id.as_str(),
                credential,
                protected,
                |token| {
                    let mut headers = self.auth_headers(context, auth, token);
                    let (method, request) = if let Some(body) = body {
                        utils::insert_header_case_insensitive(
                            &mut headers,
                            "content-type",
                            "application/json",
                        );
                        ("POST", self.client.post(endpoint).body(body.bytes()))
                    } else {
                        ("GET", self.client.get(endpoint))
                    };
                    if stream {
                        utils::insert_header_case_insensitive(
                            &mut headers,
                            "accept",
                            "text/event-stream",
                        );
                    }
                    utils::adapter_log_http_request_prepared_with_protected(
                        &self.id,
                        adapter_kind,
                        operation,
                        method,
                        endpoint,
                        &headers,
                        body,
                        protected,
                    );
                    utils::apply_resolved_request_headers(request, &headers.into_iter().collect())
                },
            )
            .await
        };

        if self.uses_credential_routing()
            && let Some(auth) = self.auth_data.as_ref()
        {
            // Managed resolution can refresh or reload the shared OAuth state.
            // Copy routing and the token from the same lock acquisition, including on 401.
            let mut token = self.api_key.resolve().await?;
            for retry in [false, true] {
                let snapshot = auth.lock().await.clone();
                if let Some(routed_secret) = self.routed_secret(&snapshot) {
                    if routed_secret.trim().is_empty() {
                        return Err(ProviderError::Config(
                            "OpenAI OAuth credential has no usable token".into(),
                        ));
                    }
                    token = routed_secret.to_owned();
                }
                let endpoint = self.endpoint(target, Some(&snapshot))?;
                // The shared sender handles protected-header hooks. Refresh the
                // underlying credential here so each attempt can resolve its own route.
                let attempt =
                    ManagedCredential::static_value("OpenAI request credential", token.as_str());
                let response = send(&attempt, &endpoint, Some(&snapshot)).await?;
                if !retry
                    && crate::provider::should_retry_credential(response.status())
                    && let Some(replacement) = self.api_key.refresh_rejected(&token).await?
                {
                    token = replacement;
                    continue;
                }
                return Ok((response, endpoint));
            }
        }

        let endpoint = self.endpoint(target, None)?;
        let response = send(&self.api_key, &endpoint, None).await?;
        Ok((response, endpoint))
    }

    fn canonical_provider_id(&self) -> String {
        self.id
            .split_once("::")
            .map_or(self.id.as_str(), |(provider, _)| provider)
            .to_ascii_lowercase()
    }

    pub(super) fn is_openai_compatible_family(&self) -> bool {
        matches!(self.capability_family, CapabilityFamily::OpenAiCompatible)
    }

    pub(super) fn uses_chat_compatible_request_fields(&self) -> bool {
        self.is_openai_compatible_family()
    }

    /// `prompt_cache_key` is an OpenAI extension, not part of the portable
    /// Chat Completions schema. Only emit it for endpoints known to implement
    /// the field; callers can still add it explicitly with a body override.
    pub(super) fn supports_chat_prompt_cache_key(&self) -> bool {
        if self.profile == OpenAiProfile::GithubCopilot {
            return false;
        }
        if self.is_official_openai_endpoint() {
            return true;
        }
        self.matches_known_chat_extension_provider(&[
            "openrouter.ai",
            "zenmux.ai",
            "api.kilo.ai",
            "opencode.ai",
        ]) || matches!(
            self.canonical_provider_id().as_str(),
            "openrouter" | "zenmux" | "kilo" | "opencode"
        )
    }

    /// xAI Chat Completions uses an affinity header rather than the
    /// Responses-only `prompt_cache_key` request field.
    pub(super) fn is_xai_endpoint(&self) -> bool {
        self.matches_known_chat_extension_provider(&["api.x.ai"])
            || matches!(self.canonical_provider_id().as_str(), "xai" | "grok")
    }

    /// Some compatible servers reject the optional `stream_options` object.
    /// Keep usage streaming on for implementations known to support it and
    /// omit the extension for an otherwise unknown compatible endpoint.
    pub(super) fn supports_chat_stream_usage(&self) -> bool {
        if self.profile == OpenAiProfile::GithubCopilot || self.is_official_openai_endpoint() {
            return true;
        }
        self.matches_known_chat_extension_provider(&[
            "api.x.ai",
            "openrouter.ai",
            "zenmux.ai",
            "api.kilo.ai",
            "opencode.ai",
            "dashscope.aliyuncs.com",
        ]) || matches!(
            self.canonical_provider_id().as_str(),
            "xai" | "grok" | "openrouter" | "zenmux" | "kilo" | "opencode" | "alibaba-cn"
        )
    }

    fn matches_known_chat_extension_provider(&self, host_suffixes: &[&str]) -> bool {
        url::Url::parse(self.base_url.as_str())
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|host| {
                host_suffixes
                    .iter()
                    .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
            })
    }

    pub(super) fn supports_top_level_prompt_cache(&self) -> bool {
        if let Some(enabled) = self.top_level_prompt_cache_override {
            return enabled;
        }
        self.uses_chat_compatible_request_fields()
            && matches!(
                self.canonical_provider_id().as_str(),
                "openrouter" | "zenmux" | "kilo"
            )
    }

    pub(super) fn is_dashscope_compatible(&self) -> bool {
        let provider_id = self.canonical_provider_id();
        provider_id == "alibaba-cn"
            || provider_id.contains("dashscope")
            || url::Url::parse(self.base_url.as_str())
                .ok()
                .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
                .is_some_and(|host| host.contains("dashscope") && host.contains("aliyuncs.com"))
    }

    pub(super) fn dashscope_reasoning_profile(model: &str) -> Option<DashscopeReasoningProfile> {
        let normalized = model.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        if normalized.contains("kimi-k2-thinking")
            || normalized.contains(":thinking")
            || normalized.contains("-thinking")
        {
            return Some(DashscopeReasoningProfile::AlwaysOn);
        }
        if normalized.contains("qwen-plus")
            || normalized.contains("qwen3")
            || normalized.contains("qwq")
            || normalized.contains("deepseek-r1")
            || normalized.contains("kimi-k2")
            || normalized.contains("k2p")
            || normalized.contains("k2-5")
            || normalized.contains("qvq")
        {
            return Some(DashscopeReasoningProfile::Toggleable);
        }
        None
    }

    pub(super) fn is_dashscope_reasoning_model(&self, model: &ModelId) -> bool {
        self.is_openai_compatible_family()
            && self.is_dashscope_compatible()
            && Self::dashscope_reasoning_profile(model.as_ref()).is_some()
    }

    pub(super) fn assistant_reasoning_field_for_model(
        &self,
        model: &ModelId,
    ) -> Option<&'static str> {
        self.is_dashscope_reasoning_model(model)
            .then_some("reasoning_content")
    }

    pub(super) fn apply_dashscope_reasoning_overrides(
        &self,
        model: &ModelId,
        thinking: Option<&agena_domain::ThinkingRequest>,
        request_override: &mut agena_domain::ModelSpeedModeRequestOverride,
    ) {
        if !self.is_dashscope_compatible() {
            return;
        }

        let Some(profile) = Self::dashscope_reasoning_profile(model.as_ref()) else {
            return;
        };

        match thinking {
            Some(agena_domain::ThinkingRequest::Disabled) => {
                if matches!(profile, DashscopeReasoningProfile::Toggleable) {
                    request_override
                        .body_patch
                        .insert("enable_thinking".to_owned(), serde_json::Value::Bool(false));
                }
                request_override.body_patch.remove("thinking_budget");
            }
            Some(agena_domain::ThinkingRequest::Budget { budget_tokens }) => {
                request_override
                    .body_patch
                    .entry("enable_thinking".to_owned())
                    .or_insert_with(|| serde_json::Value::Bool(true));
                request_override
                    .body_patch
                    .entry("thinking_budget".to_owned())
                    .or_insert_with(|| serde_json::Value::from(*budget_tokens));
            }
            _ => {
                if !request_override.body_patch.contains_key("enable_thinking")
                    && !matches!(profile, DashscopeReasoningProfile::AlwaysOn)
                {
                    request_override
                        .body_patch
                        .insert("enable_thinking".to_owned(), serde_json::Value::Bool(true));
                }
            }
        }
    }

    pub(super) fn backend_key(&self) -> &'static str {
        match self.backend {
            OpenAiResponsesBackend::Api => "api",
            OpenAiResponsesBackend::ChatgptCodex => "chatgpt_codex",
        }
    }

    pub(super) fn unwrap_chat_completion_response(
        payload: OpenAiChatCompletionResponse,
    ) -> ChatCompletionResponse {
        match payload {
            OpenAiChatCompletionResponse::Bare(response) => response,
            OpenAiChatCompletionResponse::Wrapped { data, .. } => data,
        }
    }

    pub(super) fn supports_encrypted_reasoning_include(&self) -> bool {
        matches!(self.backend, OpenAiResponsesBackend::ChatgptCodex)
            || (matches!(self.profile, OpenAiProfile::Standard)
                && !self.is_openai_compatible_family())
            || self.is_official_openai_endpoint()
    }

    pub(super) fn should_require_sse_content_type(&self) -> bool {
        !matches!(self.backend, OpenAiResponsesBackend::ChatgptCodex)
    }

    pub(super) fn is_official_openai_endpoint(&self) -> bool {
        url::Url::parse(self.base_url.as_str())
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|host| host == "api.openai.com" || host.ends_with(".openai.com"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copilot_endpoint_resolution_waits_for_credential_routing_data() {
        let auth_data = std::sync::Arc::new(tokio::sync::Mutex::new(
            serde_json::from_value(serde_json::json!({
                "type": "oauth", "refresh": "fixture-token", "access": "unused-access",
                "expires_at_ms": 0, "enterprise_url": "https://github.example.test/unexpected-path",
            }))
            .unwrap(),
        ));
        let adapter = OpenAiChatCompletionsAdapter::new_managed_with_options(
            "fixture",
            reqwest::Client::new(),
            ManagedCredential::static_value("fixture", "fixture-token"),
            DEFAULT_COPILOT_BASE_URL,
            "gpt-5",
            OpenAiChatCompletionsAdapterOptions {
                profile: OpenAiProfile::GithubCopilot,
                auth_data: Some(auth_data.clone()),
                ..Default::default()
            },
        );
        // An in-flight credential update makes request construction wait for
        // that snapshot. An invalid route still fails before a network send.
        let guard = auth_data.lock().await;
        let send = adapter.send_openai_request(
            super::super::CHAT_COMPLETIONS_ADAPTER_KIND,
            "fixture",
            OpenAiEndpoint::Chat,
            None,
            RequestHeaderContext::none(),
            false,
        );
        tokio::pin!(send);
        assert!(futures_util::poll!(&mut send).is_pending());
        drop(guard);
        let error = send.await.unwrap_err();
        assert!(matches!(error, ProviderError::Config(message)
            if message == "invalid GitHub Copilot enterprise URL"));
    }

    #[test]
    fn codex_model_listing_sets_a_single_client_version() {
        let base = "https://chatgpt.com/backend-api/codex";
        for (query, expected) in [
            ("", "client_version=99.0.0"),
            (
                "?client_version=0.144.4&foo=bar",
                "foo=bar&client_version=99.0.0",
            ),
            (
                "?client_version=0.144.4&foo=bar&client%5Fversion=1.0.0&foo=baz",
                "foo=bar&foo=baz&client_version=99.0.0",
            ),
        ] {
            let transport = OpenAiTransport::new_managed_with_options(
                "codex",
                reqwest::Client::new(),
                ManagedCredential::static_value("test key", "key"),
                base,
                "gpt-5",
                OpenAiResponsesAdapterOptions {
                    backend: OpenAiResponsesBackend::ChatgptCodex,
                    models_url: Some(format!("{base}/models{query}")),
                    ..Default::default()
                }
                .into(),
            );
            assert_eq!(
                transport
                    .endpoint(OpenAiEndpoint::Models(None), None)
                    .unwrap(),
                format!("{base}/models?{expected}")
            );
        }
    }
}
