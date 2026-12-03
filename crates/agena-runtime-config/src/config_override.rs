//! CLI `--set` override parsing and application.

use std::{collections::BTreeMap, fmt, path::PathBuf, str::FromStr};

use agena_provider::{AuthMethodId, CredentialId, redact_auth_config_map};
use serde_json::Value;

/// Parsed `--set key=value` input. This is a schema value: applying it to a
/// concrete raw configuration document remains the responsibility of that
/// document's owning configuration adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOverride {
    TracingFilter(String),
    TracingDatabase(String),
    TracingAdapter(String),
    UiLocale(String),
    UiPreference {
        path: Vec<String>,
        value: Value,
    },
    ProviderRequestTimeoutSecs {
        provider_id: String,
        value: u64,
    },
    ProviderConnectTimeoutSecs {
        provider_id: String,
        value: u64,
    },
    ProviderEndpointBaseUrl {
        provider_id: String,
        value: String,
    },
    ProviderEndpointProtocolPath {
        provider_id: String,
        protocol: ProviderProtocolPath,
        value: String,
    },
    ProviderAuthMethod {
        provider_id: String,
        value: AuthMethodId,
    },
    ProviderAuthCredentialId {
        provider_id: String,
        value: CredentialId,
    },
    ProviderAuthApiKey {
        provider_id: String,
        setting: ProviderAuthConfigOverride,
    },
    ProviderAuthConfigEntry {
        provider_id: String,
        setting: ProviderAuthConfigOverride,
    },
    ProviderEnabled {
        provider_id: String,
        value: bool,
    },
}

/// The protocol whose path is overridden at a provider endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderProtocolPath {
    OpenAi,
    Anthropic,
    Gemini,
}

/// One method-specific auth setting supplied on the command line.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderAuthConfigOverride {
    pub(crate) key: String,
    pub(crate) value: Value,
}

impl fmt::Debug for ProviderAuthConfigOverride {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let config = BTreeMap::from([(self.key.clone(), self.value.clone())]);
        f.debug_struct("ProviderAuthConfigOverride")
            .field("config", &redact_auth_config_map(&config))
            .finish()
    }
}

/// Runtime-owned request passed to a concrete configuration loader.
/// The loader implementation may still be schema-specific, but process and
/// bootstrap callers do not need a concrete-loader request value.
#[derive(Debug, Clone, Default)]
pub struct LoadConfigRequest {
    pub overrides: Vec<ConfigOverride>,
    pub workspace_root: Option<PathBuf>,
    /// Optional explicit global configuration path. Normal process startup
    /// leaves this unset so the loader resolves the conventional path from
    /// the process environment; tests and embedded callers can provide an
    /// isolated path without mutating process-wide environment variables.
    pub config_path: Option<PathBuf>,
}

/// Parse raw `--set` expressions at the Runtime bootstrap boundary.
pub fn parse_config_override_expressions(
    expressions: &[String],
) -> Result<Vec<ConfigOverride>, RuntimeConfigOverrideError> {
    expressions
        .iter()
        .map(|expression| expression.parse())
        .collect()
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
/// Error applying a runtime configuration override.
pub enum RuntimeConfigOverrideError {
    #[error("invalid override `{0}")]
    InvalidOverride(String),
    #[error("config validation failed: {0}")]
    Validation(String),
    #[error("invalid numeric value for `{key}`: {value}")]
    InvalidNumber { key: String, value: String },
}

impl FromStr for ConfigOverride {
    type Err = RuntimeConfigOverrideError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (key, raw_value) = value
            .split_once('=')
            .ok_or_else(|| RuntimeConfigOverrideError::InvalidOverride(value.to_owned()))?;
        let key = key.trim();
        let raw_value = raw_value.trim();
        match key {
            "tracing.filter" => Ok(Self::TracingFilter(raw_value.to_owned())),
            "tracing.database" => Ok(Self::TracingDatabase(raw_value.to_owned())),
            "tracing.adapter" => Ok(Self::TracingAdapter(raw_value.to_owned())),
            "ui.locale" => Ok(Self::UiLocale(raw_value.to_owned())),
            _ if key.starts_with("ui.") => {
                let path = key[3..].split('.').map(str::to_owned).collect::<Vec<_>>();
                if path.iter().any(String::is_empty) {
                    return Err(RuntimeConfigOverrideError::InvalidOverride(key.to_owned()));
                }
                Ok(Self::UiPreference {
                    path,
                    value: parse_json_override_value(raw_value),
                })
            }
            _ if key.starts_with("providers.") => parse_provider_override(key, raw_value),
            _ => Err(RuntimeConfigOverrideError::InvalidOverride(key.to_owned())),
        }
    }
}

