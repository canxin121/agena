//! Configuration layer mapping, provider model conversion, and Provider Studio error mapping.

use std::path::PathBuf;

use agena_api::{
    management::provider::{
        ProviderAdapterModelsResource, ProviderAvailabilityStatus, ProviderStudioValidationProblem,
    },
    resource::ProviderSummaryResource,
};
use agena_client::{AgenaClient, ClientError};
use anyhow::{Context, Result, bail};

pub(super) fn provider_model_from_resource(
    model: agena_api::resource::ProviderModelResource,
) -> Result<agena_domain::Model> {
    let metadata = model.metadata;
    Ok(agena_domain::Model {
        provider_id: agena_domain::ProviderId::try_new(model.provider_id)?,
        adapter_id: model
            .adapter_id
            .map(agena_domain::AdapterId::try_new)
            .transpose()?,
        id: agena_domain::ModelId::try_new(model.id)?,
        catalog_model_id: model
            .catalog_model_id
            .map(agena_domain::ModelId::try_new)
            .transpose()?,
        display_name: model.display_name,
        native_compaction: model.native_compaction,
        // This local picker model intentionally carries only identity, labels,
        // modes, and limits. Capability decisions remain on the public resource.
        capabilities: Default::default(),
        metadata: agena_domain::ModelMetadata {
            lifecycle: metadata.lifecycle,
            limits: agena_domain::ModelTokenLimits {
                context_window_tokens: metadata.context_window_tokens,
                max_input_tokens: metadata.max_input_tokens,
                max_output_tokens: metadata.max_output_tokens,
            },
            description: metadata.description,
            knowledge_cutoff: metadata.knowledge_cutoff,
            release_date: metadata.release_date,
            last_updated: metadata.last_updated,
            open_weights: metadata.open_weights,
            supports_parallel_tool_calls: metadata.supports_parallel_tool_calls,
            supports_verbosity: metadata.supports_verbosity,
            default_verbosity: metadata.default_verbosity,
            verbosity_levels: metadata.verbosity_levels,
            provider_default_verbosity: metadata.provider_default_verbosity,
            default_temperature: metadata.default_temperature,
            default_top_p: metadata.default_top_p,
            default_top_k: metadata.default_top_k,
            assistant_reasoning_interleaved: metadata.assistant_reasoning_interleaved,
            assistant_reasoning_field: metadata.assistant_reasoning_field,
            output_modalities: metadata.output_modalities,
            pricing: metadata.pricing,
        },
        thinking_modes: model
            .thinking_modes
            .into_iter()
            .map(|mode| agena_domain::ModelThinkingMode {
                is_default: mode.is_default,
                display_name: mode.display_name,
                description: mode.description,
                preset: mode.preset,
                thinking: mode.thinking,
                request_override: mode.request_override,
                adapter_overrides: mode.adapter_overrides,
            })
            .collect(),
        speed_modes: model
            .speed_modes
            .into_iter()
            .map(|(name, mode)| {
                (
                    name,
                    agena_domain::ModelSpeedMode {
                        is_default: mode.is_default,
                        display_name: mode.display_name,
                        description: mode.description,
                        request_override: mode.request_override,
                        adapter_overrides: mode.adapter_overrides,
                    },
                )
            })
            .collect(),
    })
}

pub(super) fn permission_base_from_layer_response(
    layer: &str,
    response: &serde_json::Value,
) -> Result<agena_domain::PermissionConfig> {
    let base = if layer == "global" {
        response
            .get("default_value")
            .or_else(|| response.get("inherited_value"))
    } else {
        response.get("inherited_value")
    }
    .filter(|value| !value.is_null())
    .context("server did not provide permission defaults or parent configuration")?;
    let permission: agena_domain::PermissionConfig = serde_json::from_value(base.clone())
        .context("invalid permission defaults or parent configuration")?;
    permission
        .network
        .as_ref()
        .context("server did not provide the base network configuration")?;
    Ok(permission)
}

