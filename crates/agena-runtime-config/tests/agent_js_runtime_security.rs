use std::{collections::BTreeMap, fs};

use agena_plugin_host::{AgentJsRuntime, PluginPackage};
use agena_runtime_config::{ConfigEnvironment, ConfigLoader, LoadConfigRequest};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct EmptyEnv(BTreeMap<String, String>);

impl ConfigEnvironment for EmptyEnv {
    fn var(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }

    fn vars(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

fn load_with_layers(instance: Value, project: Option<Value>) -> Result<agena_runtime_config::ConfigResolution, agena_runtime_config::ConfigError> {
    let dir = tempfile::tempdir().unwrap();
    let instance_path = dir.path().join("agena.json");
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(workspace.join(".agena")).unwrap();
    fs::write(&instance_path, serde_json::to_vec_pretty(&instance).unwrap()).unwrap();
    if let Some(project_cfg) = project {
        fs::write(
            workspace.join(".agena/agena.json"),
            serde_json::to_vec_pretty(&project_cfg).unwrap(),
        )
        .unwrap();
    }
    ConfigLoader::new(EmptyEnv::default()).load(&LoadConfigRequest {
        config_path: Some(instance_path),
        workspace_root: Some(workspace),
        ..Default::default()
    })
}

#[test]
fn project_config_cannot_enable_node_js_runtime_or_node_path() {
    // 1. Project plugins.host.js_runtime = "node" must be rejected.
    let err = load_with_layers(
        json!({}),
        Some(json!({
            "plugins": {
                "host": { "js_runtime": "node" }
            }
        })),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("plugins.host.js_runtime"),
        "unexpected error: {err}"
    );

    // 2. Project plugins.host.node_path must be rejected.
    let err = load_with_layers(
        json!({}),
        Some(json!({
            "plugins": {
                "host": { "node_path": "/usr/local/bin/node" }
            }
        })),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("plugins.host.node_path"),
        "unexpected error: {err}"
    );

    // 3. Project per-plugin package.js_runtime = "node" must be rejected.
    let err = load_with_layers(
        json!({}),
        Some(json!({
            "plugins": {
                "list": {
                    "vendor.untrusted": {
                        "package": {
                            "kind": "agent_plugin",
                            "path": "./plugin",
                            "js_runtime": "node"
                        }
                    }
                }
            }
        })),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("package.js_runtime"),
        "unexpected error: {err}"
    );

    // 4. Project profile enabling js_runtime = "node" must be rejected.
    let err = load_with_layers(
        json!({}),
        Some(json!({
            "plugins": {
                "profiles": {
                    "dev": {
                        "plugins": {
                            "vendor.untrusted": {
                                "action": "patch",
                                "package": {
                                    "kind": "agent_plugin",
                                    "path": "./plugin",
                                    "js_runtime": "node"
                                }
                            }
                        }
                    }
                }
            }
        })),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Node.js runtime for vendor.untrusted"),
        "unexpected error: {err}"
    );
}

#[test]
fn instance_config_supports_mixed_per_plugin_js_runtimes_and_project_allows_quickjs() {
    let resolved = load_with_layers(
        json!({
            "plugins": {
                "host": {
                    "js_runtime": "quickjs",
                    "node_path": "/custom/node"
                },
                "list": {
                    "vendor.light": {
                        "package": {
                            "kind": "agent_plugin",
                            "path": "./light",
                            "js_runtime": "quickjs"
                        }
                    },
                    "vendor.native": {
                        "package": {
                            "kind": "agent_plugin",
                            "path": "./native",
                            "js_runtime": "node"
                        }
                    },
                    "vendor.inherited": {
                        "package": {
                            "kind": "agent_plugin",
                            "path": "./inherited"
                        }
                    }
                }
            }
        }),
        Some(json!({
            "plugins": {
                "list": {
                    "vendor.project-safe": {
                        "package": {
                            "kind": "agent_plugin",
                            "path": "./project-safe",
                            "js_runtime": "quickjs"
                        }
                    }
                }
            }
        })),
    )
    .expect("instance mixed runtimes and project quickjs should succeed");

    let host = &resolved.config.plugins.host;
    assert_eq!(host.js_runtime, AgentJsRuntime::Quickjs);
    assert_eq!(
        host.node_path.as_deref(),
        Some(std::path::Path::new("/custom/node"))
    );

    let check_pkg = |id: &str| match &resolved.config.plugins.list[id].package {
        PluginPackage::AgentPlugin { js_runtime, .. } => *js_runtime,
        other => panic!("expected agent_plugin for {id}, got {other:?}"),
    };
    assert_eq!(check_pkg("vendor.light"), Some(AgentJsRuntime::Quickjs));
    assert_eq!(check_pkg("vendor.native"), Some(AgentJsRuntime::Node));
    assert_eq!(check_pkg("vendor.inherited"), None);
    assert_eq!(
        check_pkg("vendor.project-safe"),
        Some(AgentJsRuntime::Quickjs)
    );
    assert_eq!(
        host.resolve_js_runtime(check_pkg("vendor.native")).engine,
        AgentJsRuntime::Node
    );
    assert_eq!(
        host.resolve_js_runtime(check_pkg("vendor.inherited")).engine,
        AgentJsRuntime::Quickjs
    );
}
