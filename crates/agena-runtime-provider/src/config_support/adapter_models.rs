use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use agena_domain::{AdapterId, Model, ModelId};
use agena_provider::{
    DraftProviderModelListingRequest, ProviderAdapterOverlay, ProviderConfigDraft, ProviderOverlay,
    normalized_catalog_model_id,
};
pub use agena_provider::{
    ProviderAdapterModelsEntry as ProviderAdapterModelsResult, ProviderAdapterModelsListing,
};
use agena_runtime_config::{ProviderKind, RawConfig, ResolvedProviderConfig};

use super::credential_store::credential_for_config;
use crate::{AuthMethodRegistry, CredentialVault, ManagedCredential, ProviderError};

/// Phase-one adapter settings and the host-owned auth handle for a model probe.
#[derive(Debug, Clone)]
pub struct ProviderAdapterModelsTarget {
    /// Target provider identifier.
    pub provider_id: String,
    /// Resolved provider configuration scoped to the selected adapters.
    pub config: ResolvedProviderConfig,
    /// Managed credential handle used to authenticate probe requests.
    pub credential: ManagedCredential,
}

impl ProviderAdapterModelsTarget {
    /// Returns the enabled configured models for `adapter_id` without performing network discovery.
    pub fn configured_models(&self, adapter_id: &str) -> Vec<Model> {
        self.config
            .models
            .iter()
            .filter(|((adapter, _), config)| adapter == adapter_id && config.enabled)
            .map(|((_, model_id), config)| {
                let catalog_id = normalized_catalog_model_id(model_id);
                let mut model = Model::new(self.provider_id.as_str(), model_id.as_str());
                model.adapter_id = Some(AdapterId::new(adapter_id));
                model.catalog_model_id = (!catalog_id.is_empty()).then(|| ModelId::new(catalog_id));
                model.native_compaction = config.native_compaction;
                config
                    .definition
                    .apply_to_model(model, &Default::default(), &Default::default())
            })
            .collect()
    }
}

/// Resolve a draft using the same adapter validation and defaults as saved
/// configuration. An explicitly selected staged credential is usable here.
pub fn draft_provider_adapter_models_target(
    request: &DraftProviderModelListingRequest,
    registry: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
) -> Result<ProviderAdapterModelsTarget, ProviderError> {
    let provider_id = request.provider_id.trim();
    let adapter_ids = selected_adapter_ids(provider_id, &request.adapter_ids)?;
    let method = registry.require(&request.auth.method)?;
    let mut draft = ProviderConfigDraft {
        provider_id: provider_id.to_owned(),
        source_provider_id: request.source_provider_id.clone(),
        enabled: true,
        endpoint: request.endpoint.clone(),
        auth: request.auth.clone(),
        dialect: request.dialect.clone(),
        network: request.network,
        adapters: BTreeMap::new(),
    };
    let mut adapters = BTreeMap::new();
    for id in adapter_ids {
        let adapter = request.adapters.get(id).cloned().unwrap_or_default();
        let mut settings = adapter.settings.clone();
        settings.enabled.get_or_insert(true);
        if let Some(edit) = &adapter.user_agent_edit {
            settings.user_agent = edit.user_agent().map(str::to_owned);
            settings
                .extra_headers
                .retain(|name, _| !name.eq_ignore_ascii_case("user-agent"));
        } else if settings.user_agent.is_none() {
            settings.user_agent = adapter
                .configured_user_agent
                .as_ref()
                .and_then(|saved| saved.user_agent.clone());
        }
        adapters.insert(id.to_owned(), settings);
        draft.adapters.insert(id.to_owned(), adapter);
    }

    let overlay = draft
        .to_provider_overlay_for_save(adapters, Some(method.descriptor()))
        .map_err(|error| ProviderError::Config(error.to_string()))?;
    let config = resolve_probe_overlay(provider_id, overlay)?;
    let method = registry.validate_provider_config(provider_id, &config)?;
    let credential = credential_for_config(&config, method, vault, true);
    if credential.credential_id().is_some() {
        credential.validate_binding()?;
    }
    Ok(ProviderAdapterModelsTarget {
        provider_id: provider_id.to_owned(),
        config,
        credential,
    })
}

/// Builds a `ProviderAdapterModelsTarget` for an already saved provider configuration and selected adapters.
pub fn saved_provider_adapter_models_target(
    provider_id: &str,
    resolved: &ResolvedProviderConfig,
    adapter_ids: &[String],
    registry: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
) -> Result<ProviderAdapterModelsTarget, ProviderError> {
    let provider_id = provider_id.trim();
    let adapter_ids = selected_adapter_ids(provider_id, adapter_ids)?;
    registry.validate_provider_config(provider_id, resolved)?;

    let mut config = resolved.clone();
    config.adapters.clear();
    let mut defaults = BTreeMap::new();
    for id in adapter_ids {
        let kind: ProviderKind = id.parse()?;
        if let Some(adapter) = resolved.adapters.get(&kind) {
            config.adapters.insert(kind, adapter.clone());
        } else {
            defaults.insert(
                id.to_owned(),
                ProviderAdapterOverlay {
                    enabled: Some(true),
                    ..Default::default()
                },
            );
        }
    }
    if !defaults.is_empty() {
        config.adapters.extend(
            resolve_probe_overlay(
                provider_id,
                ProviderOverlay {
                    adapters: defaults,
                    ..Default::default()
                },
            )?
            .adapters,
        );
    }
    config.models.retain(|(adapter, _), _| {
        adapter
            .parse::<ProviderKind>()
            .is_ok_and(|kind| config.adapters.contains_key(&kind))
    });
    let method = registry.validate_provider_config(provider_id, &config)?;
    let credential = credential_for_config(&config, method, vault, false);
    Ok(ProviderAdapterModelsTarget {
        provider_id: provider_id.to_owned(),
        config,
        credential,
    })
}

fn selected_adapter_ids<'a>(
    provider_id: &str,
    adapter_ids: &'a [String],
) -> Result<BTreeSet<&'a str>, ProviderError> {
    if provider_id.is_empty()
        || provider_id.contains('/')
        || provider_id.chars().any(char::is_control)
    {
        return Err(ProviderError::Config(
            "model listing requires a valid provider ID".into(),
        ));
    }
    let ids: BTreeSet<_> = adapter_ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    if ids.is_empty() {
        return Err(ProviderError::Config(
            "model listing requires explicit adapter IDs".into(),
        ));
    }
    Ok(ids)
}

fn resolve_probe_overlay(
    provider_id: &str,
    overlay: ProviderOverlay,
) -> Result<ResolvedProviderConfig, ProviderError> {
    let mut raw = RawConfig::default();
    raw.providers
        .providers
        .insert(provider_id.to_owned(), overlay);
    raw.resolve()?.providers.remove(provider_id).ok_or_else(|| {
        ProviderError::Internal("model probe configuration did not resolve a provider".into())
    })
}
