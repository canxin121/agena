use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de};
use thiserror::Error;
use uuid::Uuid;

/// Built-in auth method ID for unauthenticated endpoints.
pub const CORE_NONE: &str = "core.none";
/// Built-in auth method ID for static API key authentication.
pub const CORE_API_KEY: &str = "core.api_key";
/// Built-in auth method ID for Cline accounts.
pub const BUILTIN_CLINE: &str = "builtin.cline";
/// Built-in auth method ID for OpenAI ChatGPT OAuth accounts.
pub const BUILTIN_OPENAI_CHATGPT: &str = "builtin.openai_chatgpt";
/// Built-in auth method ID for GitHub Copilot OAuth accounts.
pub const BUILTIN_GITHUB_COPILOT: &str = "builtin.github_copilot";
/// Built-in auth method ID for GitLab Duo authentication.
pub const BUILTIN_GITLAB_DUO: &str = "builtin.gitlab_duo";
/// Built-in auth method ID for AWS SigV4 request signing.
pub const BUILTIN_AWS_SIGV4: &str = "builtin.aws_sigv4";
/// Built-in auth method ID for Google Application Default Credentials.
pub const BUILTIN_GOOGLE_ADC: &str = "builtin.google_adc";
/// Built-in auth method ID for SAP AI Core service keys.
pub const BUILTIN_SAP_AI_CORE: &str = "builtin.sap_ai_core";

const MAX_ID_LENGTH: usize = 128;

/// A namespaced authentication method registered by the host or a plugin.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
pub struct AuthMethodId(
    #[schemars(
        length(max = "MAX_ID_LENGTH"),
        regex(pattern = r"^[a-z0-9_-]+(\.[a-z0-9_-]+)+$")
    )]
    String,
);

/// Error returned when parsing an invalid `AuthMethodId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "auth method ID must have at least two dot-separated lowercase ASCII segments and at most 128 bytes"
)]
pub struct InvalidAuthMethodId;

impl AuthMethodId {
    /// Returns the built-in `CORE_NONE` authentication method identifier.
    pub fn core_none() -> Self {
        Self(CORE_NONE.to_owned())
    }

    /// Returns the built-in `CORE_API_KEY` authentication method identifier.
    pub fn core_api_key() -> Self {
        Self(CORE_API_KEY.to_owned())
    }

    /// Returns the built-in Cline authentication method identifier.
    pub fn builtin_cline() -> Self {
        Self(BUILTIN_CLINE.to_owned())
    }

    /// Returns the built-in OpenAI ChatGPT authentication method identifier.
    pub fn builtin_openai_chatgpt() -> Self {
        Self(BUILTIN_OPENAI_CHATGPT.to_owned())
    }

    /// Returns the built-in GitHub Copilot authentication method identifier.
    pub fn builtin_github_copilot() -> Self {
        Self(BUILTIN_GITHUB_COPILOT.to_owned())
    }

    /// Returns the built-in GitLab Duo authentication method identifier.
    pub fn builtin_gitlab_duo() -> Self {
        Self(BUILTIN_GITLAB_DUO.to_owned())
    }

    /// Returns the built-in AWS SigV4 authentication method identifier.
    pub fn builtin_aws_sigv4() -> Self {
        Self(BUILTIN_AWS_SIGV4.to_owned())
    }

    /// Returns the built-in Google Application Default Credentials authentication method identifier.
    pub fn builtin_google_adc() -> Self {
        Self(BUILTIN_GOOGLE_ADC.to_owned())
    }

    /// Returns the built-in SAP AI Core authentication method identifier.
    pub fn builtin_sap_ai_core() -> Self {
        Self(BUILTIN_SAP_AI_CORE.to_owned())
    }

    /// Returns `true` if this method belongs to the reserved `core.*` or
    /// `builtin.*` namespaces.
    pub fn is_core_or_builtin(&self) -> bool {
        self.0.starts_with("core.") || self.0.starts_with("builtin.")
    }

    /// Returns `true` if `plugin_id` is permitted to register this auth method ID.
    pub fn is_allowed_for_plugin(&self, plugin_id: &str) -> bool {
        !self.is_core_or_builtin()
            && self
                .0
                .strip_prefix(plugin_id)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
    }

