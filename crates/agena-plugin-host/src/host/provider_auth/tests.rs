use std::path::Path;
use std::sync::Mutex;

use agena_domain::Model;
use serde_json::json;

use super::*;
use crate::config::{ConfiguredPlugin, PluginsConfig};
use crate::host::{PluginHostBuildConfig, StaticPluginRegistration};
use crate::sdk::provider_auth::{AuthFlowStep, ProviderAuthDescribeRequest};
use crate::sdk::{Plugin, PluginManifest, provider_auth_export};

const PLUGIN_ID: &str = "test.auth";
const AUTH_METHOD_ID: &str = "test.auth.login";

#[derive(Default)]
struct ProbeState {
    methods: Vec<AuthMethodDescriptor>,
    calls: Vec<String>,
    resolve_override: Option<Value>,
}

struct Probe {
    manifest: PluginManifest,
    state: Arc<Mutex<ProbeState>>,
}

#[crate::sdk::async_trait]
impl Plugin for Probe {
    fn manifest(&self) -> PluginManifest {
        self.manifest.clone()
    }

    async fn service_invoke(
        &self,
        request: PluginServiceInvokeInput,
    ) -> Result<Value, PluginError> {
        let context = current_host_callback_context().unwrap();
        assert_eq!(context.plugin_id.as_deref(), Some(PLUGIN_ID));
        assert!(context.authority_token.is_some());
        assert_eq!(context.session_id, None);
        assert_eq!(context.call_id, None);
        assert_eq!(context.workspace_root, None);
        assert_eq!(request.service, PROVIDER_AUTH_SERVICE);
        assert_eq!(request.api_version, PROVIDER_AUTH_API_VERSION);
        let mut state = self.state.lock().unwrap();
        state.calls.push(request.method.clone());
        Ok(match request.method.as_str() {
            METHOD_DESCRIBE => json!({"methods": state.methods}),
            METHOD_FLOW_START => json!(AuthFlowStep::Pending {
                flow_state: request.input["flow_id"].clone(),
                interval_secs: Some(1),
                message: None,
            }),
            METHOD_RESOLVE => state.resolve_override.clone().unwrap_or_else(|| {
                json!({
                    "headers": {"authorization": "fixture"}, "query_params": {},
                    "principal_fingerprint": request.input["method_id"],
                })
            }),
            METHOD_SIGN_REQUEST => json!({
                "set_headers": {"x-proof": request.input["body_sha256"]}, "remove_headers": [],
                "principal_fingerprint": "fixture",
            }),
            METHOD_DISCOVER_MODELS => json!({"models": [Model::new("fixture", "discovered")]}),
            method => panic!("unexpected provider-auth call {method}"),
        })
    }
}

fn descriptor(id: &str) -> AuthMethodDescriptor {
    AuthMethodDescriptor {
        id: id.parse().unwrap(),
        display_name: "Fixture login".into(),
        description: "Test provider authentication".into(),
        owner_plugin: Some("other.owner".into()),
        requires_credential: true,
        config_schema: crate::sdk::SettingsContract::empty_object("Auth config", ""),
        login_flows: vec![],
        compatible_protocols: vec![],
        supports_request_signing: true,
        supports_model_discovery: true,
        supports_refresh: false,
        dialect: None,
        allowed_auth_origins: vec![
            "https://login.example.test".into(),
            "http://[::1]:1234".into(),
        ],
        allowed_endpoint_hosts: vec!["api.example.test".into(), "*.example.test".into()],
    }
}

fn manifest() -> PluginManifest {
    let mut manifest = PluginManifest::new("test", "auth", "1.0.0");
    manifest
        .services
        .exports
        .push(provider_auth_export(true, true, false));
    manifest
}

