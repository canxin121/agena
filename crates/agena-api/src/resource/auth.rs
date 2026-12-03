//! Provider/authentication values have one shared wire definition.
pub use agena_session_api::management::provider::*;

#[cfg(test)]
mod tests {
    use agena_provider::ProviderConfigDraft;
    use serde_json::{from_value, json, to_value};

    use super::*;
    use crate::ApiError;
    use crate::commands::{Command, CommandResult};
    use crate::management::{ManagementCommand, ProviderCommand};

    #[test]
    fn studio_command_params_match_the_rest_request_dtos() {
        let draft = to_value(ProviderConfigDraft::new_empty()).unwrap();
        let adapter = json!({"adapter_id": "openai_responses", "enabled": true, "models": []});
        let save_draft = json!({
            "draft": draft, "adapter_models": [adapter], "selected_adapter_ids": ["openai_responses"],
            "selected_model_keys": [], "model_config_values": {}
        });
        let save_adapter = json!({"draft": draft, "adapter": adapter});
        let save_model = json!({
            "draft": draft, "adapter_id": "openai_responses", "model_id": "example-model",
            "value": {"enabled": true}
        });
        let delete_provider = json!({"provider_id": "example", "delete_credential": true});
        let delete_adapter = json!({"draft": draft, "adapter_id": "openai_responses"});
        let delete_model = json!({
            "draft": draft, "adapter_id": "openai_responses", "model_id": "example-model"
        });
        let cases = [
            (
                ProviderCommand::SaveDraft(
                    from_value::<ProviderStudioSaveDraftRequest>(save_draft.clone()).unwrap(),
                ),
                "save_draft",
                save_draft,
            ),
            (
                ProviderCommand::SaveAdapter(
                    from_value::<ProviderStudioSaveAdapterRequest>(save_adapter.clone()).unwrap(),
                ),
                "save_adapter",
                save_adapter,
            ),
            (
                ProviderCommand::SaveModel(
                    from_value::<ProviderStudioSaveModelRequest>(save_model.clone()).unwrap(),
                ),
                "save_model",
                save_model,
            ),
            (
                ProviderCommand::DeleteProvider(
                    from_value::<ProviderStudioDeleteProviderRequest>(delete_provider.clone())
                        .unwrap(),
                ),
                "delete_provider",
                delete_provider,
            ),
            (
                ProviderCommand::DeleteAdapter(
                    from_value::<ProviderStudioDeleteAdapterRequest>(delete_adapter.clone())
                        .unwrap(),
                ),
                "delete_adapter",
                delete_adapter,
            ),
            (
                ProviderCommand::DeleteModel(
                    from_value::<ProviderStudioDeleteModelRequest>(delete_model.clone()).unwrap(),
                ),
                "delete_model",
                delete_model,
            ),
        ];
        for (operation, method, body) in cases {
            let command = Command::from(ManagementCommand::Providers(operation));
            let wire = json!({"method": "management", "params": {"domain": "providers",
                "request": {"method": method, "params": body}}});
            assert_eq!(to_value(command).unwrap(), wire);
            assert_eq!(
                to_value(from_value::<Command>(wire.clone()).unwrap()).unwrap(),
                wire
            );
        }
    }

    #[test]
    fn studio_draft_requests_reject_legacy_fields_and_private_auth_config() {
        let mut draft = to_value(ProviderConfigDraft::new_empty()).unwrap();
        assert!(
            from_value::<ProviderStudioSaveDraftRequest>(json!({
                "draft": draft, "adapter_model_lists": []
            }))
            .is_err()
        );

        let request: ProviderStudioSaveDraftRequest = from_value(json!({"draft": draft})).unwrap();
        assert_eq!(
            to_value(request).unwrap(),
            json!({
                "draft": draft, "adapter_models": [], "selected_adapter_ids": [],
                "selected_model_keys": [], "model_config_values": {}
            })
        );

        for field in ["api_key", "flow_state"] {
            draft["auth"]["config"] = json!({"nested": [{(field): "private"}]});
            assert!(
                from_value::<ProviderStudioDraftModelsRequest>(json!({
                    "draft": draft, "adapter_ids": ["openai_responses"]
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn studio_command_result_has_the_shared_save_result_body() {
        for body in [
            json!({"kind": "provider_draft_saved", "provider_id": "example"}),
            json!({"kind": "provider_draft_saved", "provider_id": "example",
                "promoted_credential_id": "cred_example"}),
            json!({"kind": "adapter_saved", "provider_id": "example", "adapter_id": "openai_responses"}),
            json!({"kind": "model_saved", "provider_id": "example",
                "adapter_id": "openai_responses", "model_id": "example-model"}),
            json!({"kind": "provider_deleted", "provider_id": "example"}),
            json!({"kind": "adapter_deleted", "provider_id": "example", "adapter_id": "openai_responses"}),
            json!({"kind": "model_deleted", "provider_id": "example",
                "adapter_id": "openai_responses", "model_id": "example-model"}),
        ] {
            let response: ProviderStudioSaveResult = from_value(body.clone()).unwrap();
            let result = CommandResult::Data(to_value(response).unwrap());
            assert_eq!(
                to_value(result).unwrap(),
                json!({"result": "data", "data": body})
            );
        }
    }

    #[test]
    fn studio_validation_response_exposes_a_user_problem_and_optional_field_path() {
        let response = ProviderStudioSaveValidationResponse {
            problem: ApiError::bad_request("The provider draft is invalid.").problem,
            validation: ProviderStudioValidationProblem {
                field: ProviderStudioValidationField::EndpointBaseUrl,
                path: None,
                message: "Enter an HTTPS endpoint.".to_owned(),
            },
        };
        let wire = to_value(&response).unwrap();
        assert_eq!(wire["problem"]["code"], "request.invalid");
        assert!(wire["problem"].get("model").is_none());
        assert_eq!(
            wire["validation"],
            json!({
                "field": "endpoint_base_url", "message": "Enter an HTTPS endpoint."
            })
        );
        assert_eq!(
            from_value::<ProviderStudioSaveValidationResponse>(wire).unwrap(),
            response
        );
    }
}
