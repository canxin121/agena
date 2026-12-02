use agena_domain::AGENA_USER_AGENT;

use super::{
    ANTHROPIC_VERSION, AnthropicAdapter, AnthropicAdapterOptions, AnthropicProfile, Arc,
    BETA_HEADER, BTreeMap, DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER,
    DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER, DEFAULT_COPILOT_BASE_URL, ManagedCredential, ModelId,
    ProviderError, utils,
};

impl AnthropicAdapter {
    pub fn new_managed_with_options(
        id: impl Into<String>,
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: AnthropicAdapterOptions,
    ) -> Self {
        let base_url = utils::normalize_base_url(base_url.into().as_str());
        let (auth_header, auth_scheme) = match options.profile {
            AnthropicProfile::Standard => (
                options.auth_header.to_ascii_lowercase(),
                options.auth_scheme,
            ),
            AnthropicProfile::GithubCopilot => {
                ("authorization".to_owned(), Some("Bearer".to_owned()))
            }
        };
        let mut extra_headers = BTreeMap::from([
            ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
            ("user-agent".to_owned(), AGENA_USER_AGENT.to_owned()),
        ]);
        if options.profile == AnthropicProfile::GithubCopilot {
            extra_headers.insert("openai-intent".to_owned(), "conversation-edits".to_owned());
        }
        let extra_beta = utils::normalize_optional_text(options.extra_beta_header);
        if !options.override_beta_header || extra_beta.is_some() {
            if options.profile == AnthropicProfile::GithubCopilot {
                add_beta_tokens(&mut extra_headers, DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER);
            } else if Self::is_bundled_base_url(&base_url) {
                add_beta_tokens(&mut extra_headers, DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER);
            }
        }
        if let Some(beta) = extra_beta {
            add_beta_tokens(&mut extra_headers, &beta);
        }
        merge_headers(
            &mut extra_headers,
            options.extra_headers.into_iter().collect(),
            &auth_header,
        );

        Self {
            id: id.into(),
            client,
            api_key,
            base_url,
            default_model: ModelId::new(default_model),
            auth_data: options.auth_data,
            auth_header,
            auth_scheme,
            models_url: utils::normalize_optional_text(options.models_url),
            messages_url: utils::normalize_optional_text(options.messages_url),
            profile: options.profile,
            extra_headers,
            eager_input_streaming_override: options.eager_input_streaming_override,
            discovered_capabilities: Arc::default(),
        }
    }

    pub(super) fn uses_credential_endpoint(&self, override_url: Option<&str>) -> bool {
        override_url.is_none()
            && self.profile == AnthropicProfile::GithubCopilot
            && self.auth_data.is_some()
            && url::Url::parse(&self.base_url).is_ok_and(|url| {
                &url[..url::Position::BeforePath] == DEFAULT_COPILOT_BASE_URL && url.path() == "/"
            })
    }

    pub(super) fn models_endpoint(&self) -> Result<String, ProviderError> {
        match &self.models_url {
            Some(endpoint) => Ok(endpoint.clone()),
            None => utils::append_provider_url_path(&self.base_url, "models"),
        }
    }

    pub(super) fn messages_endpoint(&self) -> Result<String, ProviderError> {
        if let Some(endpoint) = &self.messages_url {
            return Ok(endpoint.clone());
        }

        let path = match self.profile {
            AnthropicProfile::Standard => "messages",
            AnthropicProfile::GithubCopilot => "v1/messages",
        };
        utils::append_provider_url_path(&self.base_url, path)
    }
}

pub(super) fn merge_headers(
    headers: &mut BTreeMap<String, String>,
    extra: BTreeMap<String, String>,
    credential_header: &str,
) {
    for (name, value) in extra {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            name if name == credential_header || name == "anthropic-version" => {}
            BETA_HEADER => add_beta_tokens(headers, &value),
            _ => {
                headers.insert(name, value);
            }
        }
    }
}

pub(super) fn add_beta_tokens(headers: &mut BTreeMap<String, String>, additional: &str) {
    let mut tokens = Vec::<&str>::new();
    let existing = headers.get(BETA_HEADER).map_or("", String::as_str);
    for token in existing
        .split(',')
        .chain(additional.split(','))
        .map(str::trim)
    {
        if !token.is_empty() && !tokens.iter().any(|known| known.eq_ignore_ascii_case(token)) {
            tokens.push(token);
        }
    }
    if !tokens.is_empty() {
        headers.insert(BETA_HEADER.to_owned(), tokens.join(","));
    }
}

pub(super) fn has_beta(headers: &BTreeMap<String, String>, beta: &str) -> bool {
    headers.get(BETA_HEADER).is_some_and(|tokens| {
        tokens
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case(beta))
    })
}
