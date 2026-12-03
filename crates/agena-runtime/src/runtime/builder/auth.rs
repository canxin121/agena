use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use agena_provider::{
    AuthMethodDescriptor, AuthResolveReason, AuthResolveRequest, AuthRevokeRequest, CredentialId,
    CredentialLifecycleState,
};
use agena_runtime_provider::{
    AuthFlowExecutionResult, AuthFlowStartInput, CredentialVault, ManagedCredential,
    ProviderAuthMethod, ProviderError, StoredCredential, StoredCredentialMetadata,
};
use anyhow::Context;

use super::AgenaRuntime;
use crate::{
    ProviderAvailabilityStatus, ResolvedProviderConfig, RuntimeAuthFlowContinue,
    RuntimeAuthFlowResult, RuntimeAuthFlowStart, RuntimeCredentialRecord, RuntimeProviderAuthError,
    RuntimeProviderAuthService, blocking::FILE_OPERATIONS, runtime::RuntimeSnapshot,
};

#[async_trait::async_trait]
impl RuntimeProviderAuthService for AgenaRuntime {
    fn list_auth_methods(&self) -> Vec<AuthMethodDescriptor> {
        self.current_snapshot()
            .studio_auth_methods()
            .list_descriptors()
    }

    fn provider_availability(&self) -> BTreeMap<String, ProviderAvailabilityStatus> {
        self.current_snapshot().provider_availability()
    }

