//! Marketplace wire contract shared by all callers.

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A plugin entry in the marketplace.
pub struct MarketplacePluginResource {
    pub plugin_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_registry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_source: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub version_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_source_repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_source_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_source_commit: Option<String>,
    pub review_tier: String,
    pub featured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketplaceIdentityResource {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Search results from a marketplace registry.
pub struct MarketplaceSearchResponse {
    pub registry_id: String,
    pub registry_url: String,
    pub marketplace: MarketplaceIdentityResource,
    pub entries: Vec<MarketplacePluginResource>,
    pub renames: std::collections::BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
/// Request referencing a marketplace registry.
pub struct MarketplaceRegistryRequest {
    #[serde(default)]
    pub registry_id: Option<String>,
    #[serde(default)]
    pub registry_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, Serialize)]
/// Request referencing a marketplace registry with optional override.
pub struct MarketplaceRegistryOverrideRequest {
    #[serde(default)]
    pub registry_id: Option<String>,
    #[serde(default)]
    pub registry_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
/// Request to search a marketplace registry.
pub struct MarketplaceSearchRequest {
    #[serde(flatten)]
    pub registry: MarketplaceRegistryRequest,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub ecosystem: Option<String>,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Result of syncing a marketplace registry.
pub struct MarketplaceSyncResponse {
    pub registry_id: String,
    pub registry_url: String,
    pub plugin_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A plugin installed from the marketplace.
pub struct MarketplaceInstalledPluginResource {
    pub plugin_id: String,
    pub version: String,
    pub kind: String,
    pub platform: String,
    pub binary_path: String,
    pub config_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub installed_at: DateTime<Utc>,
    pub registry_id: String,
    pub registry_url: String,
    pub require_signature: bool,
    pub require_github_distribution: bool,
    pub archive_extracted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_install_source: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// An installed plugin with a newer marketplace version.
pub struct MarketplaceOutdatedPluginResource {
    pub plugin_id: String,
    pub installed_version: String,
    pub latest_version: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
/// Request to install a marketplace plugin.
pub struct MarketplaceInstallRequest {
    pub spec: String,
    #[serde(flatten)]
    pub registry: MarketplaceRegistryRequest,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub allow_unverified: bool,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub require_signature: bool,
    #[serde(default)]
    pub agent_options: AgentMarketplaceInstallOptions,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentMarketplaceInstallOptions {
    pub enable_hooks: bool,
    pub js_runtime: Option<super::AgentJsRuntime>,
    pub environment: Vec<String>,
    pub option_env: std::collections::BTreeMap<String, String>,
    pub accept_command: Option<String>,
    pub package_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Outcome of installing a marketplace plugin.
pub struct MarketplaceInstallOutcomeResource {
    pub plugin_id: String,
    pub version: String,
    pub kind: String,
    pub artifact_path: String,
    pub config_path: String,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
/// Request to uninstall a marketplace plugin.
pub struct MarketplaceUninstallRequestBody {
    pub plugin_id: String,
    #[serde(default)]
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Outcome of uninstalling a marketplace plugin.
pub struct MarketplaceUninstallOutcomeResource {
    pub plugin_id: String,
    pub version: String,
    pub config_path: String,
}

#[derive(Debug, Clone, Deserialize, Default, Serialize)]
/// Request to upgrade marketplace plugins.
pub struct MarketplaceUpgradeRequest {
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_ids: Vec<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(flatten)]
    pub registry: MarketplaceRegistryOverrideRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Outcome of upgrading a marketplace plugin.
pub struct MarketplaceUpgradeOutcomeResource {
    pub plugin_id: String,
    pub previous_version: String,
    pub installed_version: String,
    pub upgraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<MarketplaceInstallOutcomeResource>,
}
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
