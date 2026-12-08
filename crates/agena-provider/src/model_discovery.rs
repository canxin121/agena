//! Provider-wide model discovery, with route provenance and partial failures.

use agena_domain::{AdapterId, Model};
use serde::{Deserialize, Serialize};

/// Origin of a model entry returned by provider-wide model discovery.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelDiscoverySource {
    /// Discovered dynamically from the provider's remote listing API.
    ProviderDiscovery,
    /// Supplied statically from local provider configuration.
    Configured,
}

/// A discovered model paired with its discovery provenance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredProviderModel {
    #[serde(flatten)]
    pub model: Model,
    pub source: ModelDiscoverySource,
}

/// Outcome of model discovery for a single provider adapter.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdapterDiscoveryStatus {
    /// Remote model listing succeeded for this adapter.
    Discovered,
    /// Adapter does not support remote discovery; only configured models were returned.
    ConfiguredOnly,
    /// Remote model listing failed; see `AdapterModelDiscovery::warning`.
    Failed,
}

/// Per-adapter discovery outcome and optional warning message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterModelDiscovery {
    pub adapter_id: Option<AdapterId>,
    pub status: AdapterDiscoveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Aggregated model discovery result across all adapters of a provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelDiscovery {
    pub models: Vec<DiscoveredProviderModel>,
    pub adapters: Vec<AdapterModelDiscovery>,
    /// All requested remote discoveries succeeded. Configured-only adapters
    /// remain explicitly identified; completeness does not assert API access.
    pub complete: bool,
}

impl ProviderModelDiscovery {
    /// Wraps a flat list of discovered models as a complete discovery result.
    pub fn from_models(models: Vec<Model>) -> Self {
        Self {
            models: models
                .into_iter()
                .map(|model| DiscoveredProviderModel {
                    model,
                    source: ModelDiscoverySource::ProviderDiscovery,
                })
                .collect(),
            adapters: Vec::new(),
            complete: true,
        }
    }
}