    async fn list_credentials(
        &self,
    ) -> Result<Vec<RuntimeCredentialRecord>, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        let vault = snapshot.credential_vault();
        let records = FILE_OPERATIONS
            .run(move || vault.list_metadata())
            .await
            .context("provider credential vault worker failed")?
            .map_err(anyhow::Error::from)?;
        Ok(records
            .into_iter()
            .map(|metadata| credential_record(&snapshot, metadata))
            .collect())
    }

    async fn get_credential(
        &self,
        id: &CredentialId,
    ) -> Result<Option<RuntimeCredentialRecord>, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        Ok(read_credential(&snapshot, id)
            .await?
            .map(|stored| credential_record(&snapshot, stored.metadata())))
    }

    async fn delete_credential(&self, id: &CredentialId) -> Result<bool, RuntimeProviderAuthError> {
        let runtime = self.clone();
        let id = id.clone();
        // Finish revocation and reload even if the caller drops its request after deletion.
        tokio::spawn(async move {
            let snapshot = runtime.current_snapshot();
            let stored = read_credential(&snapshot, &id).await?;
            let deleted = if let Some(stored) = stored {
                let vault = snapshot.credential_vault();
                let deleted = FILE_OPERATIONS
                    .run({
                        let id = id.clone();
                        move || vault.delete(&id)
                    })
                    .await??;
                if deleted
                    && let Some((method, provider)) = credential_method(&snapshot, &stored.metadata())
                    && let Err(error) = method
                        .revoke(AuthRevokeRequest {
                            method_id: stored.method_id,
                            config: provider.map(|provider| provider.auth.config.clone()).unwrap_or_default(),
                            credential_payload: stored.payload,
                        })
                        .await
                {
                    tracing::warn!(credential_id = %id, %error, "provider credential revocation failed");
                }
                deleted
            } else {
                false
            };

            if !bound_providers(&snapshot, &id).is_empty()
                || !bound_providers(&runtime.current_snapshot(), &id).is_empty()
            {
                runtime.reload().await.context("failed to reload providers after credential removal")?;
            }
            Ok(deleted)
        })
        .await
        .context("provider credential deletion task failed")?
        .map_err(RuntimeProviderAuthError::Internal)
    }

    async fn refresh_credential(
        &self,
        id: &CredentialId,
    ) -> Result<RuntimeCredentialRecord, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        let stored = read_credential(&snapshot, id)
            .await?
            .ok_or_else(|| missing_credential(id))?;
        let (method, provider) =
            credential_method(&snapshot, &stored.metadata()).ok_or_else(|| {
                RuntimeProviderAuthError::InvalidInput(format!(
                    "auth method {} is unavailable for credential {id}",
                    stored.method_id
                ))
            })?;
        if !method.descriptor().supports_refresh {
            return Err(RuntimeProviderAuthError::InvalidInput(format!(
                "auth method {} does not support credential refresh",
                stored.method_id
            )));
        }
        let config = provider
            .map(|provider| provider.auth.config.clone())
            .unwrap_or_default();
        let base_url = provider.and_then(|provider| provider.endpoint.base_url.clone());
        let vault = snapshot.credential_vault();

        let metadata = match stored.state {
            CredentialLifecycleState::Active => {
                // Share the vault's refresh lock and CAS path with provider requests.
                if let Err(error) =
                    ManagedCredential::new(method, vault, Some(id.clone()), config, base_url)
                        .resolve_auth(true, AuthResolveReason::ManualRefresh)
                        .await
                {
                    // ManagedCredential reports a missing vault record as a configuration error.
                    if matches!(error, ProviderError::Config(_))
                        && read_credential(&snapshot, id).await?.is_none()
                    {
                        return Err(missing_credential(id));
                    }
                    return Err(credential_resolve_error(error));
                }
                read_credential(&snapshot, id)
                    .await?
                    .ok_or_else(|| missing_credential(id))?
                    .metadata()
            }
            CredentialLifecycleState::Staged { .. } => {
                refresh_staged_credential(vault, method, stored, config, base_url).await?
            }
        };
        Ok(credential_record(&self.current_snapshot(), metadata))
    }

    async fn promote_staged_credential(
        &self,
        id: &CredentialId,
    ) -> Result<RuntimeCredentialRecord, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        let vault = snapshot.credential_vault();
        let id = id.clone();
        let metadata = FILE_OPERATIONS
            .run(move || {
                vault
                    .promote_staged(&id)
                    .map(|credential| credential.metadata())
            })
            .await
            .context("provider credential vault worker failed")?
            .map_err(|error| match error {
                ProviderError::Config(message) => RuntimeProviderAuthError::NotFound(message),
                error => RuntimeProviderAuthError::Internal(error.into()),
            })?;
        Ok(credential_record(&self.current_snapshot(), metadata))
    }

    async fn start_auth_flow(
        &self,
        req: RuntimeAuthFlowStart,
    ) -> Result<RuntimeAuthFlowResult, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        let registry = snapshot.studio_auth_methods();
        let vault = snapshot.credential_vault();
        let existing_credential_id = req.target_provider_id.as_deref().and_then(|provider_id| {
            snapshot
                .global_provider_configs()
                .get(provider_id)
                .or_else(|| snapshot.provider_configs().get(provider_id))
                .filter(|provider| provider.auth.method == req.method_id)
                .and_then(|provider| provider.auth.credential_id.as_ref())
        });
        let existing_credential_id = if let Some(id) = existing_credential_id
            && let Some(method) = registry.get(&req.method_id)
        {
            read_credential(&snapshot, id)
                .await?
                .filter(|stored| {
                    stored.method_id == req.method_id
                        && stored.owner_plugin == method.descriptor().owner_plugin
                })
                .map(|stored| stored.id)
        } else {
            None
        };
        let result = self
            .auth_flows
            .start_flow(
                registry,
                &vault,
                AuthFlowStartInput {
                    method_id: req.method_id,
                    flow_id: req.flow_id,
                    config: req.config,
                    form_values: req.form_values,
                    redirect_uri: req.redirect_uri,
                    existing_credential_id,
                    staged: req.staged,
                },
            )
            .await?;
        Ok(flow_result(&self.current_snapshot(), result))
    }

    async fn continue_auth_flow(
        &self,
        flow_id: &str,
        req: RuntimeAuthFlowContinue,
    ) -> Result<RuntimeAuthFlowResult, RuntimeProviderAuthError> {
        let snapshot = self.current_snapshot();
        let result = self
            .auth_flows
            .continue_flow(
                snapshot.studio_auth_methods(),
                &snapshot.credential_vault(),
                flow_id,
                req,
            )
            .await?;
        Ok(flow_result(&self.current_snapshot(), result))
    }

    async fn cancel_auth_flow(&self, flow_id: &str) -> bool {
        self.auth_flows.cancel_flow(flow_id).await
    }
}

async fn read_credential(
    snapshot: &RuntimeSnapshot,
    id: &CredentialId,
) -> anyhow::Result<Option<StoredCredential>> {
    let vault = snapshot.credential_vault();
    let id = id.clone();
    Ok(FILE_OPERATIONS.run(move || vault.get(&id)).await??)
}

