use crate::provider::authenticated;
use agena_domain::AGENA_USER_AGENT;

use super::{
    ANTHROPIC_VERSION, AnthropicAdapter, AnthropicAdapterOptions, AnthropicProfile, Arc,
    BETA_HEADER, BTreeMap, DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER,
    DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER, ManagedCredential, ModelId, ProviderError, utils,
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
        let auth_header = options.auth_header.to_ascii_lowercase();
        let auth_scheme = options.auth_scheme;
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
        for (name, value) in &options.rules.static_headers {
            extra_headers.insert(name.to_ascii_lowercase(), value.clone());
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
            protocol_path: options.protocol_path,
            rules: options.rules,
            capability_family: options.capability_family,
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

    pub(super) fn models_endpoint(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<String, ProviderError> {
        if endpoint_override.is_none()
            && let Some(endpoint) = &self.models_url
        {
            return Ok(endpoint.clone());
        }
        let base =
            authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
        utils::append_provider_url_path(&base, "models")
    }

    pub(super) fn messages_endpoint(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<String, ProviderError> {
        if endpoint_override.is_none()
            && let Some(endpoint) = &self.messages_url
        {
            return Ok(endpoint.clone());
        }

        let base =
            authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
        let path = if self.profile == AnthropicProfile::GithubCopilot
            && url::Url::parse(&base).is_ok_and(|url| url.path().trim_matches('/').is_empty())
        {
            "v1/messages"
        } else {
            "messages"
        };
        utils::append_provider_url_path(&base, path)
    }

    pub(super) fn inline_only(&self) -> bool {
        self.rules
            .inline_media_only
            .unwrap_or(self.profile == AnthropicProfile::GithubCopilot)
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
