//! Host-owned resolution of declared plugin service seams.
//!
//! A service import is not ambient discovery. The host resolves it exactly once
//! from immutable prefetched manifests, records the provider binding, feeds the
//! binding into activation ordering, and rejects every invocation that does not
//! match that binding.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::sdk::{PluginManifest, PluginServiceImport, PluginServiceMethod};

/// Lookup key identifying a resolved service import for a specific consumer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PluginServiceBindingKey {
    /// Canonical plugin id of the importing consumer.
    pub consumer: String,
    /// Service identifier declared in the manifest.
    pub service: String,
    /// Major API version requested by the consumer.
    pub api_version: u32,
}

/// Host-resolved binding between a service consumer and its exporting provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginServiceBinding {
    /// Canonical plugin id of the consuming plugin.
    pub consumer: String,
    /// Canonical plugin id of the exporting provider plugin.
    pub provider: String,
    /// Service identifier being bound.
    pub service: String,
    /// Bound major API version.
    pub api_version: u32,
    /// Whether the consumer declared this service import as optional.
    pub optional: bool,
    /// Exported service methods keyed by method id.
    pub methods: BTreeMap<String, PluginServiceMethod>,
}

/// Diagnostic recorded when a plugin's service import cannot be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginServiceResolutionBlock {
    /// Canonical plugin id that was blocked.
    pub plugin_id: String,
    /// Stable machine-readable reason code (e.g. `service_provider_missing`).
    pub code: &'static str,
    /// Human-readable explanation of the resolution failure.
    pub message: String,
    /// Candidate or pinned provider plugin ids involved in the block.
    pub dependencies: Vec<String>,
}

/// Result of resolving all declared service imports across prefetched manifests.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginServiceResolutionPlan {
    /// Successfully resolved consumer-to-provider service bindings.
    pub bindings: BTreeMap<PluginServiceBindingKey, PluginServiceBinding>,
    /// Activation edges mapping each consumer plugin id to the provider ids it must start after.
    pub activation_dependencies: BTreeMap<String, BTreeSet<String>>,
    /// Plugins blocked due to missing, incompatible, cyclic, or ambiguous service providers.
    pub blocked: BTreeMap<String, PluginServiceResolutionBlock>,
}

/// Resolve all service imports declared in `manifests` into concrete provider bindings.
pub fn resolve_plugin_services(
    manifests: &BTreeMap<String, PluginManifest>,
) -> PluginServiceResolutionPlan {
    let mut exporters = BTreeMap::<(String, u32), BTreeSet<String>>::new();
    for (plugin_id, manifest) in manifests {
        for export in &manifest.services.exports {
            exporters
                .entry((export.id.clone(), export.api_version))
                .or_default()
                .insert(plugin_id.clone());
        }
    }

    let mut plan = PluginServiceResolutionPlan::default();
    for (consumer, manifest) in manifests {
        for import in &manifest.services.imports {
            resolve_import(consumer, import, manifests, &exporters, &mut plan);
        }
    }
    plan
}

fn resolve_import(
    consumer: &str,
    import: &PluginServiceImport,
    manifests: &BTreeMap<String, PluginManifest>,
    exporters: &BTreeMap<(String, u32), BTreeSet<String>>,
    plan: &mut PluginServiceResolutionPlan,
) {
    let candidates = exporters
        .get(&(import.id.clone(), import.api_version))
        .cloned()
        .unwrap_or_default();

    let provider = if let Some(explicit) = &import.provider {
        if explicit == consumer {
            block(
                plan,
                consumer,
                "service_self_dependency",
                format!(
                    "service import `{}` API v{} cannot bind plugin `{consumer}` to itself",
                    import.id, import.api_version
                ),
                vec![explicit.clone()],
            );
            return;
        }
        match manifests.get(explicit) {
            None if import.optional => return,
            None => {
                block(
                    plan,
                    consumer,
                    "service_provider_missing",
                    format!(
                        "required service `{}` API v{} pins missing provider `{explicit}`",
                        import.id, import.api_version
                    ),
                    vec![explicit.clone()],
                );
                return;
            }
            Some(_) if !candidates.contains(explicit) => {
                block(
                    plan,
                    consumer,
                    "service_provider_incompatible",
                    format!(
                        "provider `{explicit}` does not export service `{}` API v{}",
                        import.id, import.api_version
                    ),
                    vec![explicit.clone()],
                );
                return;
            }
            Some(_) => explicit.clone(),
        }
    } else {
        let usable = candidates
            .into_iter()
            .filter(|candidate| candidate != consumer)
            .collect::<Vec<_>>();
        match usable.as_slice() {
            [] if import.optional => return,
            [] => {
                block(
                    plan,
                    consumer,
                    "service_provider_missing",
                    format!(
                        "required service `{}` API v{} has no provider",
                        import.id, import.api_version
                    ),
                    Vec::new(),
                );
                return;
            }
            [provider] => provider.clone(),
            providers => {
                block(
                    plan,
                    consumer,
                    "service_provider_ambiguous",
                    format!(
                        "service `{}` API v{} has multiple providers: {}; pin one with `provider`",
                        import.id,
                        import.api_version,
                        providers
                            .iter()
                            .map(|provider| format!("`{provider}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    providers.to_vec(),
                );
                return;
            }
        }
    };

    let key = PluginServiceBindingKey {
        consumer: consumer.to_string(),
        service: import.id.clone(),
        api_version: import.api_version,
    };
    let methods =
        manifests
            .get(&provider)
            .and_then(|manifest| {
                manifest.services.exports.iter().find(|export| {
                    export.id == import.id && export.api_version == import.api_version
                })
            })
            .map(|export| {
                export
                    .methods
                    .iter()
                    .cloned()
                    .map(|method| (method.id.clone(), method))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
    plan.bindings.insert(
        key,
        PluginServiceBinding {
            consumer: consumer.to_string(),
            provider: provider.clone(),
            service: import.id.clone(),
            api_version: import.api_version,
            optional: import.optional,
            methods,
        },
    );
    // A resolved optional service is optional only with respect to absence.
    // Once bound, its provider must initialize first so the consumer can call
    // it safely from meta/init.
    plan.activation_dependencies
        .entry(consumer.to_string())
        .or_default()
        .insert(provider);
}

fn block(
    plan: &mut PluginServiceResolutionPlan,
    plugin_id: &str,
    code: &'static str,
    message: String,
    dependencies: Vec<String>,
) {
    // Keep the first declaration-order diagnostic stable. The full manifest is
    // still available in inspect for any additional imports.
    plan.blocked
        .entry(plugin_id.to_string())
        .or_insert_with(|| PluginServiceResolutionBlock {
            plugin_id: plugin_id.to_string(),
            code,
            message,
            dependencies,
        });
}
