use std::collections::BTreeMap;

use agena_provider::{AuthMethodId, AuthResolveReason, ProviderErrorKind, PublicAuthFlowStep};
use agena_runtime_provider::{
    AuthFlowContinueInput, AuthFlowEngine, AuthFlowStartInput,
    config_support::managed_provider_credential,
};
use serde_json::{Value, json};

use super::*;
use crate::{
    ProviderError,
    test_support::{TestAuth, TestEnv, peer, provider, request},
};

#[tokio::test]
async fn duo_accepts_pat_and_oauth_and_invalidates_gateway_tokens_on_vault_changes() {
    let chat = json!({
        "id":"chat-1","model":"gpt-proxy",
        "choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}]
    });
    let (base, http) = peer(vec![
        ("200 OK", json!({"access_token":"github-free-oauth-token","refresh_token":"oauth-refresh","token_type":"Bearer","expires_in":3600})),
        ("200 OK", json!({"token":"direct-1","expires_in":3600})),
        ("200 OK", chat.clone()),
        ("200 OK", chat.clone()),
        ("200 OK", json!({"token":"direct-2","expires_in":3600})),
        ("200 OK", chat.clone()),
        ("200 OK", json!({"token":"direct-oauth","expires_in":3600})),
        ("200 OK", chat),
        ("200 OK", json!({"access_token":"refreshed-oauth-token","refresh_token":"rotated-refresh","token_type":"Bearer","expires_in":3600})),
    ]).await;
    let instance = format!("{base}/tenant");
    let fixture = TestAuth::with_env(TestEnv(
        [("GITLAB_CLIENT_ID".into(), "fixture-client".into())].into(),
    ));
    let method_id = AuthMethodId::builtin_gitlab_duo();
    let engine = AuthFlowEngine::new();
    let form = engine
        .start_flow(
            &fixture.registry,
            &fixture.vault,
            AuthFlowStartInput {
                method_id: method_id.clone(),
                flow_id: "pat".into(),
                config: BTreeMap::new(),
                form_values: BTreeMap::new(),
                redirect_uri: None,
                existing_credential_id: None,
                staged: false,
            },
        )
        .await
        .unwrap();
    assert!(matches!(form.step, PublicAuthFlowStep::PromptForm { .. }));
    let pat = engine
        .continue_flow(
            &fixture.registry,
            &fixture.vault,
            &form.flow_id,
            AuthFlowContinueInput {
                form_values: BTreeMap::from([("token".into(), json!("pat-token"))]),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .credential
        .unwrap();

    let browser = engine
        .start_flow(
            &fixture.registry,
            &fixture.vault,
            AuthFlowStartInput {
                method_id: method_id.clone(),
                flow_id: "oauth_browser".into(),
                config: BTreeMap::new(),
                form_values: [("instance_url".into(), json!(format!("{instance}/")))].into(),
                redirect_uri: Some("http://localhost:18324/oauth/callback".into()),
                existing_credential_id: None,
                staged: false,
            },
        )
        .await
        .unwrap();
    let PublicAuthFlowStep::OpenBrowser {
        state,
        authorize_url,
        ..
    } = browser.step
    else {
        panic!("GitLab OAuth did not open its browser flow");
    };
    assert!(authorize_url.starts_with(&format!("{instance}/oauth/authorize?")));
    let oauth = engine
        .continue_flow(
            &fixture.registry,
            &fixture.vault,
            &browser.flow_id,
            AuthFlowContinueInput {
                code: Some("fixture-code".into()),
                state: Some(state),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .credential
        .unwrap();
    let oauth = fixture.vault.get(&oauth.id).unwrap().unwrap();
    assert_eq!(oauth.payload["enterprise_url"], instance);
    assert_eq!(oauth.payload["access_token"], "github-free-oauth-token");

    let config = provider(json!({
        "auth":{"method":method_id,"credential_id":pat.id,"config":{
            "instance_url":instance, "ai_gateway_url":format!("{base}/gateway"),
            "feature_flags":{"duo_agent_platform":true}
        }},
        "adapters":{"openai_chat_completions":{"models":{"gpt-proxy":{}}}}
    }));
    let report = build_provider_registry_from_configs(
        &BTreeMap::from([("duo".into(), config.clone())]),
        None,
        &fixture.registry,
        fixture.vault.clone(),
        fixture.env.clone(),
    );
    assert!(report.degraded.is_empty(), "{:?}", report.degraded);
    let runtime = report.registry.get("duo").unwrap();
    for _ in 0..2 {
        runtime.complete(request("gpt-proxy")).await.unwrap();
    }
    // Keep the principal and underlying PAT stable while advancing only the
    // credential version. That alone must invalidate the negotiated token.
    let same_pat = fixture
        .vault
        .cas_update_payload(
            &pat.id,
            pat.version,
            json!({"kind":"pat","token":"pat-token"}),
            None,
            None,
        )
        .unwrap()
        .unwrap();
    runtime.complete(request("gpt-proxy")).await.unwrap();
    fixture
        .vault
        .cas_update_payload(
            &pat.id,
            same_pat.version,
            oauth.payload.clone(),
            Some(oauth.summary),
            None,
        )
        .unwrap()
        .unwrap();
    runtime.complete(request("gpt-proxy")).await.unwrap();

    let managed =
        managed_provider_credential("duo", &config, &fixture.registry, fixture.vault.clone())
            .unwrap();
    let refreshed = managed
        .resolve_auth(true, AuthResolveReason::ManualRefresh)
        .await
        .unwrap();
    assert_eq!(
        refreshed.headers["authorization"],
        "Bearer refreshed-oauth-token"
    );
    let stored = fixture.vault.get(&pat.id).unwrap().unwrap();
    assert_eq!(stored.payload["enterprise_url"], instance);
    assert_eq!(stored.payload["refresh_token"], "rotated-refresh");

    let mut wrong = config;
    wrong
        .auth
        .config
        .insert("instance_url".into(), json!("https://wrong-origin.example"));
    let wrong =
        managed_provider_credential("duo", &wrong, &fixture.registry, fixture.vault.clone())
            .unwrap();
    let rejected = wrong
        .resolve_auth(true, AuthResolveReason::ManualRefresh)
        .await
        .unwrap_err();
    assert_eq!(
        rejected.provider_error_kind(),
        Some(ProviderErrorKind::Authentication)
    );
    assert!(rejected.to_string().contains("different origin"));

    assert!(fixture.vault.delete(&pat.id).unwrap());
    assert!(
        matches!(runtime.complete(request("gpt-proxy")).await, Err(ProviderError::Config(message)) if message.contains("missing or expired"))
    );
    let requests = http.await.unwrap();
    assert_eq!(requests[0].target, "/tenant/oauth/token");
    assert_eq!(requests[0].method, "POST");
    assert!(String::from_utf8_lossy(&requests[0].body).contains("code=fixture-code"));
    assert_eq!(requests[8].target, "/tenant/oauth/token");
    assert!(String::from_utf8_lossy(&requests[8].body).contains("refresh_token=oauth-refresh"));
    for (index, bearer) in [
        (1, "pat-token"),
        (4, "pat-token"),
        (6, "github-free-oauth-token"),
    ] {
        assert_eq!(
            requests[index].target,
            "/tenant/api/v4/ai/third_party_agents/direct_access"
        );
        assert_eq!(
            requests[index].headers["authorization"],
            format!("Bearer {bearer}")
        );
        let body: Value = serde_json::from_slice(&requests[index].body).unwrap();
        assert_eq!(body["feature_flags"]["duo_agent_platform"], true);
    }
    for (index, token) in [
        (2, "direct-1"),
        (3, "direct-1"),
        (5, "direct-2"),
        (7, "direct-oauth"),
    ] {
        assert_eq!(
            requests[index].target,
            "/gateway/ai/v1/proxy/openai/v1/chat/completions"
        );
        assert_eq!(
            requests[index].headers["authorization"],
            format!("Bearer {token}")
        );
    }
}
