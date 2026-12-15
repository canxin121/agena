use std::collections::BTreeMap;

use agena_provider::{
    DraftProviderModelListingRequest, ProviderConfiguredAdapterUserAgent, ProviderConfiguredAuth,
};
use agena_runtime_config::{
    HttpProviderAdapterConfig, ProviderAdapterDefinition, ProviderKind, ResolvedProviderConfig,
};
use agena_runtime_provider_adapters::config_support::registry::{
    ProviderAdapterModelsTarget, draft_provider_adapter_models_target,
    saved_provider_adapter_models_target,
};

use super::AgenaRuntime;

fn adapter_id(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama => "ollama",
        ProviderKind::OpenAiResponses => "openai_responses",
        ProviderKind::OpenAiChatCompletions => "openai_chat_completions",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::GeminiInteractions => "gemini_interactions",
        ProviderKind::Gitlab => "gitlab",
        ProviderKind::AmazonBedrock => "amazon_bedrock",
    }
}

fn configured_adapter_user_agent(
    definition: &ProviderAdapterDefinition,
) -> Option<ProviderConfiguredAdapterUserAgent> {
    fn project<T>(config: &HttpProviderAdapterConfig<T>) -> ProviderConfiguredAdapterUserAgent {
        ProviderConfiguredAdapterUserAgent {
            user_agent: config.user_agent.clone(),
            has_extra_user_agent_header: config
                .extra_headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("user-agent")),
        }
    }

    Some(match definition {
        ProviderAdapterDefinition::OpenAiResponses(config) => project(config),
        ProviderAdapterDefinition::OpenAiChatCompletions(config) => project(config),
        ProviderAdapterDefinition::Anthropic(config) => project(config),
        ProviderAdapterDefinition::Gemini(config) => project(config),
        ProviderAdapterDefinition::GeminiInteractions(config) => project(config),
        ProviderAdapterDefinition::Ollama(_)
        | ProviderAdapterDefinition::Gitlab(_)
        | ProviderAdapterDefinition::AmazonBedrock(_) => return None,
    })
}

#[async_trait::async_trait]
impl agena_provider::ProviderCatalog for AgenaRuntime {
    fn list_providers(&self) -> Vec<agena_provider::ProviderCatalogEntry> {
        let snapshot = self.current_snapshot();
        snapshot
            .provider_availability()
            .into_keys()
            .map(|provider_id| {
                let adapters = snapshot
                    .provider_configs()
                    .get(&provider_id)
                    .map(|provider| {
                        let mut adapters = provider
                            .adapters
                            .iter()
                            .map(|(&kind, adapter)| {
                                let id = adapter_id(kind);
                                agena_provider::ProviderAdapterSummary {
                                    adapter_id: id.to_owned(),
                                    enabled: adapter.enabled,
                                    configured_model_count: provider
                                        .models
                                        .keys()
                                        .filter(|(route_adapter, _)| route_adapter == id)
                                        .count(),
                                }
                            })
                            .collect::<Vec<_>>();
                        adapters.sort_by(|left, right| left.adapter_id.cmp(&right.adapter_id));
                        adapters
                    })
                    .unwrap_or_default();
                agena_provider::ProviderCatalogEntry {
                    provider_id: agena_domain::ProviderId::new(provider_id),
                    adapters,
                }
            })
            .collect()
    }

    fn contains_provider(&self, provider_id: &agena_domain::ProviderId) -> bool {
        let provider_key: &str = provider_id.as_ref();
        self.current_snapshot()
            .provider_registry()
            .get(provider_key)
            .is_some()
    }

