use super::{
    AnthropicAdapter, AnthropicAdapterOptions, AnthropicProfile, AuthData, CLAUDE_CODE_BETA_TOKEN,
    DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER, DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER,
    DEFAULT_COPILOT_BASE_URL, HashMap, ManagedCredential, ModelId, ProviderClientIdentityProfile,
    ProviderError, normalize_domain, utils,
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
        let id = id.into();
        let base_url = utils::normalize_base_url(base_url.into().as_str());
        let mut extra_headers = HashMap::new();
        let uses_claude_code =
            options.client_identity_profile == ProviderClientIdentityProfile::ClaudeCode;
        if Self::is_bundled_base_url(base_url.as_str()) {
            let beta = if uses_claude_code {
                extra_headers.insert("x-app".to_owned(), "cli".to_owned());
                format!("{CLAUDE_CODE_BETA_TOKEN},{DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER}")
            } else {
                DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER.to_owned()
            };
            extra_headers.insert("anthropic-beta".to_owned(), beta);
        } else if options.profile == AnthropicProfile::GithubCopilot {
            extra_headers.insert(
                "anthropic-beta".to_owned(),
                DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER.to_owned(),
            );
        }
        extra_headers.insert(
            reqwest::header::USER_AGENT.as_str().to_owned(),
            if uses_claude_code {
                options.client_identity.claude_code_api_user_agent()
            } else {
                options.client_identity.agena_user_agent()
            },
        );
        if options.override_beta_header {
            match options
                .extra_beta_header
                .and_then(|header| utils::normalize_optional_text(Some(header)))
            {
                Some(value) => {
                    extra_headers.insert("anthropic-beta".to_owned(), value);
                }
                None => {
                    extra_headers.remove("anthropic-beta");
                }
            }
        }
        for (key, value) in options.extra_headers {
            utils::insert_header_case_insensitive(&mut extra_headers, key, value);
        }

        Self {
            id,
            client,
            api_key: api_key.with_client_identity(options.client_identity.clone()),
            client_identity: options.client_identity,
            client_identity_profile: options.client_identity_profile,
            base_url,
            default_model: ModelId::new(default_model),
            auth_data: options.auth_data,
            auth_header: if options.profile == AnthropicProfile::GithubCopilot {
                "authorization".to_owned()
            } else {
                options.auth_header
            },
            auth_scheme: if options.profile == AnthropicProfile::GithubCopilot {
                Some("Bearer".to_owned())
            } else {
                options.auth_scheme
            },
            models_url: options
                .models_url
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            messages_url: options
                .messages_url
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            profile: options.profile,
            extra_headers,
            eager_input_streaming_override: options.eager_input_streaming_override,
        }
    }

    pub(crate) fn configured_public_copilot_base_url(&self) -> bool {
        self.base_url.trim_end_matches('/') == DEFAULT_COPILOT_BASE_URL
    }

    pub(crate) fn resolved_base_url(&self) -> Result<String, ProviderError> {
        if self.profile != AnthropicProfile::GithubCopilot
            || !self.configured_public_copilot_base_url()
        {
            return Ok(self.base_url.clone());
        }

        let Some(auth_data) = self.auth_data.as_ref() else {
            return Ok(self.base_url.clone());
        };

        let Some(domain) = auth_data
            .try_lock()
            .ok()
            .as_deref()
            .and_then(AuthData::enterprise_url)
            .map(ToOwned::to_owned)
        else {
            return Ok(self.base_url.clone());
        };

        Ok(format!("https://copilot-api.{}", normalize_domain(&domain)))
    }

    pub(crate) fn prompt_cache_base_url(&self) -> String {
        self.resolved_base_url()
            .unwrap_or_else(|_| self.base_url.clone())
    }

    pub(crate) fn models_endpoint(&self) -> Result<String, ProviderError> {
        Ok(self.models_url.clone().unwrap_or_else(|| {
            format!(
                "{}/models",
                self.prompt_cache_base_url().trim_end_matches('/')
            )
        }))
    }

    pub(crate) fn messages_endpoint(&self) -> Result<String, ProviderError> {
        if let Some(endpoint) = self.messages_url.clone() {
            return Ok(endpoint);
        }

        let base = self.resolved_base_url()?;
        Ok(match self.profile {
            AnthropicProfile::Standard => format!("{}/messages", base.trim_end_matches('/')),
            AnthropicProfile::GithubCopilot => {
                format!("{}/v1/messages", base.trim_end_matches('/'))
            }
        })
    }
}