    fn validate(value: &str) -> Result<(), InvalidAuthMethodId> {
        if value.len() > MAX_ID_LENGTH
            || !value.contains('.')
            || !value.split('.').all(|segment| {
                !segment.is_empty()
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-')
                    })
            })
        {
            return Err(InvalidAuthMethodId);
        }
        Ok(())
    }
}

impl AsRef<str> for AuthMethodId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AuthMethodId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for AuthMethodId {
    type Err = InvalidAuthMethodId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::validate(value)?;
        Ok(Self(value.to_owned()))
    }
}

impl<'de> Deserialize<'de> for AuthMethodId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::validate(&value).map_err(de::Error::custom)?;
        Ok(Self(value))
    }
}

/// An opaque reference to a credential stored in the vault.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
pub struct CredentialId(
    #[schemars(
        length(min = 1, max = "MAX_ID_LENGTH"),
        regex(pattern = r"^[A-Za-z0-9._:-]+$")
    )]
    String,
);

/// Error returned when parsing an invalid `CredentialId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "credential ID must contain 1–128 ASCII letters, digits, dots, underscores, colons, or hyphens"
)]
pub struct InvalidCredentialId;

impl CredentialId {
    /// Generates a new random vault credential identifier (`cred_<uuid>`).
    pub fn generate() -> Self {
        Self(format!("cred_{}", Uuid::new_v4().simple()))
    }

    fn validate(value: &str) -> Result<(), InvalidCredentialId> {
        if value.is_empty()
            || value.len() > MAX_ID_LENGTH
            || !value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')
            })
        {
            return Err(InvalidCredentialId);
        }
        Ok(())
    }
}

impl AsRef<str> for CredentialId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CredentialId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for CredentialId {
    type Err = InvalidCredentialId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::validate(value)?;
        Ok(Self(value.to_owned()))
    }
}

impl<'de> Deserialize<'de> for CredentialId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::validate(&value).map_err(de::Error::custom)?;
        Ok(Self(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auth_method_ids_validate_on_parse_and_on_the_wire() {
        for value in [
            "",
            "acme",
            "acme..sso",
            ".sso",
            "acme.",
            "Acme.sso",
            "acme.sso ",
            "acme.cörp",
            "acme.corp/sso",
            &format!("acme.{}", "x".repeat(124)),
        ] {
            assert_eq!(value.parse::<AuthMethodId>(), Err(InvalidAuthMethodId));
            assert!(serde_json::from_value::<AuthMethodId>(json!(value)).is_err());
        }

        let method: AuthMethodId = serde_json::from_value(json!("acme.corp_sso.login")).unwrap();
        assert_eq!(
            serde_json::to_value(&method).unwrap(),
            "acme.corp_sso.login"
        );
        assert!(method.is_allowed_for_plugin("acme.corp_sso"));
        assert!(method.is_allowed_for_plugin("acme.corp_sso.login"));
        assert!(!method.is_allowed_for_plugin("acme.corp_ss"));
        assert!(!AuthMethodId::core_api_key().is_allowed_for_plugin("core"));
        assert!(!AuthMethodId::builtin_google_adc().is_allowed_for_plugin("builtin.google_adc"));
        assert!(
            format!("acme.{}", "x".repeat(123))
                .parse::<AuthMethodId>()
                .is_ok()
        );
        assert_eq!(
            schemars::schema_for!(AuthMethodId).get("maxLength"),
            Some(&json!(128))
        );
    }

    #[test]
    fn credential_ids_use_the_vault_wire_format() {
        let generated = CredentialId::generate();
        let uuid = generated.as_ref().strip_prefix("cred_").unwrap();
        assert_eq!(uuid.len(), 32);
        assert_eq!(Uuid::parse_str(uuid).unwrap().get_version_num(), 4);
        assert_eq!(
            serde_json::from_value::<CredentialId>(json!(generated)).unwrap(),
            generated
        );
        assert!("aZ0._:-".parse::<CredentialId>().is_ok());
        for value in ["", "cred space", " cred_123", "a/b", "é", &"a".repeat(129)] {
            assert_eq!(value.parse::<CredentialId>(), Err(InvalidCredentialId));
            assert!(serde_json::from_value::<CredentialId>(json!(value)).is_err());
        }
    }
}
