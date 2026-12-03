use super::*;
use crate::test_support::{TestAuth, TestEnv, provider};
use agena_provider::{AdapterDiscoveryStatus, ModelDiscoverySource, ProviderModelCatalog};
use agena_runtime_provider::CatalogedModelsProvider;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn discovery_follows_vendor_pages_and_preserves_all_routes_and_failures() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let count = socket.read(&mut chunk).await.unwrap();
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..count]);
                if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            let path = request.split_whitespace().nth(1).unwrap().to_owned();
            observed.lock().unwrap().push(path.clone());
            let (status, body) = if path.starts_with("/failed/") {
                (
                    "503 Service Unavailable",
                    json!({"error":{"message":"do-not-expose-provider-secret"}}),
                )
            } else if path.starts_with("/custom/models") {
                if path.contains("after=") {
                    (
                        "200 OK",
                        json!({"data":[{"id":"gpt-image-2"}],"has_more":false}),
                    )
                } else {
                    (
                        "200 OK",
                        json!({"data":[{"id":"shared-model"},{"id":"disabled-model"}],"has_more":true,"last_id":"shared-model"}),
                    )
                }
            } else if path.starts_with("/messages/models") {
                if path.contains("after_id=") {
                    (
                        "200 OK",
                        json!({"data":[{"id":"shared-model"},{"id":"claude-extra"},{"id":"  "}],"has_more":false}),
                    )
                } else {
                    (
                        "200 OK",
                        json!({"data":[{"id":"shared-model", "max_input_tokens": 200000, "max_tokens": 16384, "capabilities": {
                            "image_input":{"supported":true}, "pdf_input":{"supported":false},
                            "thinking":{"supported":true}, "structured_outputs":{"supported":true}
                        }}],"has_more":true,"last_id":"shared-model"}),
                    )
                }
            } else if path.starts_with("/v1beta/models") {
                if path.contains("pageToken=") {
                    ("200 OK", json!({"models":[{"name":"models/voice-model"}]}))
                } else {
                    (
                        "200 OK",
                        json!({"models":[{"name":"models/shared-model"}],"nextPageToken":"second-page"}),
                    )
                }
            } else {
                panic!("unexpected discovery request: {path}");
            };
            let body = body.to_string();
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    });
    let config = provider(json!({
        "endpoint": {"base_url": base},
        "auth": {"method": "core.api_key", "config": {"env_var": "DISCOVERY_KEY"}},
        "adapters": {
            "openai_responses": {
                "models_url": format!("{base}/custom/models?tenant=a"),
                "models": {"manual-model": {}, "disabled-model": {"enabled": false}}
            },
            "openai_chat_completions": {
                "models_url": format!("{base}/failed/models"),
                "models": {"configured-fallback": {}}
            },
            "ollama": {
                "base_url": "http://127.0.0.1:1/must-not-query",
                "model_discovery": "configured_only",
                "models": {"private-model": {}}
            },
            "anthropic": {"models_url": format!("{base}/messages/models?tenant=a")},
            "gemini": {}
        }
    }));
    let fixture = TestAuth::with_env(TestEnv(
        [("DISCOVERY_KEY".into(), "test-key".into())].into(),
    ));
    let build = build_provider_registry_from_configs(
        &BTreeMap::from([("gateway".into(), config)]),
        None,
        &fixture.registry,
        fixture.vault.clone(),
        fixture.env.clone(),
    );
    assert!(build.degraded.is_empty(), "{:?}", build.degraded);
    let mut registry = build.registry;
    // Catalog-only choices must not be reported as discovered account models.
    let mut catalog = ProviderModelCatalog::default();
    catalog
        .appendable_model_ids
        .insert("catalog-only-model".into());
    registry.register_arc(CatalogedModelsProvider::new(
        registry.get("gateway").unwrap(),
        catalog,
    ));
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        registry.discover_models("gateway"),
    )
    .await
    .unwrap()
    .unwrap();
    server.abort();
    assert!(!report.complete);
    assert_eq!(report.adapters.len(), 5);
    assert_eq!(report.models.len(), 9);
    assert_eq!(
        report
            .models
            .iter()
            .filter(|entry| entry.model.id.as_ref() == "shared-model")
            .count(),
        3
    );
    assert!(
        report
            .models
            .iter()
            .any(|entry| entry.model.id.as_ref() == "gpt-image-2"
                && entry.source == ModelDiscoverySource::ProviderDiscovery)
    );
    assert!(
        report
            .models
            .iter()
            .any(|entry| entry.model.id.as_ref() == "voice-model")
    );
    let anthropic = &report
        .models
        .iter()
        .find(|entry| {
            entry.model.id.as_ref() == "shared-model"
                && entry
                    .model
                    .adapter_id
                    .as_ref()
                    .is_some_and(|id| id.as_ref() == "anthropic")
        })
        .unwrap()
        .model;
    assert_eq!(
        anthropic.metadata.limits.context_window_tokens,
        Some(200000)
    );
    assert_eq!(anthropic.metadata.limits.max_input_tokens, Some(200000));
    assert_eq!(anthropic.metadata.limits.max_output_tokens, Some(16384));
    assert!(anthropic.capabilities.image_input.is_supported());
    assert!(anthropic.capabilities.document_input.is_unsupported());
    assert!(anthropic.capabilities.reasoning.is_supported());
    assert!(anthropic.capabilities.structured_output.is_supported());
    assert_eq!(
        report
            .models
            .iter()
            .filter(|entry| entry.source == ModelDiscoverySource::Configured)
            .count(),
        3
    );
    assert!(!report.models.iter().any(|entry| matches!(
        entry.model.id.as_ref(),
        "catalog-only-model" | "disabled-model"
    )));
    assert_eq!(
        report
            .adapters
            .iter()
            .find(|adapter| adapter
                .adapter_id
                .as_ref()
                .is_some_and(|id| id.as_ref() == "ollama"))
            .unwrap()
            .status,
        AdapterDiscoveryStatus::ConfiguredOnly
    );
    assert_eq!(
        report
            .adapters
            .iter()
            .find(|adapter| adapter
                .adapter_id
                .as_ref()
                .is_some_and(|id| id.as_ref() == "openai_chat_completions"))
            .unwrap()
            .status,
        AdapterDiscoveryStatus::Failed
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("do-not-expose-provider-secret")
    );
    let paths = requests.lock().unwrap();
    assert_eq!(paths.len(), 7);
    assert!(paths.iter().any(|path| path.starts_with("/custom/models?")
        && path.contains("tenant=a")
        && path.contains("after=shared-model")));
    assert!(
        paths
            .iter()
            .any(|path| path.starts_with("/messages/models?")
                && path.contains("tenant=a")
                && path.contains("after_id=shared-model"))
    );
    assert!(
        paths
            .iter()
            .any(|path| path.contains("pageToken=second-page"))
    );
}
