use std::sync::Arc;

use agena_runtime_config::ResolvedProviderConfig;

use crate::{
    AuthMethodRegistry, CredentialVault, ManagedCredential, ProviderAuthMethod, ProviderError,
};

/// Validate and bind a saved provider to its active credential in the host's vault.
pub fn managed_provider_credential(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    registry: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
) -> Result<ManagedCredential, ProviderError> {
    let method = registry.validate_provider_config(provider_id, config)?;
    let credential = credential_for_config(config, method, vault, false);
    credential.validate_binding()?;
    Ok(credential)
}

pub(super) fn credential_for_config(
    config: &ResolvedProviderConfig,
    method: Arc<dyn ProviderAuthMethod>,
    vault: Arc<CredentialVault>,
    allow_staged: bool,
) -> ManagedCredential {
    ManagedCredential::with_lifecycle(
        method,
        vault,
        config.auth.credential_id.clone(),
        config.auth.config.clone(),
        config.endpoint.base_url.clone(),
        allow_staged,
    )
}