fn parse_provider_override(
    key: &str,
    raw_value: &str,
) -> Result<ConfigOverride, RuntimeConfigOverrideError> {
    let rest = key
        .strip_prefix("providers.")
        .ok_or_else(|| RuntimeConfigOverrideError::InvalidOverride(key.to_owned()))?;
    let (provider_id, field) = rest
        .split_once('.')
        .ok_or_else(|| RuntimeConfigOverrideError::InvalidOverride(key.to_owned()))?;
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err(RuntimeConfigOverrideError::InvalidOverride(key.to_owned()));
    }
    let provider_id = provider_id.to_owned();
    match field {
        "enabled" => Ok(ConfigOverride::ProviderEnabled {
            provider_id,
            value: parse_bool(key, raw_value)?,
        }),
        "network.request_timeout_secs" => Ok(ConfigOverride::ProviderRequestTimeoutSecs {
            provider_id,
            value: parse_numeric(raw_value, key)?,
        }),
        "network.connect_timeout_secs" => Ok(ConfigOverride::ProviderConnectTimeoutSecs {
            provider_id,
            value: parse_numeric(raw_value, key)?,
        }),
        "endpoint.base_url" => Ok(ConfigOverride::ProviderEndpointBaseUrl {
            provider_id,
            value: raw_value.to_owned(),
        }),
        "auth.method" => Ok(ConfigOverride::ProviderAuthMethod {
            provider_id,
            value: raw_value.parse::<AuthMethodId>().map_err(|error| {
                RuntimeConfigOverrideError::Validation(format!("{key}: {error}"))
            })?,
        }),
        "auth.credential_id" => Ok(ConfigOverride::ProviderAuthCredentialId {
            provider_id,
            value: raw_value.parse::<CredentialId>().map_err(|error| {
                RuntimeConfigOverrideError::Validation(format!("{key}: {error}"))
            })?,
        }),
        "auth.api_key" => Ok(ConfigOverride::ProviderAuthApiKey {
            provider_id,
            setting: parse_provider_api_key_override(raw_value),
        }),
        _ if field.starts_with("endpoint.protocol_paths.") => {
            let protocol = match field {
                "endpoint.protocol_paths.openai" => ProviderProtocolPath::OpenAi,
                "endpoint.protocol_paths.anthropic" => ProviderProtocolPath::Anthropic,
                "endpoint.protocol_paths.gemini" => ProviderProtocolPath::Gemini,
                _ => return Err(RuntimeConfigOverrideError::InvalidOverride(key.to_owned())),
            };
            Ok(ConfigOverride::ProviderEndpointProtocolPath {
                provider_id,
                protocol,
                value: raw_value.to_owned(),
            })
        }
        _ => field
            .strip_prefix("auth.config.")
            .filter(|field| !field.is_empty())
            .map(|field| ConfigOverride::ProviderAuthConfigEntry {
                provider_id,
                setting: ProviderAuthConfigOverride {
                    key: field.to_owned(),
                    value: parse_json_override_value(raw_value),
                },
            })
            .ok_or_else(|| RuntimeConfigOverrideError::InvalidOverride(key.to_owned())),
    }
}

fn parse_provider_api_key_override(raw_value: &str) -> ProviderAuthConfigOverride {
    let (key, value) = match raw_value.strip_prefix("env:") {
        Some(env_var) => ("env_var", env_var),
        None => (
            "inline_api_key",
            raw_value.strip_prefix("inline:").unwrap_or(raw_value),
        ),
    };
    ProviderAuthConfigOverride {
        key: key.to_owned(),
        value: Value::String(value.trim().to_owned()),
    }
}

fn parse_json_override_value(raw_value: &str) -> Value {
    serde_json::from_str(raw_value).unwrap_or_else(|_| Value::String(raw_value.to_owned()))
}

fn parse_numeric(value: &str, key: &str) -> Result<u64, RuntimeConfigOverrideError> {
    value
        .parse::<u64>()
        .map_err(|_| RuntimeConfigOverrideError::InvalidNumber {
            key: key.to_owned(),
            value: value.to_owned(),
        })
}

fn parse_bool(key: &str, value: &str) -> Result<bool, RuntimeConfigOverrideError> {
    match value.trim() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(RuntimeConfigOverrideError::InvalidOverride(format!(
            "{key} expects bool, got `{value}`"
        ))),
    }
}
