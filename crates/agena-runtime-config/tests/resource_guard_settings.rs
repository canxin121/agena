use std::{fs, path::Path};

use agena_runtime_config::{
    ConfigSettingsEditOptions, ConfigSettingsEditResponse, ConfigSettingsLayer,
    ConfigSettingsSetInput, RawConfig, set_layered_file_setting, set_runtime_file_setting,
};
use serde_json::{Value, json};

fn set(
    runtime: bool,
    path: &Path,
    input: ConfigSettingsSetInput,
) -> Result<ConfigSettingsEditResponse, String> {
    if runtime {
        set_runtime_file_setting(path, input, None).map_err(|error| error.diagnostic().to_owned())
    } else {
        set_layered_file_setting(
            path,
            path.parent().unwrap().join("workspace/.agena/agena.json"),
            ConfigSettingsLayer::Global,
            input,
        )
        .map_err(|error| error.to_string())
    }
}

#[test]
fn invalid_execution_switch_values_cannot_be_loaded_or_saved_without_validation() {
    for (field, values) in [
        (
            "resource_guard",
            vec![Value::Null, json!("false"), json!(0), json!([]), json!({})],
        ),
        (
            "sandbox",
            vec![
                json!("false"),
                json!(0),
                json!([]),
                json!({"enabled":null}),
                json!({"resource_checks":null}),
                json!({"command_hints":[]}),
                json!({"unknown":true}),
                json!({"enabled":true}),
            ],
        ),
    ] {
        for value in values {
            let mut document = json!({});
            document[field] = value.clone();
            let error = serde_json::from_value::<RawConfig>(document)
                .unwrap_err()
                .to_string();
            assert!(error.contains(field), "{error}");
            for runtime in [false, true] {
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("agena.json");
                let before = b"{}\n";
                fs::write(&path, before).unwrap();
                let result = set(
                    runtime,
                    &path,
                    ConfigSettingsSetInput {
                        path: field.into(),
                        value: value.clone(),
                        options: ConfigSettingsEditOptions {
                            validate: false,
                            ..Default::default()
                        },
                    },
                );
                assert!(result.is_err(), "{field}: {value}");
                assert_eq!(fs::read(&path).unwrap(), before);
            }
        }
    }
}
