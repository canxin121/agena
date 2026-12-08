//! Draft validation and model-list request construction.

use agena_plugin_contracts::SettingsValueError;
use serde_json::Value;
use thiserror::Error;
use url::Url;

use super::{DraftProviderModelListingRequest, ProviderAdapterDraft, ProviderConfigDraft};
use crate::{
    AuthMethodDescriptor, AuthMethodId, adapter_supports_user_agent, auth_abi::public_auth_config,
    is_valid_user_agent,
};

/// Validation errors returned when checking a `ProviderConfigDraft` or building a listing request.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderDraftValidationError {
    /// The target provider identifier is empty or contains disallowed characters.
    #[error("provider ID must be nonempty and contain no slash or control character")]
    InvalidProviderId,
    /// The source provider identifier is empty or contains disallowed characters.
    #[error("source provider ID must be nonempty and contain no slash or control character")]
    InvalidSourceProviderId,
    /// The endpoint base URL is not a valid absolute HTTP/HTTPS URL without userinfo.
    #[error("provider endpoint base URL must be an absolute HTTP or HTTPS URL without user info")]
    InvalidBaseUrl,
    /// The supplied `AuthMethodDescriptor` does not match the draft's auth method ID.
    #[error("auth descriptor for {descriptor} cannot validate method {method}")]
    AuthMethodMismatch {
        method: AuthMethodId,
        descriptor: AuthMethodId,
    },
    /// Non-secret auth configuration contains secret-like keys or values.
    #[error("{}", public_auth_config::SECRET_CONFIG_MESSAGE)]
    SensitiveAuthConfig,
    /// Auth configuration failed schema validation against the method descriptor.
    #[error("invalid auth config: {0}")]
    InvalidAuthConfig(#[from] SettingsValueError),
    /// An adapter identifier is empty, untrimmed, or contains disallowed characters.
    #[error("adapter ID must be nonempty and contain no slash or control character")]
    InvalidAdapterId,
    /// The selected auth method does not support the specified adapter protocol.
    #[error("auth method {method} does not support adapter {adapter_id}")]
    UnsupportedProtocol {
        method: AuthMethodId,
        adapter_id: String,
    },
    /// The adapter does not support overriding the `User-Agent` header.
    #[error("adapter {adapter_id} does not support a custom User-Agent")]
    UnsupportedAdapterUserAgent { adapter_id: String },
    /// The custom `User-Agent` value is empty or contains non-printable ASCII characters.
    #[error("adapter {adapter_id} requires a nonempty User-Agent with printable ASCII or tabs")]
    InvalidUserAgent { adapter_id: String },
    /// No adapter IDs were supplied when constructing a draft model-listing request.
    #[error("draft model listing requires at least one explicit adapter")]
    NoAdaptersSelected,
}

/// Validates a `ProviderConfigDraft` and all of its staged adapters against an optional auth descriptor.
pub fn validate_provider_draft(
    draft: &ProviderConfigDraft,
    auth_method: Option<&AuthMethodDescriptor>,
) -> Result<(), ProviderDraftValidationError> {
    validate_provider_settings(draft, auth_method)?;
    for (adapter_id, adapter) in &draft.adapters {
        validate_adapter(adapter_id, Some(adapter), auth_method)?;
    }
    Ok(())
}

impl ProviderConfigDraft {
    /// Validates the draft and constructs a `DraftProviderModelListingRequest` for the chosen adapters.
    pub fn build_listing_request(
        &self,
        adapter_ids: &[String],
        auth_method: Option<&AuthMethodDescriptor>,
    ) -> Result<DraftProviderModelListingRequest, ProviderDraftValidationError> {
        validate_provider_settings(self, auth_method)?;
        let adapter_ids = adapter_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if adapter_ids.is_empty() {
            return Err(ProviderDraftValidationError::NoAdaptersSelected);
        }

        let mut adapters = std::collections::BTreeMap::new();
        for adapter_id in &adapter_ids {
            let adapter = self.adapters.get(adapter_id);
            validate_adapter(adapter_id, adapter, auth_method)?;
            if let Some(adapter) = adapter {
                adapters.insert(adapter_id.clone(), adapter.clone());
            }
        }
        Ok(DraftProviderModelListingRequest {
            provider_id: self.provider_id.trim().to_owned(),
            source_provider_id: self
                .source_provider_id
                .as_deref()
                .map(str::trim)
                .map(str::to_owned),
            endpoint: self.endpoint.clone(),
            auth: self.auth.clone(),
            dialect: self.dialect.clone(),
            network: self.network,
            adapter_ids,
            adapters,
        })
    }
}

