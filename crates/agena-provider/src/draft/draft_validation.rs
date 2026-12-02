//! Draft validation and protocol request construction without persistence.

use anyhow::{Result, anyhow};

use super::ProviderConfigDraft;
use super::{
    CLINE_API_MODELS_URL, ProviderDraftAdapterIdentityEdit, ProviderDraftAuthKind,
    ProviderStudioSaveField, ProviderStudioSaveValidationError,
};
use super::{credential_issuer_label, optional_non_empty, supported_provider_draft_adapter_list};
use crate::{
    DraftHttpProviderAdapterModelsRequest, DraftProviderAdapterModelsRequest,
    OpenAiResponsesBackendConfig, ProviderApiKeySource, ProviderCapabilityFamilyConfig,
    ProviderDraftModelListingRequest, ProviderProtocolPaths, is_valid_user_agent,
    supported_client_identities_for_adapter,
};
use std::hash::{DefaultHasher, Hash, Hasher};

impl ProviderConfigDraft {
    pub fn validate_adapter_identity_edit(
        &self,
        adapter_id: &str,
        edit: &ProviderDraftAdapterIdentityEdit,
        backend: Option<OpenAiResponsesBackendConfig>,
        capability_family: Option<ProviderCapabilityFamilyConfig>,
    ) -> std::result::Result<(), ProviderStudioSaveValidationError> {
        let supported = supported_client_identities_for_adapter(
            adapter_id,
            self.auth_kind.credential_issuer(),
            backend,
            capability_family,
        );
        if supported.is_empty() || !self.auth_kind.supports_adapter(adapter_id) {
            return Err(
                ProviderStudioSaveValidationError::UnsupportedAdapterIdentity {
                    adapter_id: adapter_id.to_owned(),
                },
            );
        }
        match edit {
            ProviderDraftAdapterIdentityEdit::Preset { profile }
                if !supported.contains(profile) =>
            {
                Err(
                    ProviderStudioSaveValidationError::UnsupportedClientIdentity {
                        adapter_id: adapter_id.to_owned(),
                        profile: *profile,
                    },
                )
            }
            ProviderDraftAdapterIdentityEdit::Custom { user_agent }
                if !is_valid_user_agent(user_agent.trim()) =>
            {
                Err(ProviderStudioSaveValidationError::InvalidUserAgent {
                    adapter_id: adapter_id.to_owned(),
                })
            }
            _ => Ok(()),
        }
    }

