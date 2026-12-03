use super::{
    CHATGPT_CODEX_MODELS_CLIENT_VERSION, CapabilityFamily, DashscopeReasoningProfile,
    ManagedCredential, ModelId, OpenAiChatCompletionResponse, OpenAiChatCompletionsAdapter,
    OpenAiChatCompletionsAdapterOptions, OpenAiProfile, OpenAiResponsesAdapter,
    OpenAiResponsesAdapterOptions, OpenAiResponsesBackend, OpenAiTransport, OpenAiTransportOptions,
    ProviderError, RequestHeaderContext, utils,
};
use crate::provider::{authenticated, chat_wire::ChatCompletionResponse};
use agena_domain::{AGENA_CLIENT_NAME, AGENA_USER_AGENT};
use agena_provider::{ModelListFormat, PromptCacheMode, TokenLimitField};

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
            protocol_path: options.protocol_path,
            rules: options.rules,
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
            protocol_path: options.protocol_path,
            rules: options.rules,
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
        let mut extra_headers = std::collections::HashMap::new();
        for (name, value) in options
            .rules
            .static_headers
            .iter()
            .chain(&options.extra_headers)
        {
            utils::insert_header_case_insensitive(&mut extra_headers, name, value);
        }
        let mut transport = Self {
            id,
            client,
            api_key,
            base_url: utils::normalize_base_url(base_url.into().as_str()),
            default_model: ModelId::new(default_model),
            backend: options.backend,
            protocol_path: options.protocol_path,
            rules: options.rules,
            profile: options.profile,
            models_url: options
                .models_url
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            auth_header: options.auth_header,
            auth_scheme: options.auth_scheme,
            capability_family: options.capability_family,
            extra_headers,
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

    fn list_models_endpoint(&self, base_url: &str, dynamic: bool) -> Result<String, ProviderError> {
        let endpoint = match self.models_url.as_ref().filter(|_| !dynamic) {
            Some(endpoint) => endpoint.clone(),
            None => utils::append_provider_url_path(base_url, "models")?,
        };
        let mut endpoint = url::Url::parse(&endpoint)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
            .ok_or_else(|| ProviderError::Config("invalid model discovery endpoint".into()))?;
        endpoint.set_fragment(None);
        if self.rules.model_list_format.map_or(
            self.backend == OpenAiResponsesBackend::ChatgptCodex,
            |format| format == ModelListFormat::CodexModels,
        ) {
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
        endpoint_override: Option<&str>,
    ) -> Result<String, ProviderError> {
        let base_url =
            authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
        match target {
            OpenAiEndpoint::Models(page) => {
                let initial = self.list_models_endpoint(&base_url, endpoint_override.is_some())?;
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

    pub(super) async fn send_openai_request(
        &self,
        adapter_kind: &'static str,
        operation: &str,
        target: OpenAiEndpoint<'_>,
        body: Option<&utils::PreparedJsonBody>,
        context: RequestHeaderContext<'_>,
        stream: bool,
    ) -> Result<(reqwest::Response, String), ProviderError> {
        let protected = [
            self.auth_header.as_str(),
            "chatgpt-account-id",
            "x-openai-fedramp",
        ];
        let mut sent_endpoint = String::new();
        let response = authenticated::send(
            &self.id,
            &self.api_key,
            authenticated::KeyPlacement::Header(&self.auth_header, self.auth_scheme.as_deref()),
            &protected,
            |endpoint_override| {
                let endpoint = self.endpoint(target, endpoint_override)?;
                let mut headers = self.resolved_headers(context);
                let (method, request) = if let Some(body) = body {
                    utils::insert_header_case_insensitive(
                        &mut headers,
                        "content-type",
                        "application/json",
                    );
                    ("POST", self.client.post(&endpoint).body(body.bytes()))
                } else {
                    ("GET", self.client.get(&endpoint))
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
                    &endpoint,
                    &headers,
                    body,
                    &protected,
                );
                sent_endpoint = endpoint;
                Ok(utils::apply_resolved_request_headers(
                    request,
                    &headers.into_iter().collect(),
                ))
            },
        )
        .await?;
        Ok((response, sent_endpoint))
    }

    pub(super) fn force_stream(&self) -> bool {
        self.rules
            .force_stream
            .unwrap_or(self.backend == OpenAiResponsesBackend::ChatgptCodex)
    }

    pub(super) fn require_instructions(&self) -> bool {
        self.rules
            .require_instructions
            .unwrap_or(self.backend == OpenAiResponsesBackend::ChatgptCodex)
    }

    pub(super) fn supports_compact(&self) -> bool {
        self.rules.supports_compact.unwrap_or(
            self.backend == OpenAiResponsesBackend::Api
                && self.profile == OpenAiProfile::Standard
                && !self.is_openai_compatible_family(),
        )
    }

    pub(super) fn copilot_model_list(&self) -> bool {
        self.rules
            .model_list_format
            .map_or(self.profile == OpenAiProfile::GithubCopilot, |format| {
                format == ModelListFormat::CopilotFiltered
            })
    }

    pub(super) fn uses_copilot_cache_control(&self) -> bool {
        match self.rules.prompt_cache_mode {
            None | Some(PromptCacheMode::Auto) => self.profile == OpenAiProfile::GithubCopilot,
            Some(mode) => mode == PromptCacheMode::CopilotCacheControl,
        }
    }

    pub(super) fn prepare_body(
        &self,
        body: &impl serde::Serialize,
        patch: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<utils::PreparedJsonBody, ProviderError> {
        if self.rules.strip_fields.is_empty() && self.rules.token_limit_field.is_none() {
            return utils::prepare_request_body_sync(body, patch);
        }
        let mut value = utils::serialize_request_body_with_patch(body, patch)?;
        if let Some(fields) = value.as_object_mut() {
            if let Some(token_limit) = self.rules.token_limit_field {
                let key = match token_limit {
                    TokenLimitField::MaxCompletionTokens => "max_completion_tokens",
                    TokenLimitField::MaxTokens => "max_tokens",
                };
                let mut limit = fields.remove(key);
                for other in ["max_output_tokens", "max_tokens", "max_completion_tokens"] {
                    if other != key {
                        let fallback = fields.remove(other);
                        limit = limit.or(fallback);
                    }
                }
                if let Some(limit) = limit {
                    fields.insert(key.into(), limit);
                }
            }
            for key in &self.rules.strip_fields {
                fields.remove(key);
            }
        }
        utils::prepare_request_body_sync(&value, &Default::default())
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
        if let Some(mode) = self
            .rules
            .prompt_cache_mode
            .filter(|mode| *mode != PromptCacheMode::Auto)
        {
            return mode == PromptCacheMode::BodyKey;
        }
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
        if let Some(include) = self.rules.include_stream_usage {
            return include;
        }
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
        if self
            .rules
            .prompt_cache_mode
            .is_some_and(|mode| mode != PromptCacheMode::Auto)
        {
            return false;
        }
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
                crate::test_support::api_key("key"),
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
