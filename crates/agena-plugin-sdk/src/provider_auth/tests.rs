use agena_domain::Model;
use serde_json::json;

use super::*;
use crate::{PluginErrorKind, PluginServiceDeclarations};

struct Handler;

#[async_trait]
impl ProviderAuthPluginHandler for Handler {
    async fn describe(
        &self,
        _: ProviderAuthDescribeRequest,
    ) -> PluginResult<ProviderAuthDescribeResponse> {
        Ok(ProviderAuthDescribeResponse { methods: vec![] })
    }

    async fn flow_start(&self, input: AuthFlowStartRequest) -> PluginResult<AuthFlowStep> {
        Ok(AuthFlowStep::Pending {
            flow_state: json!({ "flow": input.flow_id }),
            interval_secs: Some(1),
            message: None,
        })
    }

    async fn flow_continue(&self, input: AuthFlowContinueRequest) -> PluginResult<AuthFlowStep> {
        Ok(AuthFlowStep::Failed {
            message: input.flow_state.as_str().unwrap().into(),
            retryable: input.poll,
        })
    }

    async fn resolve(&self, input: AuthResolveRequest) -> PluginResult<AuthResolveResponse> {
        Ok(AuthResolveResponse {
            headers: [("authorization".into(), "fixture".into())].into(),
            query_params: Default::default(),
            endpoint_override: None,
            expires_at_ms: None,
            principal_fingerprint: input.method_id.to_string(),
            updated_credential_payload: input.credential_payload,
            updated_summary: None,
        })
    }

    async fn sign_request(&self, input: AuthSignRequest) -> PluginResult<AuthSignResponse> {
        Ok(AuthSignResponse {
            set_headers: [("x-signature".into(), input.body_sha256)].into(),
            remove_headers: vec![],
            principal_fingerprint: "signer".into(),
            updated_credential_payload: None,
            updated_summary: None,
        })
    }

    async fn discover_models(
        &self,
        input: AuthDiscoverModelsRequest,
    ) -> PluginResult<AuthDiscoverModelsResponse> {
        Ok(AuthDiscoverModelsResponse {
            models: vec![Model::new("test-provider", input.protocol)],
        })
    }

    async fn revoke(&self, input: AuthRevokeRequest) -> PluginResult<AuthRevokeResponse> {
        Ok(AuthRevokeResponse {
            revoked: input.credential_payload == json!({"revoke": true}),
        })
    }
}

fn invoke(method: &str, input: Value) -> PluginServiceInvokeInput {
    PluginServiceInvokeInput {
        service: PROVIDER_AUTH_SERVICE.into(),
        api_version: PROVIDER_AUTH_API_VERSION,
        method: method.into(),
        input,
    }
}

#[test]
fn export_compiles_all_method_contracts_and_advertises_optional_methods_independently() {
    for (signing, discovery, revoke) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        let export = provider_auth_export(signing, discovery, revoke);
        assert_eq!(export.id, "agena.provider_auth");
        assert_eq!(export.api_version, 1);
        let mut expected = vec![
            METHOD_DESCRIBE,
            METHOD_FLOW_START,
            METHOD_FLOW_CONTINUE,
            METHOD_RESOLVE,
        ];
        expected.extend(signing.then_some(METHOD_SIGN_REQUEST));
        expected.extend(discovery.then_some(METHOD_DISCOVER_MODELS));
        expected.extend(revoke.then_some(METHOD_REVOKE));
        assert_eq!(
            export
                .methods
                .iter()
                .map(|method| method.id.as_str())
                .collect::<Vec<_>>(),
            expected,
        );
        PluginServiceDeclarations {
            exports: vec![export],
            imports: vec![],
        }
        .validate()
        .unwrap();
    }
}

#[tokio::test]
async fn dispatch_round_trips_every_method_through_its_contract() {
    let cases = [
        (invoke(METHOD_DESCRIBE, json!({})), json!({"methods": []})),
        (
            invoke(
                METHOD_FLOW_START,
                json!({
                    "method_id": "test.auth.login", "flow_id": "device", "config": {},
                    "form_values": {"account": "test"}, "redirect_uri": null,
                }),
            ),
            json!({"kind": "pending", "flow_state": {"flow": "device"}, "interval_secs": 1, "message": null}),
        ),
        (
            invoke(
                METHOD_FLOW_CONTINUE,
                json!({
                    "method_id": "test.auth.login", "flow_id": "device", "flow_state": "wait",
                    "config": {}, "form_values": {}, "poll": true,
                }),
            ),
            json!({"kind": "failed", "message": "wait", "retryable": true}),
        ),
        (
            invoke(
                METHOD_RESOLVE,
                json!({
                    "method_id": "test.auth.login", "config": {}, "credential_payload": {"account": 7},
                    "force_refresh": false, "reason": "initial",
                }),
            ),
            json!({
                "headers": {"authorization": "fixture"}, "query_params": {}, "endpoint_override": null,
                "expires_at_ms": null, "principal_fingerprint": "test.auth.login",
                "updated_credential_payload": {"account": 7}, "updated_summary": null,
            }),
        ),
        (
            invoke(
                METHOD_SIGN_REQUEST,
                json!({
                    "method_id": "test.auth.login", "config": {}, "method": "POST", "url": "https://api.example.test",
                    "headers": {}, "body_sha256": "test-digest", "force_refresh": false,
                }),
            ),
            json!({
                "set_headers": {"x-signature": "test-digest"}, "remove_headers": [],
                "principal_fingerprint": "signer", "updated_credential_payload": null, "updated_summary": null,
            }),
        ),
        (
            invoke(
                METHOD_DISCOVER_MODELS,
                json!({
                    "method_id": "test.auth.login", "config": {}, "protocol": "openai_responses",
                }),
            ),
            json!({"models": [Model::new("test-provider", "openai_responses")]}),
        ),
        (
            invoke(
                METHOD_REVOKE,
                json!({
                    "method_id": "test.auth.login", "config": {}, "credential_payload": {"revoke": true},
                }),
            ),
            json!({"revoked": true}),
        ),
    ];
    let export = provider_auth_export(true, true, true);
    for (request, expected) in cases {
        let contract = export
            .methods
            .iter()
            .find(|method| method.id == request.method)
            .unwrap();
        contract.input.validate_value(&request.input).unwrap();
        let output = dispatch_provider_auth_service(&Handler, request)
            .await
            .unwrap();
        contract.output.validate_value(&output).unwrap();
        assert_eq!(output, expected, "{}", contract.id);
    }
}

#[tokio::test]
async fn dispatch_rejects_unknown_methods_services_versions_and_invalid_inputs() {
    for request in [
        invoke("unknown", json!({})),
        PluginServiceInvokeInput {
            service: "test.other".into(),
            ..invoke(METHOD_DESCRIBE, json!({}))
        },
        PluginServiceInvokeInput {
            api_version: 2,
            ..invoke(METHOD_DESCRIBE, json!({}))
        },
    ] {
        assert_eq!(
            dispatch_provider_auth_service(&Handler, request)
                .await
                .unwrap_err()
                .kind,
            PluginErrorKind::NotImplemented,
        );
    }
    assert_eq!(
        dispatch_provider_auth_service(&Handler, invoke(METHOD_RESOLVE, json!({})))
            .await
            .unwrap_err()
            .kind,
        PluginErrorKind::InvalidParams,
    );
}
