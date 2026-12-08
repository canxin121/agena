//! Runtime-owned plugin/provider composition policy.

use std::{collections::BTreeMap, sync::Arc};

use agena_plugin_host::{PluginHost, ProviderDescriptor, ProviderListInput, ProviderListPatch};
use agena_provider::ModelCatalogSnapshot;
use agena_runtime_config::{ConfigEnvironment, ConfigError, ResolvedProviderConfig};
use agena_runtime_provider::{AuthMethodRegistry, CredentialVault, ProviderError};
use agena_runtime_provider_adapters::{
    config_support::registry::{ProviderRegistryBuildReport, build_provider_registry_from_configs},
    register_builtin_auth_methods,
};

pub(crate) async fn compose_auth_methods(
    plugins: &Arc<PluginHost>,
    http: reqwest::Client,
    config_env: Arc<dyn ConfigEnvironment>,
    scope: &str,
) -> Result<AuthMethodRegistry, ProviderError> {
    let mut registry = AuthMethodRegistry::new();
    register_builtin_auth_methods(&mut registry, http, config_env)?;
    for diagnostic in registry.register_from_plugin_host(plugins).await {
        tracing::warn!(
            %scope,
            plugin_id = %diagnostic.plugin_id,
            method_id = ?diagnostic.method_id,
            error = %diagnostic.error,
            "provider auth method registration failed"
        );
    }
    Ok(registry)
}

/// Provider Studio edits global settings and can also manage workspace-only credentials.
pub(crate) fn studio_auth_methods(
    global: &AuthMethodRegistry,
    workspace: &AuthMethodRegistry,
) -> Result<AuthMethodRegistry, ProviderError> {
    let mut registry = AuthMethodRegistry::new();
    for source in [global, workspace] {
        for descriptor in source.list_descriptors() {
            if registry.get(&descriptor.id).is_none()
                && let Some(method) = source.get(&descriptor.id)
            {
                registry.register(method)?;
            }
        }
    }
    Ok(registry)
}

pub(crate) async fn compose_provider_registry(
    providers: &BTreeMap<String, ResolvedProviderConfig>,
    catalog: Option<&ModelCatalogSnapshot>,
    plugins: &PluginHost,
    auth_methods: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
    config_env: Arc<dyn ConfigEnvironment>,
) -> Result<ProviderRegistryBuildReport, ConfigError> {
    let mut report =
        build_provider_registry_from_configs(providers, catalog, auth_methods, vault, config_env);
    let current = provider_descriptors_from_ids(report.registry.provider_ids());
    if let Some(patch) = dispatch_provider_list_patch(plugins, current)
        .await
        .map_err(|error| {
            ConfigError::Validation(format!(
                "plugin provider.list: {}",
                error.diagnostic_message()
            ))
        })?
    {
        apply_provider_list_patch(&mut report.registry, patch)
            .map_err(|error| ConfigError::validation_error(&error))?;
    }
    Ok(report)
}

impl ProviderListPatchTarget for agena_runtime_provider::provider::ProviderRegistry {
    type Error = agena_runtime_provider::ProviderError;

    fn remove_provider(&mut self, provider_id: &str) {
        self.remove(provider_id);
    }

    fn add_provider(&mut self, descriptor: ProviderDescriptor) -> Result<(), Self::Error> {
        self.register_plugin_provider(descriptor)
    }
}

/// Concrete registry adapter required to apply plugin-provided provider-list
/// changes. The registry implementation remains outside Runtime; Runtime
/// owns the patch ordering and remove-before-add policy.
pub trait ProviderListPatchTarget {
    type Error;

    fn remove_provider(&mut self, provider_id: &str);
    fn add_provider(&mut self, descriptor: ProviderDescriptor) -> Result<(), Self::Error>;
}

/// Project concrete provider IDs into the host-facing descriptor shape used
/// by the plugin provider-list hook.
pub fn provider_descriptors_from_ids<I>(ids: I) -> Vec<ProviderDescriptor>
where
    I: IntoIterator,
    I::Item: Into<String>,
{
    ids.into_iter()
        .map(|id| {
            let id = id.into();
            ProviderDescriptor {
                display_name: id.clone(),
                id,
                models: Vec::new(),
                endpoint: None,
                kind: agena_plugin_host::ProviderKind::Custom,
            }
        })
        .collect()
}

/// Ask configured plugins to amend the provider list.
///
/// The concrete provider registry remains process-specific while it still
/// contains provider adapters. Runtime owns the host dispatch rule, including the
/// no-plugin fast path and the host-facing descriptor boundary.
pub async fn dispatch_provider_list_patch(
    plugins: &PluginHost,
    current: Vec<ProviderDescriptor>,
) -> Result<Option<ProviderListPatch>, agena_plugin_host::PluginError> {
    if plugins.is_empty() {
        return Ok(None);
    }
    plugins
        .dispatch_provider_list(ProviderListInput { current })
        .await
        .map(Some)
}

/// Applies a provider-list diff patch in place, updating or replacing entries according to configured rules.
pub fn apply_provider_list_patch<T>(
    target: &mut T,
    patch: ProviderListPatch,
) -> Result<(), T::Error>
where
    T: ProviderListPatchTarget,
{
    for provider_id in patch.remove {
        target.remove_provider(provider_id.as_ref());
    }
    for descriptor in patch.add {
        target.add_provider(descriptor)?;
    }
    Ok(())
}
