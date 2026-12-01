use super::*;
use agena_domain::{AgentStatus, SessionRelationKind};

mod usage_legacy_permissions;

async fn fixture() -> (SessionManager, SessionId) {
    let kernel = Arc::new(
        agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap(),
    );
    let workspace = kernel.workspaces.ensure_id("/query-tests").await.unwrap();
    let session = kernel
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Query tests".into(),
            Default::default(),
        )
        .await
        .unwrap()
        .value
        .id;
    let plugins = agena_plugin_host::PluginHost::new(agena_plugin_host::PluginHostBuildConfig {
        static_plugins: vec![],
        config: Default::default(),
        workspace_root: "/query-tests".into(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap();
    let executor = ToolExecutor::new(
        "/query-tests",
        crate::authorization::ExecutionPrincipal::new(
            crate::permission::PermissionPolicy::allow_all(),
            crate::permission::ToolPermissionPolicy::allow_all(),
        ),
        plugins.clone(),
        None,
        None,
    );
    (
        SessionManager::new(
            kernel,
            Arc::new(ProviderRegistry::default()),
            ContextGovernor::new(Default::default()),
            SessionProcessor::new(plugins),
            executor,
            Default::default(),
        ),
        session,
    )
}

async fn send(manager: &SessionManager, session: SessionId) -> ExecutionView {
    manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text { text: "hi".into() }]),
        )
        .await
        .unwrap()
        .value
}

#[test]
fn detect_cache_reuse_drop_flags_real_bust_and_ignores_compaction_or_jitter() {
    // True cache bust: prompt stayed ~180k, cached tokens fell from 160k to 10k.
    assert_eq!(
        detect_cache_reuse_drop(Some(160_000), Some(180_000), Some(10_000), Some(185_000)),
        Some(150_000)
    );
    // Complete cache invalidation (e.g. model/system prompt change): 100k -> 0.
    assert_eq!(
        detect_cache_reuse_drop(Some(100_000), Some(110_000), Some(0), Some(112_000)),
        Some(100_000)
    );
    // Deliberate compaction shrink: prompt shrank 180k -> 12k, must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(160_000), Some(180_000), Some(0), Some(12_000)),
        None
    );
    // Small bucket quantization jitter (< 30%): 100k -> 96k, must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(100_000), Some(110_000), Some(96_000), Some(112_000)),
        None
    );
    // Small prompt (< 8k cached): must NOT trigger.
    assert_eq!(
        detect_cache_reuse_drop(Some(4_000), Some(5_000), Some(0), Some(5_200)),
        None
    );
}