    fn validate_for_adapters(
        &self,
        adapter_ids: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let incompatible = adapter_ids
            .iter()
            .filter(|adapter_id| !self.auth_kind.supports_adapter(adapter_id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !incompatible.is_empty() {
            return Err(anyhow!(
                "auth {} does not support adapter(s): {}; expected one of {}",
                self.auth_kind.label(),
                incompatible.join(", "),
                supported_provider_draft_adapter_list(&self.auth_kind),
            ));
        }

        match self.auth_kind {
            ProviderDraftAuthKind::Unset => {
                return Err(anyhow!("provider auth_mode is required"));
            }
            ProviderDraftAuthKind::None => {}
            ProviderDraftAuthKind::ApiPending => {
                return Err(anyhow!("api auth requires auth_subtype"));
            }
            ProviderDraftAuthKind::Api => {
                let requires_base_url = adapter_ids.iter().any(|adapter_id| {
                    self.auth_kind
                        .adapter_rule(adapter_id.as_str())
                        .map(|rule| rule.requires_base_url)
                        .unwrap_or(false)
                });
                if requires_base_url && optional_non_empty(self.auth.base_url.as_str()).is_none() {
                    return Err(anyhow!(
                        "api auth requires base_url when using OpenAI protocol, Anthropic, or Gemini adapters"
                    ));
                }
            }
            ProviderDraftAuthKind::ClineApi => {}
            ProviderDraftAuthKind::Gitlab => {
                if self.secret_source_overlay().is_none() {
                    return Err(anyhow!("gitlab_api auth requires an api key source"));
                }
            }
            ProviderDraftAuthKind::Credential(None) => {
                return Err(anyhow!("credential auth requires credential_issuer"));
            }
            ProviderDraftAuthKind::Credential(Some(issuer)) => {
                if issuer.uses_http_endpoint()
                    && optional_non_empty(self.auth.base_url.as_str()).is_none()
                {
                    return Err(anyhow!(
                        "credential issuer `{}` requires base_url",
                        credential_issuer_label(issuer)
                    ));
                }
                if issuer.requires_service_key_env()
                    && optional_non_empty(self.auth.service_key_env.as_str()).is_none()
                {
                    return Err(anyhow!(
                        "credential issuer `{}` requires service_key_env",
                        credential_issuer_label(issuer)
                    ));
                }
            }
            ProviderDraftAuthKind::BedrockSigv4 => {
                let has_access_key_id =
                    optional_non_empty(self.auth.access_key_id.as_str()).is_some();
                let has_secret_access_key =
                    optional_non_empty(self.auth.secret_access_key.as_str()).is_some();
                if has_access_key_id ^ has_secret_access_key {
                    return Err(anyhow!(
                        "bedrock_sigv4 requires access_key_id and secret_access_key together"
                    ));
                }
            }
        }

        Ok(())
    }

    pub fn validate_for_adapters_for_save(
        &self,
        adapter_ids: &std::collections::BTreeSet<String>,
    ) -> std::result::Result<(), ProviderStudioSaveValidationError> {
        let incompatible = adapter_ids
            .iter()
            .filter(|adapter_id| !self.auth_kind.supports_adapter(adapter_id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !incompatible.is_empty() {
            return Err(ProviderStudioSaveValidationError::UnsupportedAdapters {
                auth_kind: self.auth_kind.clone(),
                adapters: incompatible,
                supported: supported_provider_draft_adapter_list(&self.auth_kind),
            });
        }

        match self.auth_kind {
            ProviderDraftAuthKind::Unset => {
                return Err(ProviderStudioSaveValidationError::FieldRequired(
                    ProviderStudioSaveField::AuthMode,
                ));
            }
            ProviderDraftAuthKind::None => {}
            ProviderDraftAuthKind::ApiPending => {
                return Err(ProviderStudioSaveValidationError::FieldRequired(
                    ProviderStudioSaveField::AuthSubtype,
                ));
            }
            ProviderDraftAuthKind::Api => {
                let requires_base_url = adapter_ids.iter().any(|adapter_id| {
                    self.auth_kind
                        .adapter_rule(adapter_id.as_str())
                        .map(|rule| rule.requires_base_url)
                        .unwrap_or(false)
                });
                if requires_base_url && optional_non_empty(self.auth.base_url.as_str()).is_none() {
                    return Err(ProviderStudioSaveValidationError::ApiBaseUrlRequired);
                }
            }
            ProviderDraftAuthKind::ClineApi => {}
            ProviderDraftAuthKind::Gitlab => {
                if self.secret_source_overlay().is_none() {
                    return Err(ProviderStudioSaveValidationError::GitlabApiKeyOrEnvRequired);
                }
            }
            ProviderDraftAuthKind::Credential(None) => {
                return Err(ProviderStudioSaveValidationError::FieldRequired(
                    ProviderStudioSaveField::CredentialIssuer,
                ));
            }
            ProviderDraftAuthKind::Credential(Some(issuer)) => {
                if issuer.uses_http_endpoint()
                    && optional_non_empty(self.auth.base_url.as_str()).is_none()
                {
                    return Err(
                        ProviderStudioSaveValidationError::CredentialBaseUrlRequired { issuer },
                    );
                }
                if issuer.requires_service_key_env()
                    && optional_non_empty(self.auth.service_key_env.as_str()).is_none()
                {
                    return Err(
                        ProviderStudioSaveValidationError::CredentialServiceKeyEnvRequired {
                            issuer,
                        },
                    );
                }
            }
            ProviderDraftAuthKind::BedrockSigv4 => {
                let has_access_key_id =
                    optional_non_empty(self.auth.access_key_id.as_str()).is_some();
                let has_secret_access_key =
                    optional_non_empty(self.auth.secret_access_key.as_str()).is_some();
                if has_access_key_id ^ has_secret_access_key {
                    return Err(ProviderStudioSaveValidationError::BedrockKeyPairRequired);
                }
            }
        }

        Ok(())
    }

    pub fn validate_listing_request(&self, adapter_ids: &[String]) -> Result<()> {
        let selected = adapter_ids
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(anyhow!(
                "draft adapter model listing requires at least one explicit adapter"
            ));
        }
        let unsupported = selected
            .iter()
            .filter(|adapter_id| {
                self.auth_kind
                    .adapter_rule(adapter_id)
                    .map(|rule| !rule.supports_draft_model_listing)
                    .unwrap_or(true)
            })
            .copied()
            .collect::<Vec<_>>();
        if !unsupported.is_empty() {
            return Err(anyhow!(
                "draft adapter model listing only supports adapters with live model discovery for the current auth; unsupported: {}",
                unsupported.join(", ")
            ));
        }
        self.validate_for_adapters(
            &selected
                .into_iter()
                .map(ToOwned::to_owned)
                .collect::<std::collections::BTreeSet<_>>(),
        )
    }

    pub fn build_listing_request(
        &self,
        adapter_ids: &[String],
    ) -> Result<ProviderDraftModelListingRequest> {
        if !self.auth_kind.supports_draft_model_listing() {
            return Err(anyhow!(
                "draft adapter model listing requires an auth/adapter combination with live model discovery; current auth is {}",
                self.auth_kind.label()
            ));
        }
        self.validate_listing_request(adapter_ids)?;
        let mut adapter_identities = std::collections::BTreeMap::new();
        for adapter_id in adapter_ids.iter().map(|id| id.trim()) {
            if let Some(edit) = self.adapter_identities.get(adapter_id) {
                if edit
                    .settings()
                    .1
                    .is_some_and(|value| !is_valid_user_agent(value))
                {
                    return Err(anyhow!(
                        "invalid custom User-Agent for adapter `{adapter_id}`"
                    ));
                }
                adapter_identities.insert(adapter_id.to_owned(), edit.clone());
            }
        }
        let provider_id = Some(self.provider_id.clone());
        let api_key = || match (
            self.secret_source_inline_value(),
            self.secret_source_env_value(),
        ) {
            (Some(value), _) => Some(ProviderApiKeySource::Inline(value.to_owned())),
            (_, Some(value)) => Some(ProviderApiKeySource::Environment(value.to_owned())),
            (None, None) => None,
        };
        let protocol_paths = ProviderProtocolPaths::default;
        let listing = match self.auth_kind {
            ProviderDraftAuthKind::None => DraftProviderAdapterModelsRequest::None {
                provider_id,
                adapter_ids: adapter_ids.to_vec(),
            },
            ProviderDraftAuthKind::ApiPending => unreachable!("validated auth subtype first"),
            ProviderDraftAuthKind::Api => {
                DraftProviderAdapterModelsRequest::Http(DraftHttpProviderAdapterModelsRequest {
                    provider_id,
                    base_url: self.auth.base_url.clone(),
                    protocol_paths: protocol_paths(),
                    api_key: api_key(),
                    adapter_ids: adapter_ids.to_vec(),
                })
            }
            ProviderDraftAuthKind::ClineApi => DraftProviderAdapterModelsRequest::ClineApi {
                provider_id,
                api_key: api_key(),
                adapter_ids: adapter_ids.to_vec(),
                models_url: Some(CLINE_API_MODELS_URL.to_owned()),
            },
            ProviderDraftAuthKind::Gitlab => DraftProviderAdapterModelsRequest::Gitlab {
                provider_id,
                api_key: api_key(),
                adapter_ids: adapter_ids.to_vec(),
            },
            ProviderDraftAuthKind::Credential(Some(issuer)) => {
                let credential = self.credential_auth_data_for_listing(issuer)?;
                DraftProviderAdapterModelsRequest::Credential {
                    provider_id,
                    issuer,
                    credential: credential.map(Box::new),
                    base_url: Some(self.auth.base_url.clone()),
                    protocol_paths: protocol_paths(),
                    service_key_env: Some(self.auth.service_key_env.clone()),
                    instance_url: Some(self.auth.instance_url.clone()),
                    adapter_ids: adapter_ids.to_vec(),
                }
            }
            ProviderDraftAuthKind::BedrockSigv4 => {
                DraftProviderAdapterModelsRequest::BedrockSigv4 {
                    provider_id,
                    base_url: Some(self.auth.base_url.clone()),
                    region: Some(self.auth.region.clone()),
                    profile: Some(self.auth.profile.clone()),
                    access_key_id: Some(self.auth.access_key_id.clone()),
                    secret_access_key: Some(self.auth.secret_access_key.clone()),
                    session_token: Some(self.auth.session_token.clone()),
                    adapter_ids: adapter_ids.to_vec(),
                }
            }
            ProviderDraftAuthKind::Unset | ProviderDraftAuthKind::Credential(None) => {
                unreachable!("listing guard ensures only supported draft auth kinds reach here")
            }
        };
        Ok(ProviderDraftModelListingRequest {
            listing,
            source_provider_id: self
                .source_provider_id
                .as_deref()
                .and_then(optional_non_empty)
                .map(ToOwned::to_owned),
            adapter_identities,
        })
    }

    pub fn request_fingerprint(&self, adapter_ids: &[String]) -> String {
        let mut hasher = DefaultHasher::new();
        self.source_provider_id
            .as_deref()
            .unwrap_or("<new>")
            .trim()
            .hash(&mut hasher);
        self.provider_id.trim().hash(&mut hasher);
        self.auth_kind.label().hash(&mut hasher);
        self.auth.base_url.trim().hash(&mut hasher);
        self.auth.instance_url.trim().hash(&mut hasher);
        self.auth.secret_source_kind.token().hash(&mut hasher);
        self.auth.secret_source_value.trim().hash(&mut hasher);
        self.auth.credential_issuer.trim().hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .login_kind
            .token()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .redirect_uri
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .callback_url
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .tokens
            .refresh_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .tokens
            .access_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .tokens
            .expires_at_ms
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .openai_chatgpt
            .account_id
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .github_copilot
            .enterprise_domain
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .github_copilot
            .tokens
            .refresh_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .github_copilot
            .tokens
            .access_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .github_copilot
            .tokens
            .expires_at_ms
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .gitlab
            .redirect_uri
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .gitlab
            .callback_url
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .gitlab
            .tokens
            .refresh_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .gitlab
            .tokens
            .access_token
            .trim()
            .hash(&mut hasher);
        self.credential_drafts
            .gitlab
            .tokens
            .expires_at_ms
            .trim()
            .hash(&mut hasher);
        self.auth.region.trim().hash(&mut hasher);
        self.auth.profile.trim().hash(&mut hasher);
        self.auth.access_key_id.trim().hash(&mut hasher);
        self.auth.secret_access_key.trim().hash(&mut hasher);
        self.auth.session_token.trim().hash(&mut hasher);
        self.auth.service_key_env.trim().hash(&mut hasher);
        let mut normalized_adapter_ids = adapter_ids
            .iter()
            .map(|adapter_id| adapter_id.trim())
            .filter(|adapter_id| !adapter_id.is_empty())
            .collect::<Vec<_>>();
        normalized_adapter_ids.sort_unstable();
        normalized_adapter_ids.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CredentialIssuer, ProviderClientIdentityProfile};

    #[test]
    fn model_listing_carries_source_id_and_edits_for_the_requested_adapters() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.source_provider_id = Some("  existing-relay  ".to_owned());
        draft.provider_id = "renamed-relay".to_owned();
        draft.auth_kind = ProviderDraftAuthKind::Api;
        draft.auth.base_url = "http://127.0.0.1:12345".to_owned();
        let edit = ProviderDraftAdapterIdentityEdit::Custom {
            user_agent: " staged-agent/2 ".to_owned(),
        };
        draft.adapter_identities = [
            ("openai_responses".to_owned(), edit.clone()),
            (
                "anthropic".to_owned(),
                ProviderDraftAdapterIdentityEdit::Default,
            ),
        ]
        .into();
        let requested = ["openai_responses".to_owned()];
        let request = draft.build_listing_request(&requested).unwrap();
        assert_eq!(
            request.source_provider_id.as_deref(),
            Some("existing-relay")
        );
        assert_eq!(
            request.adapter_identities,
            [("openai_responses".to_owned(), edit)].into()
        );
        assert!(
            matches!(request.listing, DraftProviderAdapterModelsRequest::Http(auth)
            if auth.provider_id.as_deref() == Some("renamed-relay"))
        );

        draft.adapter_identities.insert(
            "openai_responses".to_owned(),
            ProviderDraftAdapterIdentityEdit::Custom {
                user_agent: "agent\r\nx-extra-header: value".to_owned(),
            },
        );
        assert!(draft.build_listing_request(&requested).is_err());
    }

    #[test]
    fn draft_identity_errors_identify_the_adapter_and_field() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.auth_kind = ProviderDraftAuthKind::Credential(Some(CredentialIssuer::OpenaiChatgpt));
        let adapter_id = "openai_responses";
        let validate = |edit: &ProviderDraftAdapterIdentityEdit| {
            draft.validate_adapter_identity_edit(adapter_id, edit, None, None)
        };

        let unsupported = validate(&ProviderDraftAdapterIdentityEdit::Preset {
            profile: ProviderClientIdentityProfile::Agena,
        })
        .unwrap_err()
        .problem();
        assert_eq!(unsupported.code, "unsupported_client_identity");
        assert_eq!(unsupported.field, "client_identity");
        assert_eq!(unsupported.adapter_id.as_deref(), Some(adapter_id));
        assert!(
            validate(&ProviderDraftAdapterIdentityEdit::Preset {
                profile: ProviderClientIdentityProfile::Codex,
            })
            .is_ok()
        );

        for user_agent in [" \t ", "agent/1\r\nX-Test: injected", "agent/1\u{7f}"] {
            let invalid = validate(&ProviderDraftAdapterIdentityEdit::Custom {
                user_agent: user_agent.to_owned(),
            })
            .unwrap_err()
            .problem();
            assert_eq!(invalid.code, "invalid_user_agent");
            assert_eq!(invalid.field, "user_agent");
            assert_eq!(invalid.adapter_id.as_deref(), Some(adapter_id));
        }
        assert!(
            validate(&ProviderDraftAdapterIdentityEdit::Custom {
                user_agent: " agent/2\ttest ".to_owned(),
            })
            .is_ok()
        );
    }
}