fn validate_provider_settings(
    draft: &ProviderConfigDraft,
    auth_method: Option<&AuthMethodDescriptor>,
) -> Result<(), ProviderDraftValidationError> {
    if !valid_route_segment(draft.provider_id.trim()) {
        return Err(ProviderDraftValidationError::InvalidProviderId);
    }
    if draft
        .source_provider_id
        .as_deref()
        .is_some_and(|id| !valid_route_segment(id.trim()))
    {
        return Err(ProviderDraftValidationError::InvalidSourceProviderId);
    }
    if draft
        .endpoint
        .base_url
        .as_deref()
        .is_some_and(|url| !valid_base_url(url))
    {
        return Err(ProviderDraftValidationError::InvalidBaseUrl);
    }
    if public_auth_config::contains_secrets(&draft.auth.config) {
        return Err(ProviderDraftValidationError::SensitiveAuthConfig);
    }
    if let Some(descriptor) = auth_method {
        if draft.auth.method != descriptor.id {
            return Err(ProviderDraftValidationError::AuthMethodMismatch {
                method: draft.auth.method.clone(),
                descriptor: descriptor.id.clone(),
            });
        }
        let config = Value::Object(draft.auth.config.clone().into_iter().collect());
        descriptor.config_schema.validate_value(&config)?;
    }
    Ok(())
}

fn valid_route_segment(value: &str) -> bool {
    !value.is_empty() && !value.contains('/') && !value.chars().any(char::is_control)
}