    fn configured_routing(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Option<agena_provider::ProviderConfiguredRouting> {
        let provider_key: &str = provider_id.as_ref();
        let snapshot = self.current_snapshot();
        let provider = snapshot.provider_configs().get(provider_key)?;
        let mut adapters = provider
            .adapters
            .iter()
            .map(|(&kind, adapter)| {
                let id = adapter_id(kind);
                let models = provider
                    .models
                    .iter()
                    .filter(|((route_adapter, _), _)| route_adapter == id)
                    .map(|((_, model_id), config)| (model_id.clone(), config.definition.clone()))
                    .collect::<BTreeMap<_, _>>();
                agena_provider::ProviderConfiguredAdapterModels {
                    adapter_id: id.to_owned(),
                    enabled: adapter.enabled,
                    model_ids: models.keys().cloned().collect(),
                    models,
                }
            })
            .collect::<Vec<_>>();
        adapters.sort_by(|left, right| left.adapter_id.cmp(&right.adapter_id));
        Some(agena_provider::ProviderConfiguredRouting {
            provider_id: provider_id.clone(),
            adapters,
        })
    }

    fn configured_editor(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Option<agena_provider::ProviderConfiguredEditor> {
        let provider_key: &str = provider_id.as_ref();
        let snapshot = self.current_snapshot();
        // Provider Studio writes to the global file.
        let provider = snapshot
            .global_provider_configs()
            .get(provider_key)
            .or_else(|| snapshot.provider_configs().get(provider_key))?;
        let auth = provider.auth.redacted();
        let credential_summary = auth.credential_id.as_ref().and_then(|id| {
            match snapshot.credential_vault().get(id) {
                Ok(stored) => stored.filter(|stored| stored.method_id == auth.method).map(|stored| stored.summary),
                Err(error) => {
                    tracing::warn!(credential_id = %id, %error, "could not read provider credential summary");
                    None
                }
            }
        });
        let adapter_user_agents = provider
            .adapters
            .iter()
            .filter_map(|(&kind, adapter)| {
                configured_adapter_user_agent(&adapter.definition)
                    .map(|user_agent| (adapter_id(kind).to_owned(), user_agent))
            })
            .collect();
        Some(agena_provider::ProviderConfiguredEditor {
            provider_id: provider_key.to_owned(),
            enabled: provider.enabled,
            endpoint: provider.endpoint.clone(),
            auth: ProviderConfiguredAuth {
                method: auth.method,
                credential_id: auth.credential_id,
                credential_summary,
                config: auth.config,
            },
            dialect: provider.dialect.clone(),
            request_timeout_secs: provider.network.request_timeout_secs,
            connect_timeout_secs: provider.network.connect_timeout_secs,
            adapter_user_agents,
        })
    }

    fn configured_local_models(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Result<Vec<agena_domain::Model>, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .configured_local_models(provider_id.as_ref())
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }

    fn default_model(
        &self,
    ) -> Result<Option<agena_domain::ModelRef>, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .resolve_default_model()
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }

    fn default_selection(&self) -> agena_domain::ExecutionSelection {
        self.current_snapshot().default_selection()
    }

    fn resolve_model_target(
        &self,
        target: &str,
        model: Option<&str>,
    ) -> Result<agena_domain::ModelRef, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .resolve_model_target(target, model)
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }

    fn model_execution_options(
        &self,
        model: &agena_domain::ModelRef,
    ) -> Result<agena_provider::ProviderModelExecutionOptions, agena_provider::ProviderCatalogError>
    {
        let snapshot = self.current_snapshot();
        let registry = snapshot.provider_registry();
        registry.get(model.provider_id.as_ref()).ok_or_else(|| {
            agena_provider::ProviderCatalogError::NotFound(model.provider_id.to_string())
        })?;
        Ok(agena_provider::ProviderModelExecutionOptions {
            capabilities: registry
                .model_capabilities(model)
                .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))?,
            thinking_modes: registry
                .model_thinking_modes(model)
                .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))?,
            speed_modes: registry
                .model_speed_modes(model)
                .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))?,
            metadata: registry
                .model_metadata(model)
                .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))?,
        })
    }

    async fn list_models(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Result<Vec<agena_domain::Model>, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .list_provider_models(provider_id.as_ref())
            .await
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }

    async fn discover_models(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Result<agena_provider::ProviderModelDiscovery, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .discover_provider_models(provider_id.as_ref())
            .await
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }

    async fn list_provider_draft_models(
        &self,
        request: DraftProviderModelListingRequest,
    ) -> Result<agena_provider::ProviderAdapterModelsListing, agena_provider::ProviderCatalogError>
    {
        let snapshot = self.current_snapshot();
        let global = snapshot.global_providers();
        let workspace = snapshot.workspace_providers();
        let source = request.source_provider_id.as_deref().and_then(|id| {
            [global, workspace].into_iter().find_map(|scope| {
                scope
                    .configs
                    .get(id)
                    .map(|config| (scope.auth_methods, config))
            })
        });
        let auth_methods =
            source.map_or_else(|| snapshot.studio_auth_methods(), |(methods, _)| methods);
        let mut target = draft_provider_adapter_models_target(
            &request,
            auth_methods,
            snapshot.credential_vault(),
        )
        .map_err(|error| agena_provider::ProviderCatalogError::invalid_request_error(&error))?;
        if let Some((saved_methods, saved)) = source {
            inherit_draft_saved_settings(
                &mut target,
                saved,
                &request,
                saved_methods,
                snapshot.credential_vault(),
            )
            .map_err(|error| agena_provider::ProviderCatalogError::invalid_request_error(&error))?;
        }
        self.list_adapter_models_target(target, snapshot).await
    }

    async fn list_saved_adapter_models(
        &self,
        provider_id: &agena_domain::ProviderId,
        adapter_ids: Vec<String>,
    ) -> Result<agena_provider::ProviderAdapterModelsListing, agena_provider::ProviderCatalogError>
    {
        let provider_key: &str = provider_id.as_ref();
        let snapshot = self.current_snapshot();
        let scope = snapshot.workspace_providers();
        let resolved = scope.configs.get(provider_key).ok_or_else(|| {
            agena_provider::ProviderCatalogError::NotFound(provider_id.to_string())
        })?;
        let target = saved_provider_adapter_models_target(
            provider_key,
            resolved,
            &adapter_ids,
            scope.auth_methods,
            snapshot.credential_vault(),
        )
        .map_err(|error| agena_provider::ProviderCatalogError::invalid_request_error(&error))?;
        self.list_adapter_models_target(target, snapshot).await
    }
}

