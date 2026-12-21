use std::collections::BTreeSet;

use agena_provider::{AuthFlowKind, AuthMethodId, AuthResolveReason};
use agena_runtime_provider::ManagedCredential;
use serde_json::json;

use crate::test_support::{TestAuth, TestEnv, summary};

#[test]
fn registers_nine_methods_with_valid_settings_and_flow_schemas() {
    let fixture = TestAuth::new();
    let methods = fixture.registry.list_descriptors();
    assert_eq!(methods.len(), 9);
    let expected = [
        AuthMethodId::core_none(),
        AuthMethodId::core_api_key(),
        AuthMethodId::builtin_cline(),
        AuthMethodId::builtin_openai_chatgpt(),
        AuthMethodId::builtin_github_copilot(),
        AuthMethodId::builtin_gitlab_duo(),
        AuthMethodId::builtin_aws_sigv4(),
        AuthMethodId::builtin_google_adc(),
        AuthMethodId::builtin_sap_ai_core(),
    ];
    assert_eq!(
        methods
            .iter()
            .map(|method| &method.id)
            .collect::<BTreeSet<_>>(),
        expected.iter().collect()
    );
    for method in methods {
        method.config_schema.validate().unwrap();
        method.config_schema.validate_value(&json!({})).unwrap();
        assert_eq!(method.owner_plugin, None);
        assert!(!method.compatible_protocols.is_empty());
        for flow in &method.login_flows {
            if let Some(schema) = &flow.input_schema {
                schema.validate().unwrap();
            } else {
                assert_ne!(flow.kind, AuthFlowKind::Form);
            }
        }
    }
}

#[tokio::test]
async fn api_key_uses_vault_then_environment_then_inline() {
    let fixture = TestAuth::with_env(TestEnv([("A_TEST_KEY".into(), "env-key".into())].into()));
    let id = AuthMethodId::core_api_key();
    let stored = fixture
        .vault
        .create_active(
            id.clone(),
            None,
            summary("API Key"),
            "vault-principal".into(),
            json!({"api_key":"vault-key"}),
        )
        .unwrap();
    for (credential_id, env_var, expected) in [
        (Some(stored.id), "A_TEST_KEY", "vault-key"),
        (None, "A_TEST_KEY", "env-key"),
        (None, "UNSET", "inline-key"),
    ] {
        let credential = ManagedCredential::new(
            fixture.registry.get(&id).unwrap(),
            fixture.vault.clone(),
            credential_id.clone(),
            [
                ("env_var".into(), json!(env_var)),
                ("inline_api_key".into(), json!("inline-key")),
            ]
            .into(),
            None,
        );
        let scope_before = credential.prompt_cache_scope();
        let auth = credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await
            .unwrap();
        assert_eq!(auth.headers["authorization"], format!("Bearer {expected}"));
        assert_ne!(auth.principal_fingerprint, expected);
        if credential_id.is_none() {
            assert_eq!(credential.prompt_cache_scope(), scope_before);
        }
    }
    let none = ManagedCredential::new(
        fixture.registry.get(&AuthMethodId::core_none()).unwrap(),
        fixture.vault.clone(),
        None,
        Default::default(),
        None,
    );
    let none_scope_before = none.prompt_cache_scope();
    none.resolve_auth(false, AuthResolveReason::Initial)
        .await
        .unwrap();
    assert_eq!(none.prompt_cache_scope(), none_scope_before);
}

#[tokio::test]
async fn sap_service_key_caches_the_bearer_and_forced_refresh_replaces_it() {
    let (base, http) = crate::test_support::peer(vec![
        ("200 OK", json!({"access_token":"first","expires_in":3600})),
        (
            "200 OK",
            json!({"access_token":"rotated","expires_in":3600}),
        ),
    ])
    .await;
    let key = json!({
        "clientid":"sap-client", "clientsecret":"sap-secret", "url":base,
        "serviceurls":{"AI_API_URL":format!("{base}/inference")}
    });
    let fixture = TestAuth::with_env(TestEnv(
        [("AICORE_SERVICE_KEY".into(), key.to_string())].into(),
    ));
    let id = AuthMethodId::builtin_sap_ai_core();
    let method = fixture.registry.get(&id).unwrap();
    let resolve = |force_refresh| {
        method.resolve(agena_provider::AuthResolveRequest {
            method_id: id.clone(),
            config: Default::default(),
            credential_payload: None,
            force_refresh,
            reason: if force_refresh {
                AuthResolveReason::ManualRefresh
            } else {
                AuthResolveReason::Initial
            },
        })
    };
    let first = resolve(false).await.unwrap();
    assert_eq!(first.headers["authorization"], "Bearer first");
    assert_eq!(resolve(false).await.unwrap(), first);
    let rotated = resolve(true).await.unwrap();
    assert_eq!(rotated.headers["authorization"], "Bearer rotated");
    assert_eq!(rotated.principal_fingerprint, first.principal_fingerprint);
    assert_eq!(resolve(false).await.unwrap(), rotated);
    let requests = http.await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.target, "/oauth/token");
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.headers["authorization"],
            "Basic c2FwLWNsaWVudDpzYXAtc2VjcmV0"
        );
        assert_eq!(request.body, b"grant_type=client_credentials");
    }
}
