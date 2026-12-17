//! Read-only queries.
//!
//! The request contract lives in [`agena_session_api`] so
//! REST, WebSocket and plugin transports share one declaration. Only the
//! transport-facing result enum lives here.

pub use agena_session_api::queries::*;

use serde::{Deserialize, Serialize};

use crate::pagination::PaginatedResponse;
use crate::resource::{
    HealthResponse, PermissionRuleResource, ProviderAdapterModelsResponse, ProviderModelsResponse,
    ProviderSummaryResource, RuntimeStatusResponse, SessionResource, WorkspaceResource,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
/// Result of a [`Query`].
pub enum QueryResult {
    /// Domain handlers serialize their public resource at the wire boundary.
    Data(serde_json::Value),
    Parts(crate::live::SessionPartsResource),
    MessageIndex(crate::live::SessionMessageIndexResource),
    Content(agena_domain::ContentPage),
    ContentText(agena_domain::ContentTextPage),
    Health(HealthResponse),
    Runtime(RuntimeStatusResponse),
    Providers(Vec<ProviderSummaryResource>),
    ProviderModels(ProviderModelsResponse),
    ProviderAdapterModels(ProviderAdapterModelsResponse),
    Workspaces(PaginatedResponse<WorkspaceResource>),
    Workspace(WorkspaceResource),
    Sessions(PaginatedResponse<SessionResource>),
    Session(SessionResource),
    SessionState(crate::resource::SessionExecutionResource),
    SessionCost(agena_domain::SessionCostSummary),
    SessionTree(Vec<SessionResource>),
    SessionPlatforms(agena_assistant::PlatformInventory),
    PermissionRules(PaginatedResponse<PermissionRuleResource>),
    PermissionRule(PermissionRuleResource),
}

#[cfg(test)]
mod tests {
    use agena_provider::ProviderConfigDraft;
    use serde_json::{from_value, json, to_value};

    use super::*;
    use crate::management::ProviderQuery;
    use crate::resource::auth::{
        ProviderStudioCatalogTemplateRequest, ProviderStudioDraftModelsRequest,
        ProviderStudioModelDraftRequest, ProviderStudioModelDraftResponse,
    };

    #[test]
    fn studio_query_params_match_the_rest_request_dtos() {
        let draft = to_value(ProviderConfigDraft::new_empty()).unwrap();
        let draft_models = json!({"draft": draft, "adapter_ids": ["openai_responses"]});
        let model_draft = json!({
            "draft": draft, "adapter_id": "openai_responses", "model_id": "example-model",
            "provider_model": null
        });
        let catalog_template = json!({
            "provider_id": "example", "model_id": "example-model",
            "catalog_model_id": "catalog-model", "model_value": {"enabled": true}, "clear": true
        });
        let cases = [
            (
                ProviderQuery::DraftModels(
                    from_value::<ProviderStudioDraftModelsRequest>(draft_models.clone()).unwrap(),
                ),
                "draft_models",
                draft_models,
            ),
            (
                ProviderQuery::ModelDraft(
                    from_value::<ProviderStudioModelDraftRequest>(model_draft.clone()).unwrap(),
                ),
                "model_draft",
                model_draft,
            ),
            (
                ProviderQuery::CatalogTemplate(
                    from_value::<ProviderStudioCatalogTemplateRequest>(catalog_template.clone())
                        .unwrap(),
                ),
                "catalog_template",
                catalog_template,
            ),
        ];
        for (operation, method, body) in cases {
            let query = Query::from(ManagementQuery::Providers(operation));
            let wire = json!({"method": "management", "params": {"domain": "providers",
                "request": {"method": method, "params": body}}});
            assert_eq!(to_value(query).unwrap(), wire);
            assert_eq!(
                to_value(from_value::<Query>(wire.clone()).unwrap()).unwrap(),
                wire
            );
        }
    }

    #[test]
    fn studio_query_result_has_the_shared_model_draft_response_body() {
        for body in [
            json!({"value": {"enabled": true}}),
            json!({"value": {"enabled": true}, "catalog_defaults": {"enabled": false},
                "catalog_model_id": "catalog-model"}),
        ] {
            let response: ProviderStudioModelDraftResponse = from_value(body.clone()).unwrap();
            let result = QueryResult::Data(to_value(response).unwrap());
            assert_eq!(
                to_value(result).unwrap(),
                json!({"result": "data", "data": body})
            );
        }
    }
}
