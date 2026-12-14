use std::fs;

use agena_runtime_config::{
    ConfigEnvironment, ConfigSettingsEditOptions, ConfigSettingsLayer, ConfigSettingsSetInput,
    RawConfig, RuntimeConfigSettingsError, set_layered_file_setting, set_runtime_file_setting,
    validate_layered_config_text,
};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
struct EmptyEnvironment;

impl ConfigEnvironment for EmptyEnvironment {
    fn var(&self, _: &str) -> Option<String> {
        None
    }
    fn vars(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

fn input(value: Value) -> ConfigSettingsSetInput {
    ConfigSettingsSetInput {
        path: "permission".into(),
        value,
        options: ConfigSettingsEditOptions {
            validate: false,
            ..Default::default()
        },
    }
}

#[test]
fn default_profile_is_visible_in_the_library_and_selected_only_by_the_global_layer() {
    let directory = tempfile::tempdir().unwrap();
    let global = directory.path().join("global.json");
    let workspace = directory.path().join("workspace.json");
    let id = agena_domain::DEFAULT_PERMISSION_PROFILE_ID;
    let read = |layer, path: &str| {
        let mut input = agena_runtime_config::ConfigSettingsGetInput::default();
        input.target.path = Some(path.into());
        agena_runtime_config::read_runtime_layer_setting(&global, &workspace, layer, input).unwrap()
    };
    let catalog = read(ConfigSettingsLayer::Global, "access_control");
    assert!(catalog.value.is_null());
    assert_eq!(
        catalog.default_value.unwrap()["profiles"][id]["complete"],
        true
    );
    assert_eq!(
        read(ConfigSettingsLayer::Global, "permission_profile").layer_value,
        Some(json!(id))
    );
    let project = read(ConfigSettingsLayer::Workspace, "permission_profile");
    assert!(project.value.is_null());
    assert_eq!(project.inherited_value, Some(json!(id)));
    assert!(!global.exists() && !workspace.exists());

    fs::write(&global, json!({"access_control":{"profiles":{
        (id):{"name":"Default permissions", "complete":true, "permission":{"tools":{"default":"ask"}}}
    }}}).to_string()).unwrap();
    let project = read(ConfigSettingsLayer::Workspace, "permission");
    assert!(project.value.is_null());
    assert_eq!(project.layer_value.unwrap()["tools"]["default"], "ask");

    let global_custom = serde_json::from_value::<RawConfig>(json!({"permission_profile":""}))
        .unwrap()
        .resolve()
        .unwrap();
    assert_eq!(global_custom.permission_profile, None);
    assert_eq!(
        global_custom.permission,
        agena_domain::PermissionConfig::global_default()
    );
}

#[test]
fn named_permissions_replace_one_layer_and_custom_overrides_remain_separate() {
    let raw = |value: Value| serde_json::from_value::<RawConfig>(value).unwrap();
    let global = raw(json!({
        "access_control": {"profiles": {
            "reader": {"name":"Reader", "complete":true, "permission":{"path":{"workspace":"readonly"}}},
            "offline": {"name":"Offline", "complete":true}
        }},
        "permission_profile": "reader",
        "permission": {"tools":{"names":{"agena.fs.write":"allow"}}}
    }));
    let published = global.clone().resolve().unwrap();
    assert_eq!(published.permission_profile.as_deref(), Some("reader"));
    let value = serde_json::to_value(&published.permission).unwrap();
    assert_eq!(value["path"]["workspace"], "readonly");
    assert_eq!(value["tools"]["default"], "deny");
    assert!(value["tools"]["names"].get("agena.fs.write").is_none());

    let mut workspace = global.clone();
    workspace.merge_project_from_with_keys(
        raw(json!({"permission":{"tools":{"default":"ask"}}})),
        Default::default(),
    );
    let inherited = serde_json::to_value(workspace.resolve().unwrap().permission).unwrap();
    assert_eq!(inherited["path"]["workspace"], "readonly");
    assert_eq!(inherited["tools"]["default"], "ask");
    assert!(inherited["tools"]["names"].get("agena.fs.write").is_none());

    let mut workspace = global.clone();
    workspace.merge_project_from_with_keys(
        raw(json!({"permission_profile":"offline","permission":{"network":{"default":"allow"}}})),
        Default::default(),
    );
    let selected = workspace.resolve().unwrap();
    assert_eq!(selected.permission_profile.as_deref(), Some("offline"));
    assert_eq!(
        selected.permission,
        agena_domain::PermissionConfig::default().standalone()
    );
    let mut custom = global;
    custom.permission_profile = None;
    let restored = serde_json::to_value(custom.resolve().unwrap().permission).unwrap();
    assert_eq!(restored["tools"]["names"]["agena.fs.write"], "allow");
}

#[test]
fn empty_raw_config_resolves_to_a_writable_project_and_outbound_network() {
    for document in [
        json!({}),
        json!({"permission":{}}),
        json!({"permission":{"path":{}}}),
    ] {
        let resolved = serde_json::from_value::<RawConfig>(document)
            .unwrap()
            .resolve()
            .unwrap();
        let permission = serde_json::to_value(&resolved.permission).unwrap();
        assert_eq!(permission["path"]["workspace"], "readwrite");
        assert_eq!(permission["path"]["external"], "readonly");
        assert_eq!(
            permission["network"],
            json!({"version":2,"default":"allow","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
        );
        assert_eq!(permission["tools"]["default"], "allow");
        assert!(resolved.sandbox);
        assert!(resolved.resource_guard);
    }
}

#[test]
fn partial_permission_overlay_keeps_unset_resource_defaults() {
    let resolved = serde_json::from_value::<RawConfig>(json!({"permission":{
        "path":{"rules":{"<workspace>/secrets":"deny"}},
        "tools":{"names":{"agena.shell.exec":"ask"}}
    }}))
    .unwrap()
    .resolve()
    .unwrap();
    let permission = serde_json::to_value(resolved.permission).unwrap();
    assert_eq!(permission["path"]["workspace"], "readwrite");
    assert_eq!(permission["path"]["external"], "readonly");
    assert_eq!(permission["path"]["rules"]["<workspace>/secrets"], "deny");
    assert_eq!(
        permission["network"],
        json!({"version":2,"default":"allow","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
    );
    assert_eq!(permission["tools"]["names"]["agena.shell.exec"], "ask");
}

#[test]
fn project_overrides_preserve_explicit_parent_readonly_deny_and_offline_rules() {
    for mode in ["readonly", "deny"] {
        let network = json!({"version":2,"default":"deny","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"});
        let mut global = serde_json::from_value::<RawConfig>(json!({"permission":{
            "path":{"workspace":mode},
            "network":network
        }}))
        .unwrap();
        let project = serde_json::from_value::<RawConfig>(json!({"permission":{
            "tools":{"default":"ask"}
        }}))
        .unwrap();
        global.merge_project_from_with_keys(project, Default::default());
        let permission = serde_json::to_value(global.resolve().unwrap().permission).unwrap();
        assert_eq!(permission["path"]["workspace"], mode);
        assert_eq!(permission["path"]["external"], "readonly");
        assert_eq!(
            permission["network"],
            json!({"version":2,"default":"deny","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
        );
        assert_eq!(permission["tools"]["default"], "ask");
    }
}

#[test]
fn shipped_defaults_can_be_saved_in_global_and_workspace_layers() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    let permission =
        serde_json::to_value(agena_domain::PermissionConfig::global_default()).unwrap();
    for (layer, path) in [
        (ConfigSettingsLayer::Global, &global),
        (ConfigSettingsLayer::Workspace, &workspace),
    ] {
        set_layered_file_setting(&global, &workspace, layer, input(permission.clone())).unwrap();
        let text = fs::read_to_string(path).unwrap();
        validate_layered_config_text(&global, &workspace, layer, &text, &EmptyEnvironment).unwrap();
        let resolved = serde_json::from_str::<RawConfig>(&text)
            .unwrap()
            .resolve()
            .unwrap();
        let saved = serde_json::to_value(resolved.permission).unwrap();
        assert_eq!(saved["path"]["workspace"], "readwrite");
        assert_eq!(saved["path"]["external"], "readonly");
        assert_eq!(
            saved["network"],
            json!({"version":2,"default":"allow","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
        );
    }
}

#[test]
fn invalid_permission_never_replaces_the_file_even_when_validation_is_disabled() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agena.json");
    let before = b"{\n  \"permission\": {\"path\": {\"workspace\": \"readonly\"}}\n}\n";
    fs::write(&path, before).unwrap();
    for invalid in [
        json!({"path":{"workspace":{"read":"deny","write":"allow"}}}),
        json!({"path":{"workspace":"ask"}}),
        json!({"path":{"rules":{"<workspace>/**/*.key":"deny"}}}),
        json!({"path":{"rules":{"<workspace>/secret":"deny","<workspace>/secret/file":"readwrite"}}}),
        json!({"network":{"rules":{"https://example.com/private":"allow"}}}),
        json!({"network":{"internet":"allow"}}),
        json!({"network":{"egress":{"default":"allow"}}}),
        json!({"network":{"default":"ask"}}),
        json!({"network":{"allow":[{"to":"example.com"}]}}),
        json!({"network":{"allow":[{"protocol":"tcp"}]}}),
        json!({"network":{"allow":[{"to":[]}]}}),
        json!({"network":{"allow":[{"to":"*","ports":[]}]}}),
        json!({"network":{"allow":[{"to":"*","protocol":"tcp","ports":[0]}]}}),
        json!({"network":{"allow":[{"to":"*","protocol":"tcp","ports":["443-80"]}]}}),
        json!({"network":{"allow":[{"to":"*","protocol":"icmp","ports":[53]}]}}),
        json!({"network":{"deny":[{"to":"192.0.2.0/24","except":["198.51.100.0/24"]}]}}),
        json!({"tools":{"rules":{"agena.fs.read":{"**/secret/**":"deny"}}}}),
        json!({"tools":{"names":{"shell.exec":"allow","agena.shell.exec":"deny"}}}),
    ] {
        let error = set_runtime_file_setting(&path, input(invalid), None).unwrap_err();
        assert!(error.diagnostic().contains("permission"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn dry_run_still_rejects_unsupported_permissions_without_creating_a_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agena.json");
    let mut update = input(json!({"path":{"external":"auto"}}));
    update.options.dry_run = true;
    let error = set_runtime_file_setting(&path, update, None).unwrap_err();
    assert!(error.diagnostic().contains("permission"));
    assert!(!path.exists());
}

#[test]
fn native_network_nulls_and_noncanonical_cidrs_never_replace_saved_settings() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    let before = br#"{"permission":{"network":{"default":"allow"}}}"#;
    fs::write(&global, before).unwrap();
    fs::create_dir_all(workspace.parent().unwrap()).unwrap();
    fs::write(&workspace, before).unwrap();

    for (network, field) in [
        (json!(null), "permission.network"),
        (json!({"default":null}), "permission.network.default"),
        (json!({"allow":null}), "permission.network.allow"),
        (
            json!({"allow":[{"to":null}]}),
            "permission.network.allow[0].to",
        ),
        (
            json!({"allow":[{"to":"*","ports":[null]}]}),
            "permission.network.allow[0].ports[0]",
        ),
        (
            json!({"allow":[{"to":"192.0.2.7/24"}]}),
            "permission.network.allow[0].to",
        ),
        (
            json!({"deny":[{"to":"2001:db8::/32","except":["2001:db8::1/64"]}]}),
            "permission.network.deny[0].except[0]",
        ),
    ] {
        for path in ["permission", "permission.network"] {
            let mut update = input(if path == "permission" {
                json!({"network":network.clone()})
            } else {
                network.clone()
            });
            update.path = path.into();
            let error = set_runtime_file_setting(&global, update.clone(), None).unwrap_err();
            assert!(error.diagnostic().contains(field), "{error}");
            assert_eq!(fs::read(&global).unwrap(), before);

            let error = set_layered_file_setting(
                &global,
                &workspace,
                ConfigSettingsLayer::Workspace,
                update,
            )
            .unwrap_err();
            assert!(error.to_string().contains(field), "{error}");
            assert_eq!(fs::read(&workspace).unwrap(), before);
            assert_eq!(fs::read(&global).unwrap(), before);
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn explicit_empty_network_is_saved_and_replaces_the_complete_parent_policy() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    set_runtime_file_setting(
        &global,
        input(json!({"network":{
            "default":"allow",
            "allow":[{"to":"192.0.2.0/24"}],
            "deny":[{"to":"192.0.2.128/25"}]
        }})),
        None,
    )
    .unwrap();
    set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        input(json!({"network":{"version":2,"default":"deny","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"}})),
    )
    .unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&workspace).unwrap()).unwrap();
    assert_eq!(
        saved["permission"]["network"],
        json!({"version":2,"default":"deny","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
    );
    let global_value: Value = serde_json::from_slice(&fs::read(&global).unwrap()).unwrap();
    let mut merged: agena_domain::PermissionConfig =
        serde_json::from_value(global_value["permission"].clone()).unwrap();
    merged.merge_from(serde_json::from_value(saved["permission"].clone()).unwrap());
    let egress = merged.network.unwrap().egress.unwrap();
    assert_eq!(egress.default, Some(agena_domain::NetworkAction::Deny));
    assert_eq!(egress.allow, Some(vec![]));
    assert_eq!(egress.deny, Some(vec![]));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn network_editor_reads_the_complete_parent_before_the_selected_layer() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace.json");
    let parent = json!({"version":2,"default":"allow","allow":[],"deny":[{"to":"192.0.2.0/24"}],"inbound":"deny","hostLoopback":"deny"});
    let selected = json!({"version":2,"default":"deny","allow":[{"to":"198.51.100.10","protocol":"tcp","ports":[443]}],"deny":[],"inbound":"deny","hostLoopback":"deny"});
    fs::write(
        &global,
        json!({"permission":{"network":parent}}).to_string(),
    )
    .unwrap();
    fs::write(
        &workspace,
        json!({"permission":{"network":selected}}).to_string(),
    )
    .unwrap();
    let mut query = agena_runtime_config::ConfigSettingsGetInput::default();
    query.target.path = Some("permission".into());
    let response = agena_runtime_config::read_runtime_layer_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        query.clone(),
    )
    .unwrap();
    assert_eq!(response.value["network"], selected);
    assert_eq!(response.inherited_value.unwrap()["network"], parent);

    query.target.path = Some("permission.network".into());
    let response = agena_runtime_config::read_runtime_layer_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        query.clone(),
    )
    .unwrap();
    assert_eq!(response.inherited_value, Some(parent.clone()));
    assert_eq!(response.value, selected);
    let response = agena_runtime_config::read_runtime_layer_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        query,
    )
    .unwrap();
    assert_eq!(response.value, parent);
    assert!(response.inherited_value.is_none());
    assert_eq!(
        response.default_value,
        Some(
            json!({"version":2,"default":"allow","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
        )
    );
}

#[test]
fn missing_network_layer_exposes_defaults_without_creating_files() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace.json");
    let mut query = agena_runtime_config::ConfigSettingsGetInput::default();
    query.target.path = Some("permission.network".into());
    let response = agena_runtime_config::read_runtime_layer_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        query,
    )
    .unwrap();
    assert!(!response.config_found);
    assert!(response.value.is_null());
    assert_eq!(
        response.inherited_value,
        Some(
            json!({"version":2,"default":"allow","allow":[],"deny":[],"inbound":"deny","hostLoopback":"deny"})
        )
    );
    assert!(!global.exists());
    assert!(!workspace.exists());
}

#[test]
fn missing_path_layer_exposes_writable_project_defaults_without_creating_files() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace.json");
    let mut query = agena_runtime_config::ConfigSettingsGetInput::default();
    query.target.path = Some("permission.path".into());
    let response = agena_runtime_config::read_runtime_layer_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        query,
    )
    .unwrap();
    assert!(!response.config_found);
    assert!(response.value.is_null());
    let inherited = response.inherited_value.unwrap();
    assert_eq!(inherited["workspace"], "readwrite");
    assert_eq!(inherited["external"], "readonly");
    assert!(!global.exists());
    assert!(!workspace.exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unsupported_native_backend_policy_cannot_be_saved() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agena.json");
    let before = b"{}\n";
    fs::write(&path, before).unwrap();
    let invalid = if cfg!(target_os = "linux") {
        json!({"network":{"inbound":"allow"}})
    } else {
        json!({"network":{"allow":[{"to":"192.0.2.1"}]}})
    };
    let error = set_runtime_file_setting(&path, input(invalid), None).unwrap_err();
    assert!(error.diagnostic().contains("permission.network"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn ambiguous_legacy_literal_allow_does_not_silently_become_recursive() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agena.json");
    let error = set_runtime_file_setting(
        &path,
        input(json!({"path":{"rules":{
            "<workspace>/input":{"read":"allow","write":"deny"}
        }}})),
        None,
    )
    .unwrap_err();
    assert!(error.diagnostic().contains("permission"));
    assert!(!path.exists());
}

#[test]
fn composed_validator_cannot_be_bypassed_by_validate_false() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("agena.json");
    fs::write(&path, "{}\n").unwrap();
    let validator = |_: &std::path::Path, _: &str| {
        Err(RuntimeConfigSettingsError::invalid_input(
            "permission.path.rules conflicts with inherited policy",
        ))
    };
    let error = set_runtime_file_setting(
        &path,
        input(json!({"path":{"workspace":"readonly"}})),
        Some(&validator),
    )
    .unwrap_err();
    assert!(error.diagnostic().contains("inherited policy"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
}

#[test]
fn composed_layers_reject_a_child_allow_under_an_inherited_deny() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    fs::write(
        &global,
        r#"{"permission":{"path":{"rules":{"<workspace>/secret":"deny"}}}}"#,
    )
    .unwrap();
    let error = validate_layered_config_text(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        r#"{"permission":{"path":{"rules":{"<workspace>/secret/file":"readwrite"}}}}"#,
        &EmptyEnvironment,
    )
    .unwrap_err();
    assert!(error.to_string().contains("secret"), "{error}");
}

#[cfg(unix)]
#[test]
fn composed_validation_rejects_conflicts_after_symbolic_link_resolution() {
    let root = tempfile::tempdir().unwrap();
    let workspace_root = root.path().join("workspace");
    fs::create_dir_all(workspace_root.join("data")).unwrap();
    std::os::unix::fs::symlink(workspace_root.join("data"), workspace_root.join("shortcut"))
        .unwrap();
    let global = root.path().join("global.json");
    let workspace = workspace_root.join(".agena/agena.json");
    let document = json!({"permission":{"path":{"rules":{
        "<workspace>/data":"deny",
        "<workspace>/shortcut/file":"readwrite"
    }}}});
    let error = validate_layered_config_text(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        &document.to_string(),
        &EmptyEnvironment,
    )
    .unwrap_err();
    assert!(error.to_string().contains("conflict"), "{error}");
}

#[test]
fn a_temporary_workspace_can_have_separate_readonly_inputs_and_writable_outputs() {
    let root = tempfile::tempdir().unwrap();
    validate_layered_config_text(
        &root.path().join("global.json"),
        &root.path().join("workspace/.agena/agena.json"),
        ConfigSettingsLayer::Workspace,
        r#"{"permission":{"path":{"workspace":"deny","external":"deny","rules":{"<workspace>/input":"readonly","<workspace>/output":"readwrite"}}}}"#,
        &EmptyEnvironment,
    ).unwrap();
}

#[test]
fn shared_and_other_tasks_private_temporary_grants_are_rejected_before_save() {
    let root = tempfile::tempdir().unwrap();
    for pattern in ["<tmp>", "<tmp>/agena-sandbox-another-task/result"] {
        let error = validate_layered_config_text(
            &root.path().join("global.json"),
            &root.path().join("workspace/.agena/agena.json"),
            ConfigSettingsLayer::Workspace,
            &json!({"permission":{"path":{"rules":{pattern:"readwrite"}}}}).to_string(),
            &EmptyEnvironment,
        )
        .unwrap_err();
        assert!(error.to_string().contains("temporary"), "{error}");
    }
}

#[test]
fn cli_layered_save_enforces_permissions_even_when_validate_is_false() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    fs::write(&global, "{}\n").unwrap();
    let error = agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        input(json!({"path":{"rules":{"<workspace>/**/*.key":"deny"}}})),
    )
    .unwrap_err();
    assert!(error.to_string().contains("permission"), "{error}");
    assert_eq!(fs::read_to_string(&global).unwrap(), "{}\n");
}

#[test]
fn ordinary_nested_read_and_write_modes_can_be_saved() {
    for (parent_mode, child_mode) in [("readonly", "readwrite"), ("readwrite", "readonly")] {
        let directory = tempfile::tempdir().unwrap();
        let global = directory.path().join("global.json");
        let workspace = directory.path().join("workspace/.agena/agena.json");
        let permission = json!({"path":{"workspace":"deny", "external":"deny", "rules":{
            "<workspace>/data":parent_mode,
            "<workspace>/data/reference":child_mode
        }}});
        let validator_global = global.clone();
        let validator_workspace = workspace.clone();
        let validator = move |_: &std::path::Path, text: &str| {
            validate_layered_config_text(
                &validator_global,
                &validator_workspace,
                ConfigSettingsLayer::Global,
                text,
                &EmptyEnvironment,
            )
            .map_err(agena_runtime_config::config_error_to_settings_error)
        };
        set_runtime_file_setting(&global, input(permission), Some(&validator)).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(
            saved["permission"]["path"]["rules"]["<workspace>/data"],
            parent_mode
        );
        assert_eq!(
            saved["permission"]["path"]["rules"]["<workspace>/data/reference"],
            child_mode
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn custom_profile_network_policy_respects_sandbox_flag() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let workspace = root.path().join("workspace/.agena/agena.json");
    fs::write(&global, "{}\n").unwrap();

    let profile_network = if cfg!(target_os = "linux") {
        json!({
            "version": 2,
            "default": "allow",
            "inbound": "allow",
            "hostLoopback": "allow"
        })
    } else {
        json!({
            "version": 2,
            "default": "deny",
            "allow": [{"to": "192.0.2.1"}]
        })
    };
    let profiles_value = json!({
        "profiles": {
            "danger": {
                "name": "Danger",
                "complete": true,
                "permission": {
                    "network": profile_network
                }
            }
        }
    });
    let set_profiles = ConfigSettingsSetInput {
        path: "access_control".to_string(),
        value: profiles_value.clone(),
        options: ConfigSettingsEditOptions {
            validate: true,
            ..Default::default()
        },
    };

    // With default sandbox=true, native MXC sandbox capability limits reject the profile.
    let err = agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        set_profiles.clone(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("access_control.profiles.danger.permission"),
        "{err}"
    );

    // Disabling sandbox allows saving the profile in global settings.
    agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        ConfigSettingsSetInput {
            path: "sandbox".to_string(),
            value: json!(false),
            options: ConfigSettingsEditOptions {
                validate: true,
                ..Default::default()
            },
        },
    )
    .unwrap();
    agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        set_profiles,
    )
    .unwrap();

    // Workspace settings inherit global sandbox=false and can also save the policy.
    agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Workspace,
        input(json!({"network": profile_network})),
    )
    .unwrap();

    // Re-enabling sandbox is rejected while the incompatible profile exists.
    let reenable_err = agena_runtime_config::set_layered_file_setting(
        &global,
        &workspace,
        ConfigSettingsLayer::Global,
        ConfigSettingsSetInput {
            path: "sandbox".to_string(),
            value: json!(true),
            options: ConfigSettingsEditOptions {
                validate: true,
                ..Default::default()
            },
        },
    )
    .unwrap_err();
    assert!(
        reenable_err.to_string().contains("permission.network"),
        "{reenable_err}"
    );
}
