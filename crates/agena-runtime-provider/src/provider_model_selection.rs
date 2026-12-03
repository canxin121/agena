//! Runtime-owned projections for configured provider model selection.
//!
//! This module deliberately stops at stable domain models.  Provider adapter
//! capability and catalog decoration remain concrete composition adapters, but
//! the no-network route selection policy belongs to Runtime alongside
//! the resolved provider configuration values.

use agena_domain::{AdapterId, Model};
use agena_runtime_config::{ProviderKind, ResolvedProviderConfig};

use crate::provider::auth::registry::protocol_name;

/// Project enabled configured routes without constructing a provider adapter
/// or performing network discovery.
pub fn configured_local_models(
    provider_id: &str,
    configured: &ResolvedProviderConfig,
) -> Vec<Model> {
    configured
        .models
        .iter()
        .filter_map(|((adapter_id, model_id), config)| {
            let kind: ProviderKind = adapter_id.parse().ok()?;
            if model_id.trim().is_empty() || !configured.adapters.get(&kind)?.enabled {
                return None;
            }
            let mut model = Model::new(provider_id, model_id.as_str());
            model.adapter_id = Some(AdapterId::new(adapter_id.as_str()));
            model.native_compaction = config.native_compaction;
            Some(model)
        })
        .collect()
}

/// Return enabled adapter IDs in stable order for catalog/provider adapters.
pub fn configured_enabled_adapter_ids(configured: &ResolvedProviderConfig) -> Vec<String> {
    let mut enabled_adapter_ids = configured
        .adapters
        .iter()
        .filter(|(_, adapter)| adapter.enabled)
        .map(|(&kind, _)| protocol_name(kind).to_owned())
        .collect::<Vec<_>>();
    enabled_adapter_ids.sort();
    enabled_adapter_ids
}