async fn build_host(
    root: &Path,
    configs: impl IntoIterator<Item = (String, ConfiguredPlugin)>,
    static_plugins: Vec<StaticPluginRegistration>,
) -> Arc<PluginHost> {
    PluginHost::new(PluginHostBuildConfig {
        static_plugins,
        config: PluginsConfig {
            list: configs.into_iter().collect(),
            ..Default::default()
        },
        workspace_root: root.to_owned(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap()
}

async fn static_host(root: &Path) -> (Arc<PluginHost>, Arc<Mutex<ProbeState>>) {
    let state = Arc::new(Mutex::new(ProbeState {
        methods: vec![descriptor(AUTH_METHOD_ID)],
        ..Default::default()
    }));
    let mut auth = manifest();
    auth.services.exports[0]
        .methods
        .push(crate::sdk::service_method_for::<
            ProviderAuthDescribeRequest,
            ProviderAuthDescribeResponse,
        >("unrecognized"));
    let mut newer = manifest();
    newer.name = "newer-auth".into();
    newer.services.exports[0].api_version += 1;
    let plain = PluginManifest::new("test", "plain", "1.0.0");
    let entries = [
        (PLUGIN_ID, auth),
        ("test.newer-auth", newer),
        ("test.plain", plain),
    ];
    let configs = entries
        .iter()
        .map(|(id, _)| ((*id).into(), ConfiguredPlugin::static_default()))
        .collect::<Vec<_>>();
    let registrations = entries
        .into_iter()
        .map(|(id, manifest)| {
            StaticPluginRegistration::new(
                id.parse().unwrap(),
                Probe {
                    manifest,
                    state: state.clone(),
                },
            )
        })
        .collect();
    (build_host(root, configs, registrations).await, state)
}

#[tokio::test]
async fn static_exporters_describe_and_invoke_without_a_session() {
    let workspace = tempfile::tempdir().unwrap();
    let (host, state) = static_host(workspace.path()).await;
    assert_eq!(host.plugins().len(), 3);
    assert_eq!(host.provider_auth_exporters(), [PLUGIN_ID]);
    let methods = host
        .describe_provider_auth_methods(PLUGIN_ID)
        .await
        .unwrap();
    assert_eq!(
        methods,
        vec![AuthMethodDescriptor {
            owner_plugin: Some(PLUGIN_ID.into()),
            ..descriptor(AUTH_METHOD_ID)
        }]
    );

    let cases = [
        (
            METHOD_FLOW_START,
            flow_start_input(),
            "flow_state",
            json!("login"),
        ),
        (
            METHOD_RESOLVE,
            resolve_input(),
            "headers",
            json!({"authorization": "fixture"}),
        ),
        (
            METHOD_SIGN_REQUEST,
            json!({
                "method_id": AUTH_METHOD_ID, "config": {}, "method": "GET", "url": "https://api.example.test",
                "headers": {}, "body_sha256": "fixture-digest", "force_refresh": false,
            }),
            "set_headers",
            json!({"x-proof": "fixture-digest"}),
        ),
        (
            METHOD_DISCOVER_MODELS,
            json!({"method_id": AUTH_METHOD_ID, "config": {}, "protocol": "openai_responses"}),
            "models",
            json!([Model::new("fixture", "discovered")]),
        ),
    ];
    for (method, input, field, expected) in cases {
        let output = host
            .invoke_provider_auth_service(PLUGIN_ID, method, input, &[])
            .await
            .unwrap();
        assert_eq!(output[field], expected, "{method}");
    }
    assert_eq!(
        state.lock().unwrap().calls,
        [
            METHOD_DESCRIBE,
            METHOD_FLOW_START,
            METHOD_RESOLVE,
            METHOD_SIGN_REQUEST,
            METHOD_DISCOVER_MODELS,
        ]
    );
    assert!(host.shutdown_report().await.failures.is_empty());
    assert!(host.provider_auth_exporters().is_empty());
}

#[tokio::test]
async fn describe_rejects_spoofed_duplicate_and_invalid_network_descriptors() {
    let workspace = tempfile::tempdir().unwrap();
    let (host, state) = static_host(workspace.path()).await;
    let cases = [
        (vec![descriptor("core.api_key")], "outside plugin"),
        (vec![descriptor("builtin.cline")], "outside plugin"),
        (vec![descriptor("test.other.login")], "outside plugin"),
        (vec![descriptor("test.authx.login")], "outside plugin"),
        (
            vec![descriptor(AUTH_METHOD_ID), descriptor(AUTH_METHOD_ID)],
            "duplicate provider-auth method ID",
        ),
        (
            vec![AuthMethodDescriptor {
                allowed_auth_origins: vec!["http://login.example.test".into()],
                ..descriptor(AUTH_METHOD_ID)
            }],
            "invalid auth origin",
        ),
        (
            vec![AuthMethodDescriptor {
                allowed_endpoint_hosts: vec!["*.*.example.test".into()],
                ..descriptor(AUTH_METHOD_ID)
            }],
            "invalid endpoint host pattern",
        ),
    ];
    for (methods, expected_error) in cases {
        state.lock().unwrap().methods = methods;
        let error = host
            .describe_provider_auth_methods(PLUGIN_ID)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::Internal);
        assert!(error.diagnostic.message.contains(expected_error), "{error}");
    }
    host.shutdown().await;
}

#[tokio::test]
async fn host_rejects_unavailable_operations_and_invalid_payloads_at_the_service_boundary() {
    let workspace = tempfile::tempdir().unwrap();
    let (host, state) = static_host(workspace.path()).await;
    let invalid = [
        (
            "test.absent",
            METHOD_DESCRIBE,
            json!({}),
            &[][..],
            "not active",
        ),
        (
            "test.newer-auth",
            METHOD_DESCRIBE,
            json!({}),
            &[][..],
            "does not export",
        ),
        (PLUGIN_ID, "unrecognized", json!({}), &[][..], "unsupported"),
        (PLUGIN_ID, METHOD_REVOKE, json!({}), &[][..], "not exported"),
        (
            PLUGIN_ID,
            METHOD_RESOLVE,
            json!({}),
            &[][..],
            "invalid provider-auth input",
        ),
    ];
    for (plugin_id, method, input, origins, expected_error) in invalid {
        let error = host
            .invoke_provider_auth_service(plugin_id, method, input, origins)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::InvalidParams);
        assert!(error.diagnostic.message.contains(expected_error), "{error}");
    }
    let error = host
        .invoke_provider_auth_service(
            PLUGIN_ID,
            METHOD_RESOLVE,
            resolve_input(),
            &["https://login.example.test/path".into()],
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
    assert!(
        error
            .diagnostic
            .message
            .contains("invalid approved provider-auth origin")
    );
    assert!(state.lock().unwrap().calls.is_empty());

    for (output, expected_error) in [
        (json!({"headers": 42}), "invalid provider-auth output"),
        (
            Value::String("x".repeat(MAX_RESPONSE_BYTES)),
            "output exceeds 1 MiB",
        ),
    ] {
        state.lock().unwrap().resolve_override = Some(output);
        let error = host
            .invoke_provider_auth_service(PLUGIN_ID, METHOD_RESOLVE, resolve_input(), &[])
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::Internal);
        assert!(error.diagnostic.message.contains(expected_error), "{error}");
    }
    assert_eq!(
        state.lock().unwrap().calls,
        [METHOD_RESOLVE, METHOD_RESOLVE]
    );
    host.shutdown().await;
}

#[test]
fn validates_http_origins_and_endpoint_host_patterns() {
    for origin in [
        "https://example.test",
        "https://example.test:8443/",
        "http://localhost:9100",
        "http://127.0.0.2",
        "http://[::1]",
    ] {
        assert!(parse_auth_origin(origin).is_some(), "{origin}");
    }
    for origin in [
        "http://example.test",
        "http://192.0.2.12",
        "ftp://localhost",
        "https://",
        "https:/example.test",
        "https://example.test/a/..",
        "https://example.test?",
        "https://example.test#",
        "https://@example.test",
        "https://user:password@example.test",
        "https://*.example.test",
        "https://example.test:0",
        "https://example.test:",
        "https://-example.test",
        " https://example.test",
    ] {
        assert!(parse_auth_origin(origin).is_none(), "{origin}");
    }
    for host in [
        "example.test",
        "*.example.test",
        "127.0.0.1",
        "::1",
        "[::1]",
    ] {
        assert!(valid_endpoint_host(host), "{host}");
    }
    for host in [
        "*",
        "foo.*.test",
        "*.127.0.0.1",
        "*.[::1]",
        "example.test:443",
        "example.test/path",
        "https://example.test",
        "user@example.test",
        ".test",
        "example..test",
    ] {
        assert!(!valid_endpoint_host(host), "{host}");
    }
}

fn flow_start_input() -> Value {
    json!({"method_id": AUTH_METHOD_ID, "flow_id": "login", "config": {}, "form_values": {}})
}

fn resolve_input() -> Value {
    json!({"method_id": AUTH_METHOD_ID, "config": {}, "reason": "initial", "force_refresh": false})
}

#[cfg(unix)]
const STDIO_PROBE: &str = r#"
import json, os, sys

manifest, descriptor, protocol_version = map(json.loads, sys.argv[1:])
calls = 0
while line := sys.stdin.buffer.readline():
    length = int(line.split(b':', 1)[1])
    while sys.stdin.buffer.readline().strip():
        pass
    request = json.loads(sys.stdin.buffer.read(length))
    method = request['method']
    if method == 'meta/manifest':
        result = manifest
    elif method == 'meta/init':
        result = {'manifest': manifest, 'protocol_version': protocol_version}
    elif method == 'meta/shutdown':
        result = None
    else:
        assert method == 'service/invoke', request
        assert request['params']['service'] == 'agena.provider_auth', request
        assert request['params']['api_version'] == 1, request
        context = request['context']
        assert context['authority_token'] and 'session_id' not in context
        assert 'call_id' not in context and 'workspace_root' not in context
        if request['params']['method'] == 'describe':
            result = {'methods': [descriptor]}
        else:
            assert request['params']['method'] == 'flow_start', request
            calls += 1
            result = {'kind': 'pending', 'flow_state': {'pid': os.getpid(), 'calls': calls}}
    data = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}).encode()
    sys.stdout.buffer.write(('Content-Length: %d\r\n\r\n' % len(data)).encode() + data)
    sys.stdout.buffer.flush()