fn inherit_draft_saved_settings(
    target: &mut ProviderAdapterModelsTarget,
    saved: &ResolvedProviderConfig,
    request: &DraftProviderModelListingRequest,
    auth_methods: &agena_runtime_provider::AuthMethodRegistry,
    vault: std::sync::Arc<agena_runtime_provider::CredentialVault>,
) -> Result<(), agena_runtime_provider::ProviderError> {
    // Saved adapter settings, extra headers, and redacted inline secrets may
    // carry route-specific credentials; keep them strictly on the saved route.
    if target.config.endpoint != saved.endpoint || target.config.dialect != saved.dialect {
        return Ok(());
    }
    let same_auth_method = target.config.auth.method == saved.auth.method;
    if same_auth_method && target.config.auth.credential_id.is_none() {
        let mut restored_secret = false;
        for (key, value) in &request.auth.config {
            if agena_provider::is_sensitive_auth_config_key(key)
                && value.as_str() == Some(agena_provider::REDACTED_CONFIG_VALUE)
                && let Some(saved_value) = saved.auth.config.get(key)
                && saved_value.as_str() != Some(agena_provider::REDACTED_CONFIG_VALUE)
            {
                target
                    .config
                    .auth
                    .config
                    .insert(key.clone(), saved_value.clone());
                restored_secret = true;
            }
        }
        if restored_secret {
            let method =
                auth_methods.validate_provider_config(&target.provider_id, &target.config)?;
            target.credential = agena_runtime_provider::ManagedCredential::new(
                method,
                vault,
                None,
                target.config.auth.config.clone(),
                target.config.endpoint.base_url.clone(),
            );
        }
    }

    fn inherit<T: Clone + PartialEq>(
        draft: &mut HttpProviderAdapterConfig<T>,
        saved: &HttpProviderAdapterConfig<T>,
        inherit_options: bool,
        inherit_extra_headers: bool,
        user_agent_edited: bool,
    ) {
        if inherit_options {
            draft.options = saved.options.clone();
        }
        if draft.user_agent.is_none() && !user_agent_edited {
            draft.user_agent.clone_from(&saved.user_agent);
        }
        if inherit_extra_headers {
            for (name, value) in &saved.extra_headers {
                if !draft
                    .extra_headers
                    .keys()
                    .any(|header| header.eq_ignore_ascii_case(name))
                {
                    draft.extra_headers.insert(name.clone(), value.clone());
                }
            }
        }
    }

    use ProviderAdapterDefinition::*;
    for (kind, adapter) in &mut target.config.adapters {
        let Some(saved_adapter) = saved.adapters.get(kind) else {
            continue;
        };
        let request_adapter = request.adapters.get(adapter_id(*kind));
        let edited = request_adapter.is_some_and(|adapter| adapter.user_agent_edit.is_some());
        let inherit_options = request_adapter.is_none_or(|adapter| {
            adapter.settings == agena_provider::ProviderAdapterOverlay::default()
        });
        match (&mut adapter.definition, &saved_adapter.definition) {
            (OpenAiResponses(draft), OpenAiResponses(saved)) => {
                inherit(draft, saved, inherit_options, same_auth_method, edited)
            }
            (OpenAiChatCompletions(draft), OpenAiChatCompletions(saved)) => {
                inherit(draft, saved, inherit_options, same_auth_method, edited)
            }
            (Anthropic(draft), Anthropic(saved)) => {
                inherit(draft, saved, inherit_options, same_auth_method, edited)
            }
            (Gemini(draft), Gemini(saved)) => {
                inherit(draft, saved, inherit_options, same_auth_method, edited)
            }
            (GeminiInteractions(draft), GeminiInteractions(saved)) => {
                inherit(draft, saved, inherit_options, same_auth_method, edited)
            }
            _ => {}
        }
    }
    Ok(())
}