fn valid_base_url(value: &str) -> bool {
    let Some((_, authority)) = value.split_once("://") else {
        return false;
    };
    !authority.starts_with('/')
        && !value.contains('\\')
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        && Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

pub(super) fn validate_adapter(
    adapter_id: &str,
    adapter: Option<&ProviderAdapterDraft>,
    auth_method: Option<&AuthMethodDescriptor>,
) -> Result<(), ProviderDraftValidationError> {
    if adapter_id.trim() != adapter_id || !valid_route_segment(adapter_id) {
        return Err(ProviderDraftValidationError::InvalidAdapterId);
    }
    if let Some(method) = auth_method
        && !method.supports_protocol(adapter_id)
    {
        return Err(ProviderDraftValidationError::UnsupportedProtocol {
            method: method.id.clone(),
            adapter_id: adapter_id.to_owned(),
        });
    }
    if let Some(edit) = adapter.and_then(|adapter| adapter.user_agent_edit.as_ref()) {
        if !adapter_supports_user_agent(adapter_id) {
            return Err(ProviderDraftValidationError::UnsupportedAdapterUserAgent {
                adapter_id: adapter_id.to_owned(),
            });
        }
        if edit
            .user_agent()
            .is_some_and(|value| !is_valid_user_agent(value))
        {
            return Err(ProviderDraftValidationError::InvalidUserAgent {
                adapter_id: adapter_id.to_owned(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_plugin_contracts::SettingsContract;
    use serde_json::json;

    use crate::ProviderDraftUserAgentEdit;

    fn descriptor() -> AuthMethodDescriptor {
        AuthMethodDescriptor {
            id: "acme.corp_sso".parse().unwrap(),
            display_name: "Corporate SSO".to_owned(),
            description: String::new(),
            owner_plugin: Some("acme.corp_sso".to_owned()),
            requires_credential: true,
            config_schema: SettingsContract::empty_object("Settings", ""),
            login_flows: Vec::new(),
            compatible_protocols: vec!["openai_responses".to_owned()],
            supports_request_signing: false,
            supports_model_discovery: false,
            supports_refresh: false,
            dialect: None,
            allowed_auth_origins: Vec::new(),
            allowed_endpoint_hosts: Vec::new(),
        }
    }

    #[test]
    fn draft_validation_applies_descriptor_protocols_and_closed_settings() {
        let mut method = descriptor();
        let mut draft = ProviderConfigDraft::new_empty();
        assert_eq!(
            validate_provider_draft(&draft, None),
            Err(ProviderDraftValidationError::InvalidProviderId)
        );
        draft.provider_id = "broken/id".to_owned();
        assert_eq!(
            validate_provider_draft(&draft, None),
            Err(ProviderDraftValidationError::InvalidProviderId)
        );
        draft.provider_id = "relay".to_owned();

        for invalid in [
            "api.example",
            "file:///tmp/api",
            "https:///path",
            "https://user:pass@api.example",
        ] {
            draft.endpoint.base_url = Some(invalid.to_owned());
            assert_eq!(
                validate_provider_draft(&draft, None),
                Err(ProviderDraftValidationError::InvalidBaseUrl)
            );
        }
        draft.endpoint.base_url = Some("http://127.0.0.1:12345/v1".to_owned());
        assert!(matches!(
            validate_provider_draft(&draft, Some(&method)),
            Err(ProviderDraftValidationError::AuthMethodMismatch { .. })
        ));
        draft.auth.method = method.id.clone();
        draft
            .auth
            .config
            .insert("unexpected".to_owned(), json!(true));
        assert!(matches!(
            validate_provider_draft(&draft, Some(&method)),
            Err(ProviderDraftValidationError::InvalidAuthConfig(_))
        ));
        draft.auth.config.clear();
        draft
            .adapters
            .insert("anthropic".to_owned(), ProviderAdapterDraft::default());
        assert_eq!(
            validate_provider_draft(&draft, Some(&method)),
            Err(ProviderDraftValidationError::UnsupportedProtocol {
                method: method.id.clone(),
                adapter_id: "anthropic".to_owned()
            })
        );
        method.compatible_protocols.clear();
        assert_eq!(validate_provider_draft(&draft, Some(&method)), Ok(()));
    }

    #[test]
    fn model_listing_carries_source_id_and_only_the_selected_adapter_edits() {
        let method = descriptor();
        let mut draft = ProviderConfigDraft::new_empty();
        draft.source_provider_id = Some("  existing-relay  ".to_owned());
        draft.provider_id = "renamed-relay".to_owned();
        draft.auth.method = method.id.clone();
        let edit = ProviderDraftUserAgentEdit::Custom {
            user_agent: " staged-agent/2 ".to_owned(),
        };
        draft.adapters = [
            (
                "openai_responses".to_owned(),
                ProviderAdapterDraft {
                    user_agent_edit: Some(edit.clone()),
                    ..ProviderAdapterDraft::default()
                },
            ),
            (
                "anthropic".to_owned(),
                ProviderAdapterDraft {
                    user_agent_edit: Some(ProviderDraftUserAgentEdit::Default),
                    ..ProviderAdapterDraft::default()
                },
            ),
        ]
        .into();

        let requested = ["openai_responses".to_owned()];
        let request = draft
            .build_listing_request(&requested, Some(&method))
            .unwrap();
        assert_eq!(
            request.source_provider_id.as_deref(),
            Some("existing-relay")
        );
        assert_eq!(request.provider_id, "renamed-relay");
        assert_eq!(request.adapter_ids, requested);
        assert_eq!(request.adapters.len(), 1);
        assert_eq!(
            request.adapters["openai_responses"].user_agent_edit,
            Some(edit)
        );
        for user_agent in [" \t ", "agent/1\r\nX-Test: injected", "agent/1\u{7f}"] {
            draft
                .adapters
                .get_mut("openai_responses")
                .unwrap()
                .user_agent_edit = Some(ProviderDraftUserAgentEdit::Custom {
                user_agent: user_agent.to_owned(),
            });
            assert_eq!(
                draft.build_listing_request(&requested, Some(&method)),
                Err(ProviderDraftValidationError::InvalidUserAgent {
                    adapter_id: "openai_responses".to_owned()
                })
            );
        }
        let unsupported = ["anthropic".to_owned()];
        assert!(matches!(
            draft.build_listing_request(&unsupported, Some(&method)),
            Err(ProviderDraftValidationError::UnsupportedProtocol { adapter_id, .. }) if adapter_id == "anthropic"
        ));
    }
}
