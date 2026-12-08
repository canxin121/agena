//! Auto-compaction policy values independent of session orchestration.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Global/workspace default configuration for automatic session compaction.
pub struct SessionAutoCompactionConfig {
    pub enabled: bool,
    pub threshold_percent: Option<u8>,
    pub reserved_tokens: Option<u32>,
}

impl Default for SessionAutoCompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_percent: None,
            reserved_tokens: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Per-model overrides for automatic session compaction.
///
/// Any omitted (`None`) field inherits from the session/global compaction policy.
pub struct ModelCompactionConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_tokens: Option<u32>,
}

impl ModelCompactionConfig {
    /// Returns `true` when no per-model compaction overrides are set.
    pub const fn is_default(&self) -> bool {
        self.auto.is_none()
            && self.threshold_percent.is_none()
            && self.threshold_tokens.is_none()
            && self.reserved_tokens.is_none()
    }

    /// Validates that configured percentage and token thresholds are within valid bounds.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(percent) = self.threshold_percent
            && !(1..=100).contains(&percent)
        {
            return Err("compaction.threshold_percent must be between 1 and 100".to_owned());
        }
        if self.threshold_tokens == Some(0) {
            return Err("compaction.threshold_tokens must be greater than zero".to_owned());
        }
        Ok(())
    }

    /// Resolve the effective compaction policy for one model route against the
    /// session/global fallback configuration.
    ///
    /// When a model declares an explicit trigger (`threshold_percent` or
    /// `threshold_tokens`) without its own `reserved_tokens`, it does not inherit
    /// an unrelated global `reserved_tokens` override that might be sized for a
    /// different context window.
    pub const fn resolve_with(
        self,
        global: SessionAutoCompactionConfig,
    ) -> ResolvedAutoCompactionPolicy {
        let enabled = match self.auto {
            Some(enabled) => enabled,
            None => global.enabled,
        };
        let has_model_limit = self.threshold_percent.is_some() || self.threshold_tokens.is_some();
        let threshold_percent = match self.threshold_percent {
            Some(percent) => Some(percent),
            None if self.threshold_tokens.is_some() || self.reserved_tokens.is_some() => None,
            None => global.threshold_percent,
        };
        let reserved_tokens = match self.reserved_tokens {
            Some(reserved) => Some(reserved),
            None if has_model_limit => None,
            None => global.reserved_tokens,
        };
        ResolvedAutoCompactionPolicy {
            enabled,
            threshold_percent,
            threshold_tokens: self.threshold_tokens,
            reserved_tokens,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Effective compaction policy for one model run after combining global and
/// per-model overrides.
pub struct ResolvedAutoCompactionPolicy {
    pub enabled: bool,
    pub threshold_percent: Option<u8>,
    pub threshold_tokens: Option<u32>,
    pub reserved_tokens: Option<u32>,
}

impl From<SessionAutoCompactionConfig> for ResolvedAutoCompactionPolicy {
    fn from(value: SessionAutoCompactionConfig) -> Self {
        Self {
            enabled: value.enabled,
            threshold_percent: value.threshold_percent,
            threshold_tokens: None,
            reserved_tokens: value.reserved_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelCompactionConfig, ResolvedAutoCompactionPolicy, SessionAutoCompactionConfig};

    #[test]
    fn model_overrides_inherit_global_defaults_when_unset() {
        let global = SessionAutoCompactionConfig {
            enabled: true,
            threshold_percent: Some(80),
            reserved_tokens: Some(12_000),
        };
        assert_eq!(
            ModelCompactionConfig::default().resolve_with(global),
            ResolvedAutoCompactionPolicy {
                enabled: true,
                threshold_percent: Some(80),
                threshold_tokens: None,
                reserved_tokens: Some(12_000),
            }
        );
    }

    #[test]
    fn model_threshold_override_does_not_inherit_unrelated_global_reserved_or_percent() {
        let global = SessionAutoCompactionConfig {
            enabled: true,
            threshold_percent: Some(85),
            reserved_tokens: Some(100_000),
        };
        let model = ModelCompactionConfig {
            auto: Some(true),
            threshold_tokens: Some(200_000),
            ..Default::default()
        };
        assert_eq!(
            model.resolve_with(global),
            ResolvedAutoCompactionPolicy {
                enabled: true,
                threshold_percent: None,
                threshold_tokens: Some(200_000),
                reserved_tokens: None,
            }
        );
    }

    #[test]
    fn validates_percent_and_token_bounds() {
        assert!(
            ModelCompactionConfig {
                threshold_percent: Some(0),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            ModelCompactionConfig {
                threshold_percent: Some(101),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            ModelCompactionConfig {
                threshold_tokens: Some(0),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            ModelCompactionConfig {
                auto: Some(false),
                threshold_percent: Some(75),
                threshold_tokens: Some(180_000),
                reserved_tokens: Some(0),
            }
            .validate()
            .is_ok()
        );
    }
}