fn missing_credential(id: &CredentialId) -> RuntimeProviderAuthError {
    RuntimeProviderAuthError::NotFound(format!("credential {id} is missing or expired"))
}

fn credential_resolve_error(error: ProviderError) -> RuntimeProviderAuthError {
    match error {
        ProviderError::Config(message) => RuntimeProviderAuthError::InvalidInput(message),
        error => RuntimeProviderAuthError::Internal(error.into()),
    }
}

fn bound_providers(snapshot: &RuntimeSnapshot, id: &CredentialId) -> Vec<String> {
    snapshot
        .global_provider_configs()
        .iter()
        .chain(snapshot.provider_configs())
        .filter(|(_, provider)| provider.auth.credential_id.as_ref() == Some(id))
        .map(|(provider_id, _)| provider_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn credential_method<'a>(
    snapshot: &'a RuntimeSnapshot,
    credential: &StoredCredentialMetadata,
) -> Option<(
    Arc<dyn ProviderAuthMethod>,
    Option<&'a ResolvedProviderConfig>,
)> {
    for scope in [snapshot.global_providers(), snapshot.workspace_providers()] {
        let Some(method) = scope
            .auth_methods
            .get(&credential.method_id)
            .filter(|method| method.descriptor().owner_plugin == credential.owner_plugin)
        else {
            continue;
        };
        if let Some(provider) = scope.configs.values().find(|provider| {
            provider.auth.credential_id.as_ref() == Some(&credential.id)
                && provider.auth.method == credential.method_id
        }) {
            return Some((method, Some(provider)));
        }
    }
    let method = snapshot
        .studio_auth_methods()
        .get(&credential.method_id)
        .filter(|method| method.descriptor().owner_plugin == credential.owner_plugin)?;
    Some((method, None))
}

fn credential_record(
    snapshot: &RuntimeSnapshot,
    metadata: StoredCredentialMetadata,
) -> RuntimeCredentialRecord {
    let bound_providers = bound_providers(snapshot, &metadata.id);
    let refresh_supported = credential_method(snapshot, &metadata)
        .is_some_and(|(method, _)| method.descriptor().supports_refresh);
    RuntimeCredentialRecord {
        credential_id: metadata.id,
        method_id: metadata.method_id,
        owner_plugin: metadata.owner_plugin,
        state: metadata.state,
        summary: metadata.summary,
        bound_providers,
        refresh_supported,
        created_at_ms: metadata.created_at_ms,
        updated_at_ms: metadata.updated_at_ms,
    }
}

fn flow_result(
    snapshot: &RuntimeSnapshot,
    result: AuthFlowExecutionResult,
) -> RuntimeAuthFlowResult {
    RuntimeAuthFlowResult {
        flow_id: result.flow_id,
        method_id: result.method_id,
        step: result.step,
        credential: result
            .credential
            .map(|metadata| credential_record(snapshot, metadata)),
    }
}

async fn refresh_staged_credential(
    vault: Arc<CredentialVault>,
    method: Arc<dyn ProviderAuthMethod>,
    stored: StoredCredential,
    config: BTreeMap<String, serde_json::Value>,
    base_url: Option<String>,
) -> Result<StoredCredentialMetadata, RuntimeProviderAuthError> {
    // A staged credential cannot be loaded by a runtime provider's ManagedCredential.
    tokio::spawn(async move {
        let response = method
            .resolve_for_provider(
                AuthResolveRequest {
                    method_id: stored.method_id,
                    config,
                    credential_payload: Some(stored.payload.clone()),
                    force_refresh: true,
                    reason: AuthResolveReason::ManualRefresh,
                },
                base_url.as_deref(),
            )
            .await
            .map_err(credential_resolve_error)?;
        let id = stored.id.clone();
        let updated = FILE_OPERATIONS
            .run(move || {
                vault.cas_update_payload(
                    &stored.id,
                    stored.version,
                    response
                        .updated_credential_payload
                        .unwrap_or(stored.payload),
                    response.updated_summary,
                    Some(response.principal_fingerprint),
                )
            })
            .await
            .context("provider credential vault worker failed")?
            .map_err(anyhow::Error::from)?;
        updated.map(|record| record.metadata()).ok_or_else(|| {
            RuntimeProviderAuthError::NotFound(format!(
                "credential {id} changed or expired during refresh"
            ))
        })
    })
    .await
    .context("staged provider credential refresh task failed")?
}
