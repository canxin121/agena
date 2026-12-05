//! Shared tool-exposure policy for MCP transports that invoke Agena tools
//! without an Agena conversation/session.

use std::collections::BTreeMap;

use agena_domain::McpExposure;

/// Transport-relevant metadata used to decide whether one runtime tool belongs
/// on Agena's stateless MCP surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatelessMcpToolMetadata<'a> {
    pub name: &'a str,
    pub plugin_id: &'a str,
    pub mcp_exposure: McpExposure,
}

/// Return whether a runtime tool is exposed on a stateless MCP transport using
/// only its declared exposure policy (no operator plugin overrides).
///
/// This is a surface policy, not a read-only sandbox. Direct
/// workspace tools such as shell and filesystem writes remain eligible; OAuth
/// and Agena's permission policy governs their authority separately.
pub fn is_stateless_mcp_tool_exposed(tool: StatelessMcpToolMetadata<'_>) -> bool {
    is_stateless_mcp_tool_exposed_with_overrides(tool, &BTreeMap::new())
}

/// Return whether a runtime tool is exposed on a stateless MCP transport when
/// applying per-plugin operator enable/disable overrides.
///
/// Rules:
/// - Empty plugin IDs are never exposed.
/// - [`McpExposure::Hidden`] tools are never exposed, even if an override
///   attempts to enable their owning plugin.
/// - [`McpExposure::Exposed`] tools are exposed by default and can be disabled
///   by setting `plugin_overrides[plugin_id] = false`.
/// - [`McpExposure::OptIn`] tools are hidden by default and can be enabled by
///   setting `plugin_overrides[plugin_id] = true`.
pub fn is_stateless_mcp_tool_exposed_with_overrides(
    tool: StatelessMcpToolMetadata<'_>,
    plugin_overrides: &BTreeMap<String, bool>,
) -> bool {
    let plugin_id = tool.plugin_id.trim();
    if plugin_id.is_empty() {
        return false;
    }
    let plugin_override = plugin_overrides.get(plugin_id).copied();
    tool.mcp_exposure.is_enabled_with_override(plugin_override)
}

/// Authorization requirement of one exposed MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpToolAccess {
    /// Anonymous clients may invoke the tool without an access token.
    Anonymous,
    /// A valid OAuth access token is required.
    OAuth,
}

/// Tools that are explicitly safe to invoke anonymously.
///
/// Deliberately empty: on the stateless surface "read-only" is not the same as
/// "non-sensitive" (workspace reads expose private data), so anonymity is a
/// property each tool owner has to claim for its own tool. Every transport that
/// serves this policy therefore protects the whole exposed catalog by default
/// while still supporting anonymous tools as a first-class capability.
const ANONYMOUS_MCP_TOOL_ALLOWLIST: &[&str] = &[];

/// Return the authorization requirement of one exposed MCP tool.
///
/// This is the single place where "does this call need a token" is answered;
/// no transport offers a deployment-wide authentication mode any more.
pub fn mcp_tool_access(tool: StatelessMcpToolMetadata<'_>) -> McpToolAccess {
    if ANONYMOUS_MCP_TOOL_ALLOWLIST.contains(&tool.name) {
        McpToolAccess::Anonymous
    } else {
        McpToolAccess::OAuth
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata<'a>(
        name: &'a str,
        plugin_id: &'a str,
        mcp_exposure: McpExposure,
    ) -> StatelessMcpToolMetadata<'a> {
        StatelessMcpToolMetadata {
            name,
            plugin_id,
            mcp_exposure,
        }
    }

    #[test]
    fn declared_exposure_controls_default_visibility() {
        assert!(is_stateless_mcp_tool_exposed(metadata(
            "fs.read",
            "agena.fs",
            McpExposure::Exposed,
        )));
        assert!(!is_stateless_mcp_tool_exposed(metadata(
            "memory.search",
            "agena.memory",
            McpExposure::OptIn,
        )));
        assert!(!is_stateless_mcp_tool_exposed(metadata(
            "browser.request_takeover",
            "agena.browser",
            McpExposure::Hidden,
        )));
        assert!(!is_stateless_mcp_tool_exposed(metadata(
            "fs.read",
            "   ",
            McpExposure::Exposed,
        )));
    }

    #[test]
    fn plugin_overrides_toggle_exposed_and_opt_in_but_never_hidden() {
        let mut overrides = BTreeMap::new();
        overrides.insert("agena.fs".to_owned(), false);
        overrides.insert("agena.memory".to_owned(), true);
        overrides.insert("agena.browser".to_owned(), true);

        assert!(!is_stateless_mcp_tool_exposed_with_overrides(
            metadata("fs.read", "agena.fs", McpExposure::Exposed),
            &overrides,
        ));
        assert!(is_stateless_mcp_tool_exposed_with_overrides(
            metadata("memory.search", "agena.memory", McpExposure::OptIn),
            &overrides,
        ));
        assert!(!is_stateless_mcp_tool_exposed_with_overrides(
            metadata(
                "browser.request_takeover",
                "agena.browser",
                McpExposure::Hidden
            ),
            &overrides,
        ));
    }

    #[test]
    fn every_exposed_tool_requires_a_token_until_it_opts_out() {
        assert_eq!(
            mcp_tool_access(metadata("fs.read", "agena.fs", McpExposure::Exposed)),
            McpToolAccess::OAuth
        );
        assert_eq!(
            mcp_tool_access(metadata("shell.exec", "agena.shell", McpExposure::Exposed)),
            McpToolAccess::OAuth
        );
    }
}