pub(super) fn config_sources_from_layer_responses(
    global: serde_json::Value,
    workspace: serde_json::Value,
    effective: serde_json::Value,
    applied_layers: Vec<String>,
) -> agena_api::resource::ConfigJsonSources {
    let config_path = global
        .get("config_path")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_default();
    let config_found = global
        .get("config_found")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let project_config_path = workspace
        .get("config_path")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_default();
    let project_config_found = workspace
        .get("config_found")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    agena_api::resource::ConfigJsonSources {
        config_path,
        config_found,
        project_config_path,
        project_config_found,
        applied_layers,
        file: global
            .get("value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        project_file: workspace
            .get("value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        defaults: global
            .get("default_value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        global_resolved: global
            .get("layer_value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        workspace_resolved: workspace
            .get("layer_value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        workspace_inherited: workspace
            .get("inherited_value")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        effective,
    }
}

pub(super) fn config_and_layers_from_resolved_response(
    value: serde_json::Value,
) -> Result<(serde_json::Value, Vec<String>)> {
    let effective = value
        .get("config")
        .cloned()
        .context("the resolved-config response has no `config` field")?;
    if !effective.is_object() {
        bail!("the resolved-config response contains a non-object `config` field");
    }
    let applied_layers = value
        .pointer("/meta/applied_layers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|layer| {
            layer
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    Ok((effective, applied_layers))
}

pub(super) async fn load_configured_provider_models(
    client: &AgenaClient,
    provider: &ProviderSummaryResource,
) -> Result<(Vec<ProviderAdapterModelsResource>, Vec<agena_domain::Model>)> {
    let configured = match client
        .list_configured_provider_adapter_models(&provider.provider_id)
        .await
    {
        Ok(response) => response.adapters,
        Err(error)
            if matches!(
                provider.availability,
                ProviderAvailabilityStatus::Unavailable { .. }
            ) =>
        {
            tracing::warn!(provider_id = %provider.provider_id, %error, "configured routes are unavailable");
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };
    let local_models = if provider.availability == ProviderAvailabilityStatus::Available {
        configured
            .iter()
            .filter(|adapter| adapter.enabled)
            .flat_map(|adapter| adapter.models.iter().cloned())
            .map(provider_model_from_resource)
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok((configured, local_models))
}

pub(crate) enum ProviderStudioSaveFailure {
    Validation(ProviderStudioValidationProblem),
    Other(agena_failure::UserProblem),
}

pub(super) fn provider_studio_client_error(error: ClientError) -> ProviderStudioSaveFailure {
    if let Some(validation) = error.provider_studio_validation() {
        ProviderStudioSaveFailure::Validation(validation.clone())
    } else if let Some(problem) = error.problem() {
        ProviderStudioSaveFailure::Other(problem.clone())
    } else {
        provider_studio_transport_error(error)
    }
}

pub(super) fn provider_studio_transport_error(
    error: impl std::fmt::Display,
) -> ProviderStudioSaveFailure {
    let diagnostic = error.to_string();
    tracing::error!(diagnostic = %diagnostic, "Provider Studio transport failed");
    let mut presentation = agena_failure::UserPresentation::validated_with_context(
        "tui.provider_studio_transport_failed",
        diagnostic.as_str(),
    );
    if presentation.fallback == "The request is invalid. Review the input and try again." {
        presentation = agena_failure::UserPresentation::new(
            "tui.provider_studio_transport_failed",
            "The Provider Studio transport diagnostic contained no safely displayable details; review the diagnostic log for the recorded failure id.",
        );
    }
    let failure = agena_failure::Failure::new(
        agena_failure::FailureCode::new("tui.provider_studio_transport_failed"),
        agena_failure::FailureCategory::DependencyUnavailable,
        agena_failure::FailureResponsibility::System,
        agena_failure::RetryDirective::AfterRefresh,
        agena_failure::RecoveryDirective::OpenSettings,
        agena_failure::FailureImpact::RequestRejected,
        presentation,
    );
    ProviderStudioSaveFailure::Other(failure.into())
}

#[cfg(test)]
mod config_sources_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_sources_separate_defaults_raw_layer_and_runtime_values() {
        let sources = config_sources_from_layer_responses(
            json!({"value":{"sandbox":false},"default_value":{"sandbox":true},"layer_value":{"sandbox":false,"resource_guard":true}}),
            json!({"value":{"resource_guard":false},"inherited_value":{"sandbox":false,"resource_guard":true},"layer_value":{"sandbox":false,"resource_guard":false}}),
            json!({"sandbox":true,"resource_guard":false}),
            vec!["environment".into()],
        );
        assert_eq!(sources.file, json!({"sandbox":false}));
        assert_eq!(sources.defaults, json!({"sandbox":true}));
        assert_eq!(sources.global_resolved, sources.workspace_inherited);
        assert_eq!(
            sources.workspace_resolved,
            json!({"sandbox":false,"resource_guard":false})
        );
        assert_eq!(
            sources.effective,
            json!({"sandbox":true,"resource_guard":false})
        );
    }

    #[test]
    fn permission_bases_use_global_defaults_and_only_real_workspace_parent_values() {
        let default = json!({"network":{"version":2,"default":"allow"}});
        let parent = json!({"network":{"version":2,"default":"deny"}});
        let response = json!({"default_value":default,"inherited_value":parent});
        let global = permission_base_from_layer_response("global", &response).unwrap();
        let workspace = permission_base_from_layer_response("workspace", &response).unwrap();
        assert_eq!(
            serde_json::to_value(global).unwrap()["network"]["default"],
            "allow"
        );
        assert_eq!(
            serde_json::to_value(workspace).unwrap()["network"]["default"],
            "deny"
        );
        assert!(
            permission_base_from_layer_response(
                "global",
                &json!({"default_value":null,"inherited_value":parent})
            )
            .is_err()
        );
        assert!(
            permission_base_from_layer_response("workspace", &json!({"default_value":default}))
                .is_err()
        );
        assert!(
            permission_base_from_layer_response("global", &json!({"inherited_value":default}))
                .is_ok()
        );
    }
}
