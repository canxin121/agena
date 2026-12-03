//! Declarative exposure policy for Agena's stateless MCP server surface.
//!
//! Plugins and tools declare whether they are safe and intended to be offered
//! through the stateless MCP server (`POST /mcp` and `agena mcp`). The host
//! never infers MCP eligibility from tool tags or hardcoded plugin lists:
//! undeclared plugins and tools default to [`McpExposure::Hidden`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether a plugin or tool may be exposed through Agena's stateless MCP
/// server surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpExposure {
    /// Never exposed through the stateless MCP server. Operator overrides
    /// cannot force-enable a hidden tool.
    #[default]
    Hidden,
    /// Supports stateless MCP exposure, disabled by default until explicitly
    /// enabled for its owning plugin by the operator.
    OptIn,
    /// Supports stateless MCP exposure and enabled by default unless explicitly
    /// disabled for its owning plugin by the operator.
    Exposed,
}

impl McpExposure {
    /// Returns `true` when this tool or plugin supports exposure over the
    /// stateless MCP server (either by default or via operator opt-in).
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// Returns `true` when this exposure is enabled by default without an
    /// operator override.
    pub const fn is_exposed_by_default(self) -> bool {
        matches!(self, Self::Exposed)
    }

    /// Returns `true` when this exposure is the default `Hidden` variant.
    pub const fn is_hidden(&self) -> bool {
        matches!(self, Self::Hidden)
    }

    /// Resolves whether a tool with this effective exposure should be offered
    /// on the stateless MCP server given an optional operator enable/disable
    /// override for its owning plugin.
    ///
    /// `Hidden` is strictly fail-closed: even `Some(true)` cannot expose it.
    pub const fn is_enabled_with_override(self, plugin_enabled_override: Option<bool>) -> bool {
        match self {
            Self::Hidden => false,
            Self::OptIn => matches!(plugin_enabled_override, Some(true)),
            Self::Exposed => !matches!(plugin_enabled_override, Some(false)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::McpExposure;

    #[test]
    fn default_exposure_is_hidden_and_fail_closed() {
        assert_eq!(McpExposure::default(), McpExposure::Hidden);
        assert!(!McpExposure::Hidden.is_supported());
        assert!(!McpExposure::Hidden.is_exposed_by_default());
        assert!(McpExposure::Hidden.is_hidden());
        assert!(!McpExposure::Hidden.is_enabled_with_override(None));
        assert!(!McpExposure::Hidden.is_enabled_with_override(Some(true)));
        assert!(!McpExposure::Hidden.is_enabled_with_override(Some(false)));
    }

    #[test]
    fn opt_in_and_exposed_respect_operator_overrides() {
        assert!(McpExposure::OptIn.is_supported());
        assert!(!McpExposure::OptIn.is_exposed_by_default());
        assert!(!McpExposure::OptIn.is_enabled_with_override(None));
        assert!(McpExposure::OptIn.is_enabled_with_override(Some(true)));
        assert!(!McpExposure::OptIn.is_enabled_with_override(Some(false)));

        assert!(McpExposure::Exposed.is_supported());
        assert!(McpExposure::Exposed.is_exposed_by_default());
        assert!(McpExposure::Exposed.is_enabled_with_override(None));
        assert!(McpExposure::Exposed.is_enabled_with_override(Some(true)));
        assert!(!McpExposure::Exposed.is_enabled_with_override(Some(false)));
    }
}
