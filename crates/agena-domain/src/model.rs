use std::{borrow::Borrow, fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{field} cannot be empty")]
/// Error for an invalid identifier.
pub struct IdentifierError {
    field: &'static str,
}

impl IdentifierError {
    const fn new(field: &'static str) -> Self {
        Self { field }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
/// Error parsing a `provider/model` model reference.
pub enum ModelRefParseError {
    #[error("model reference must be in `provider/model` format")]
    MissingSeparator,
    #[error(transparent)]
    InvalidProviderId(#[from] IdentifierError),
    #[error(transparent)]
    InvalidModelId(IdentifierError),
}

fn normalize_non_empty(
    value: impl Into<String>,
    field: &'static str,
) -> Result<String, IdentifierError> {
    let value = value.into();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(IdentifierError::new(field));
    }
    Ok(trimmed.to_owned())
}

macro_rules! define_string_identifier {
    ($name:ident, $field:literal, $expect_message:literal) => {
        /// Non-empty, trimmed string identifier validated at construction.
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Construct a validated identifier, panicking if `value` is empty or whitespace-only.
            pub fn new(value: impl Into<String>) -> Self {
                Self::try_new(value).expect($expect_message)
            }

            /// Trim and validate `value`, returning [`IdentifierError`] if empty.
            pub fn try_new(value: impl Into<String>) -> Result<Self, IdentifierError> {
                Ok(Self(normalize_non_empty(value, $field)?))
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                self.0.as_str()
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.0.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.0.as_str())
            }
        }

        impl FromStr for $name {
            type Err = IdentifierError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_new(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdentifierError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

define_string_identifier!(ProviderId, "provider id", "provider id cannot be empty");
define_string_identifier!(AdapterId, "adapter id", "adapter id cannot be empty");
define_string_identifier!(ModelId, "model id", "model id cannot be empty");

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// A `provider[/adapter]/model` reference identifying a model.
pub struct ModelRef {
    pub provider_id: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<AdapterId>,
    pub model_id: ModelId,
}

impl ModelRef {
    /// Construct a `provider/model` reference without an adapter, panicking on empty identifiers.
    pub fn new(provider_id: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self::try_new(provider_id, model_id).expect("model reference must be valid")
    }

    /// Fallibly construct a `provider/model` reference without an adapter.
    pub fn try_new(
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<Self, IdentifierError> {
        Ok(Self {
            provider_id: ProviderId::try_new(provider_id)?,
            adapter_id: None,
            model_id: ModelId::try_new(model_id)?,
        })
    }

    /// Construct a `provider/adapter/model` reference, panicking on empty identifiers.
    pub fn new_with_adapter(
        provider_id: impl Into<String>,
        adapter_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Self {
        Self::try_new_with_adapter(provider_id, adapter_id, model_id)
            .expect("model reference must be valid")
    }

    /// Fallibly construct a `provider/adapter/model` reference.
    pub fn try_new_with_adapter(
        provider_id: impl Into<String>,
        adapter_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<Self, IdentifierError> {
        Ok(Self {
            provider_id: ProviderId::try_new(provider_id)?,
            adapter_id: Some(AdapterId::try_new(adapter_id)?),
            model_id: ModelId::try_new(model_id)?,
        })
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(adapter_id) = &self.adapter_id {
            write!(
                f,
                "provider={} adapter={} model={}",
                self.provider_id, adapter_id, self.model_id
            )
        } else {
            write!(f, "{}/{}", self.provider_id, self.model_id)
        }
    }
}

impl FromStr for ModelRef {
    type Err = ModelRefParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let Some((provider_id, model_id)) = value.split_once('/') else {
            return Err(ModelRefParseError::MissingSeparator);
        };
        let provider_id = ProviderId::try_new(provider_id)?;
        let model_id = ModelId::try_new(model_id).map_err(ModelRefParseError::InvalidModelId)?;
        Ok(Self {
            provider_id,
            adapter_id: None,
            model_id,
        })
    }
}