"#;

#[cfg(unix)]
#[tokio::test]
async fn scoped_stdio_dispatches_sessionless_auth_on_bootstrap_and_origin_scoped_processes() {
    agena_process::sandbox::scope_enabled(false, async {
    use crate::config::{PluginPackage, RestartPolicy};

    let workspace = tempfile::tempdir().unwrap();
    let configured = ConfiguredPlugin {
        package: PluginPackage::Stdio {
            command: "python3".into(),
            args: vec![
                "-I".into(),
                "-u".into(),
                "-c".into(),
                STDIO_PROBE.into(),
                serde_json::to_string(&manifest()).unwrap(),
                serde_json::to_string(&descriptor(AUTH_METHOD_ID)).unwrap(),
                serde_json::to_string(&crate::sdk::rpc::PROTOCOL_VERSION).unwrap(),
            ],
            env: Default::default(),
            cwd: None,
            reads: vec![],
            writes: vec![],
            network: vec!["*".into()],
            restart: RestartPolicy::default(),
            sha256: None,
        },
        ..ConfiguredPlugin::static_default()
    };
    let host = build_host(workspace.path(), [(PLUGIN_ID.into(), configured)], vec![]).await;
    assert_eq!(host.provider_auth_exporters(), [PLUGIN_ID]);
    assert_eq!(
        host.describe_provider_auth_methods(PLUGIN_ID)
            .await
            .unwrap()[0]
            .owner_plugin
            .as_deref(),
        Some(PLUGIN_ID)
    );

    let scope = async |origins: &[String]| {
        let result = host
            .invoke_provider_auth_service(PLUGIN_ID, METHOD_FLOW_START, flow_start_input(), origins)
            .await
            .unwrap();
        let state = &result["flow_state"];
        (
            state["pid"].as_u64().unwrap(),
            state["calls"].as_u64().unwrap(),
        )
    };
    let (bootstrap_pid, calls) = scope(&[]).await;
    assert_eq!(calls, 1);
    let (network_pid, calls) = scope(&["https://192.0.2.12".into()]).await;
    assert_ne!(network_pid, bootstrap_pid);
    assert_eq!(calls, 1);
    assert_eq!(
        scope(&[
            "https://192.0.2.12:443/".into(),
            "https://192.0.2.12".into()
        ])
        .await,
        (network_pid, 2)
    );
    let (other_pid, calls) = scope(&["https://192.0.2.12:8443".into()]).await;
    assert_ne!(other_pid, bootstrap_pid);
    assert_ne!(other_pid, network_pid);
    assert_eq!(calls, 1);
    assert_eq!(scope(&[]).await, (bootstrap_pid, 2));

    let plugin = &host.plugins()[0];
    let unmarked = host
        ._host_handle
        .run_in_authorized_callback_context(
            &plugin.key(),
            HostCallbackContext::default(),
            plugin.transport.dispatch(
                method::SERVICE_INVOKE,
                json!({
                    "service": PROVIDER_AUTH_SERVICE, "api_version": PROVIDER_AUTH_API_VERSION,
                    "method": METHOD_DESCRIBE, "input": {"allowed_origins": ["https://192.0.2.12"]},
                }),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(unmarked, crate::TransportError::Plugin(error) if error.kind == PluginErrorKind::HostUnavailable)
    );
    let shutdown = host.shutdown_report().await;
    assert!(shutdown.failures.is_empty(), "{:?}", shutdown.failures);
    })
    .await;
}
