use std::fs;

use agena_runtime_config::{
    ConfigSettingsEditOptions, ConfigSettingsLayer, ConfigSettingsSetInput,
    set_layered_file_setting, set_runtime_file_setting,
};
use serde_json::{Value, json};

fn options() -> ConfigSettingsEditOptions {
    ConfigSettingsEditOptions {
        reload: false,
        validate: false,
        ..Default::default()
    }
}

#[test]
fn first_network_leaf_write_creates_a_sparse_version_two_overlay() {
    for runtime in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global.json");
        let workspace = root.path().join("workspace.json");
        fs::write(&global, json!({"sandbox":false}).to_string()).unwrap();
        let input = ConfigSettingsSetInput {
            path: "permission.network.default".into(),
            value: json!("deny"),
            options: options(),
        };
        if runtime {
            set_runtime_file_setting(&workspace, input, None).unwrap();
        } else {
            set_layered_file_setting(&global, &workspace, ConfigSettingsLayer::Workspace, input)
                .unwrap();
        }
        let saved: Value = serde_json::from_str(&fs::read_to_string(&workspace).unwrap()).unwrap();
        assert_eq!(
            saved["permission"]["network"],
            json!({"version":2,"default":"deny"})
        );
    }
}
