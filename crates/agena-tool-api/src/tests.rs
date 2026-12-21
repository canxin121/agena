use super::*;
use agena_domain::{StructuredObject, ToolApiCall, ToolApiFunction};
use serde_json::json;

fn call(function: ToolApiFunction, arguments: serde_json::Value) -> ToolApiCall {
    ToolApiCall {
        function,
        arguments: StructuredObject::try_from(arguments).unwrap(),
    }
}

fn catalog() -> ToolApiCatalog {
    ToolApiCatalog {
        tools: vec![
            CatalogTool {
                name: "fs.read".into(),
                canonical_name: "agena.fs.read".into(),
                plugin_id: "agena.fs".into(),
                summary: "Read a file".into(),
                help: "Read UTF-8 files; line numbers start at 1.".into(),
                tags: vec!["read_only".into()],
                input_schema: json!({"type":"object","required":["file_path"],"properties":{"file_path":{"type":"string"}}}),
                input_usage: Some("file_path: required string".into()),
                input_examples: vec![r#"{"file_path":"a.txt"}"#.into()],
                output_schema: json!({"type":"object"}),
            },
            CatalogTool {
                name: "shell.exec".into(),
                canonical_name: "agena.shell.exec".into(),
                plugin_id: "agena.shell".into(),
                summary: "Run a command".into(),
                help: "Wait for completion.".into(),
                tags: vec!["shell".into()],
                input_schema: json!({"type":"object"}),
                input_usage: None,
                input_examples: vec![],
                output_schema: json!({}),
            },
        ],
        plugins: vec![CatalogPlugin {
            id: "agena.fs".into(),
            version: "1".into(),
            summary: "Filesystem".into(),
            help: "Use for workspace file read, search, PDF extraction, and revision-checked edits.".into(),
            tags: vec![],
            tool_count: 1,
        }],
    }
}

#[test]
fn protocol_registry_exists_without_any_plugin_host_or_execution_registry() {
    let definitions = ToolApiRegistry.definitions();
    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.name.as_str())
            .collect::<Vec<_>>(),
        ["tools_list", "tools_help", "tools_call", "plugins_list"]
    );
    for definition in definitions {
        assert_eq!(definition.input_schema["type"], "object");
        let wire = serde_json::to_value(definition).unwrap();
        assert!(wire.get("handler_key").is_none());
        assert!(wire.get("plugin_name").is_none());
    }
    let result = ToolApiCatalog::default()
        .dispatch(&call(ToolApiFunction::List, json!({})))
        .unwrap();
    let ToolApiAction::Respond(response) = result else {
        panic!("discovery must not execute");
    };
    assert!(response.output_text.contains("returned 0 of 0"));
}

#[test]
fn only_tools_call_produces_an_execution_request_and_preserves_inner_input() {
    let input = json!({"file_path":"a.txt","offset":7});
    let action = ToolApiCatalog::default()
        .dispatch(&call(
            ToolApiFunction::Call,
            json!({
                "tool":"fs.read","input":input,
            }),
        ))
        .unwrap();
    let ToolApiAction::Execute(request) = action else {
        panic!("expected execution boundary");
    };
    assert_eq!(request.tool, "fs.read");
    assert_eq!(serde_json::Value::from(request.input), input);
}

#[test]
fn tools_call_accepts_object_and_json_string_inputs_without_changing_values() {
    let input = json!({
        "command": "printf '%s\\n' '\"quoted\"'\nprintf '%s' '你好'",
        "workdir": "a\\b\"c",
        "nested": {"items": [null, true, 7, "\\|"], "empty": {}},
    });
    for (wire_input, expected) in [
        (input.clone(), input.clone()),
        (json!(input.to_string()), input),
        (json!(" \n {} \t "), json!({})),
    ] {
        let ToolApiAction::Execute(request) = catalog()
            .dispatch(&call(
                ToolApiFunction::Call,
                json!({"tool":"shell.exec", "input":wire_input}),
            ))
            .unwrap()
        else {
            panic!("expected execution boundary");
        };
        assert_eq!(request.tool, "shell.exec");
        assert_eq!(serde_json::Value::from(request.input), expected);
    }
}

#[test]
fn tools_call_rejects_invalid_json_and_non_object_encoded_inputs() {
    for input in ["", "{", r#"{"command":"\|"}"#, "{} trailing"] {
        let error = catalog()
            .dispatch(&call(
                ToolApiFunction::Call,
                json!({"tool":"shell.exec", "input":input}),
            ))
            .unwrap_err();
        assert!(error.0.contains("shell.exec"), "{error}");
        assert!(error.0.contains("invalid JSON"), "{error}");
    }
    for input in ["[]", "null", "true", "7", r#""{}""#] {
        let error = catalog()
            .dispatch(&call(
                ToolApiFunction::Call,
                json!({"tool":"shell.exec", "input":input}),
            ))
            .unwrap_err();
        assert!(error.0.contains("must decode to a JSON object"), "{error}");
    }
}

#[test]
fn tools_call_schema_advertises_both_input_representations() {
    let definition = ToolApiRegistry
        .definitions()
        .into_iter()
        .find(|definition| definition.name == "tools_call")
        .unwrap();
    let mut input = &definition.input_schema["properties"]["input"];
    if let Some(reference) = input["$ref"].as_str() {
        input = definition
            .input_schema
            .pointer(reference.strip_prefix('#').unwrap())
            .unwrap();
    }
    let types = input["anyOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| variant["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(types, ["object", "string"]);
    assert_eq!(definition.input_schema["additionalProperties"], false);
    assert!(
        definition
            .description
            .contains("JSON string encoding that object")
    );
}

#[test]
fn malformed_call_envelopes_and_nested_protocol_calls_never_reach_execution() {
    for arguments in [
        json!({}),
        json!({"tool":"fs.read"}),
        json!({"tool":"fs.read","input":null}),
        json!({"tool":"fs.read","input":true}),
        json!({"tool":"fs.read","input":7}),
        json!({"tool":"fs.read","input":[]}),
        json!({"tool":"fs.read","input":[],"extra":true}),
        json!({"tool":"fs.read","input":{},"extra":true}),
        json!({"tool":" ","input":{}}),
        json!({"tool":"tools_call","input":{}}),
        json!({"tool":"tools_help","input":{}}),
        json!({"tool":"tools_list","input":{}}),
        json!({"tool":"plugins_list","input":{}}),
        json!({"tool":"approve_action","input":{}}),
        json!({"tool":"block_action","input":{}}),
        json!({"tool":"agena.tools.call","input":{}}),
    ] {
        assert!(
            catalog()
                .dispatch(&call(ToolApiFunction::Call, arguments.clone()))
                .is_err(),
            "{arguments}"
        );
    }
}

#[test]
fn stringified_inputs_keep_envelope_and_nested_protocol_restrictions() {
    for tool in [
        "tools_call",
        "tools_help",
        "tools_list",
        "plugins_list",
        "approve_action",
        "block_action",
        "agena.tools.call",
    ] {
        let error = catalog()
            .dispatch(&call(
                ToolApiFunction::Call,
                json!({"tool":tool, "input":"{}"}),
            ))
            .unwrap_err();
        assert!(error.0.contains("must name an execution tool"), "{error}");
    }
    assert!(
        catalog()
            .dispatch(&call(
                ToolApiFunction::Call,
                json!({"tool":"fs.read", "input":"{}", "extra":true}),
            ))
            .is_err()
    );
}

#[test]
fn tool_listing_filters_plugin_batches_and_retains_pagination() {
    let action = catalog()
        .dispatch(&call(
            ToolApiFunction::List,
            json!({
                "plugin":["fs","agena.shell"],"limit":1,
            }),
        ))
        .unwrap();
    let ToolApiAction::Respond(response) = action else {
        panic!();
    };
    assert!(response.output_text.contains("returned 1 of 2"));
    assert!(response.output_text.contains("fs.read"));
    assert!(!response.output_text.contains("shell.exec"));
    assert!(response.output_text.contains("offset: 1"));
    let ToolApiAction::Respond(response) = catalog()
        .dispatch(&call(ToolApiFunction::List, json!({"offset":1})))
        .unwrap()
    else {
        panic!();
    };
    assert!(response.output_text.contains("shell.exec"));
    assert!(response.output_text.contains("More available: no"));
}

#[test]
fn help_returns_live_contracts_and_batch_failures_without_executing() {
    let action = catalog()
        .dispatch(&call(
            ToolApiFunction::Help,
            json!({"tool":["agena.fs.read","missing.tool"]}),
        ))
        .unwrap();
    let ToolApiAction::Respond(response) = action else {
        panic!();
    };
    assert!(response.output_text.contains("Tool: fs.read [read_only]"), "{}", response.output_text);
    assert!(response.output_text.contains("file_path: str"), "{}", response.output_text);
    assert!(response.output_text.contains("line numbers start at 1"), "{}", response.output_text);
    assert!(response.output_text.contains("missing.tool"), "{}", response.output_text);
    assert!(response.output_text.contains("tools_call(tool, input: object | JSON string)"), "{}", response.output_text);
    // Compact IDL must not emit redundant raw JSON schema or null output sections.
    assert!(!response.output_text.contains("Input schema:"), "{}", response.output_text);
    assert!(!response.output_text.contains("Output schema:"), "{}", response.output_text);
    assert!(response.summary.contains("1 unavailable"));
    // The session records the taught contracts from this list alone, so an
    // unavailable name must never appear as if it had been explained.
    assert_eq!(response.helped_tools, ["agena.fs.read", "fs.read"]);
    assert!(
        catalog()
            .dispatch(&call(ToolApiFunction::Help, json!({"tool":"tools_list"})))
            .is_err()
    );
}

#[test]
fn batch_help_emits_call_footer_once_and_omits_null_output() {
    let ToolApiAction::Respond(response) = catalog()
        .dispatch(&call(
            ToolApiFunction::Help,
            json!({"tool":["fs.read","shell.exec"]}),
        ))
        .unwrap()
    else {
        panic!("expected help response");
    };
    assert_eq!(
        response
            .output_text
            .matches("Call via tools_call(tool, input: object | JSON string)")
            .count(),
        1,
        "{}",
        response.output_text
    );
    assert!(!response.output_text.contains("Output:
"), "{}", response.output_text);
}

#[test]
fn listing_tools_establishes_no_contract() {
    for function in [ToolApiFunction::List, ToolApiFunction::PluginsList] {
        let action = catalog().dispatch(&call(function, json!({}))).unwrap();
        let ToolApiAction::Respond(response) = action else {
            panic!();
        };
        assert!(
            response.helped_tools.is_empty(),
            "{function:?} taught a contract without rendering one"
        );
    }
}

#[test]
fn empty_batches_unknown_fields_and_invalid_pagination_are_rejected() {
    for arguments in [
        json!({"plugin":[]}),
        json!({"plugin":[""]}),
        json!({"offset":-1}),
        json!({"unknown":true}),
    ] {
        assert!(
            catalog()
                .dispatch(&call(ToolApiFunction::List, arguments))
                .is_err()
        );
    }
    for arguments in [
        json!({"tool":[]}),
        json!({"tool":[""]}),
        json!({"tool":"fs.read","extra":true}),
    ] {
        assert!(
            catalog()
                .dispatch(&call(ToolApiFunction::Help, arguments))
                .is_err()
        );
    }
}

#[test]
fn plugin_listing_is_a_catalog_query_with_no_protocol_plugin() {
    let action = catalog()
        .dispatch(&call(ToolApiFunction::PluginsList, json!({})))
        .unwrap();
    let ToolApiAction::Respond(response) = action else {
        panic!();
    };
    assert!(response.output_text.contains("agena.fs"));
    assert!(response.output_text.contains("1 tool(s)"));
    assert!(!response.output_text.contains("agena.tools"));
}

#[test]
fn shell_help_retains_the_visible_shell_family_without_plugin_handles() {
    let mut catalog = catalog();
    let mut spawn = catalog.tools[1].clone();
    spawn.name = "shell.spawn".into();
    spawn.canonical_name = "agena.shell.spawn".into();
    catalog.tools.push(spawn);
    let ToolApiAction::Respond(response) = catalog
        .dispatch(&call(ToolApiFunction::Help, json!({"tool":"shell.exec"})))
        .unwrap()
    else {
        panic!();
    };
    assert!(response.output_text.contains("Available Shell tools:"));
    assert!(response.output_text.contains("`shell.exec`"));
    assert!(response.output_text.contains("`shell.spawn`"));
    assert!(!response.output_text.contains("`shell.stop`"));
}

#[test]
fn help_renders_each_contract_once_across_compact_and_canonical_names() {
    let ToolApiAction::Respond(response) = catalog()
        .dispatch(&call(
            ToolApiFunction::Help,
            json!({"tool":["fs.read","agena.fs.read","fs.read"]}),
        ))
        .unwrap()
    else {
        panic!("expected help response")
    };
    assert_eq!(response.output_text.matches("Tool: fs.read").count(), 1);
    assert_eq!(response.helped_tools, ["agena.fs.read", "fs.read"]);
}

#[test]
fn tools_list_query_ranks_relevant_tools_and_combines_with_plugin_filter() {
    let mut cat = catalog();
    cat.tools.push(CatalogTool {
        name: "mcp.github.create_issue".into(),
        canonical_name: "mcp.github.create_issue".into(),
        plugin_id: "agena.mcp".into(),
        summary: "Create a new GitHub issue in a repository".into(),
        help: "Creates an issue with title and body".into(),
        tags: vec!["mcp".into(), "github".into(), "issue".into()],
        input_usage: None,
        input_examples: vec![],
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
    });
    cat.tools.push(CatalogTool {
        name: "mcp.slack.post_message".into(),
        canonical_name: "mcp.slack.post_message".into(),
        plugin_id: "agena.mcp".into(),
        summary: "Post a message to a Slack channel".into(),
        help: "Sends a Slack message".into(),
        tags: vec!["mcp".into(), "slack".into()],
        input_usage: None,
        input_examples: vec![],
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
    });

    let ToolApiAction::Respond(resp) = cat
        .dispatch(&call(
            ToolApiFunction::List,
            json!({"plugin": "mcp", "query": "github issue", "limit": 5}),
        ))
        .unwrap()
    else {
        panic!("expected list response");
    };
    assert!(resp.output_text.contains("mcp.github.create_issue"), "{}", resp.output_text);
    assert!(!resp.output_text.contains("mcp.slack.post_message"), "{}", resp.output_text);
}


#[test]
fn parse_json_tolerant_repairs_raw_control_chars_and_invalid_escapes() {
    // Raw newline + tab inside string literal
    let raw_nl = "{\"text\":\"line1\n\tline2\"}";
    let parsed = crate::parse_json_tolerant(raw_nl).unwrap();
    assert_eq!(parsed["text"], "line1\n\tline2");

    // Invalid regex escapes (\s, \d) and invalid \u in Windows path (C:\users\demo\app.txt)
    let raw_esc = r#"{"pattern":"\s+\d+","path":"C:\users\demo\app.txt","ok":"\u0041"}"#;
    let parsed = crate::parse_json_tolerant(raw_esc).unwrap();
    assert_eq!(parsed["pattern"], r"\s+\d+");
    assert_eq!(parsed["path"], r"C:\users\demo\app.txt");
    assert_eq!(parsed["ok"], "A");

    // Genuinely broken JSON still returns an error
    assert!(crate::parse_json_tolerant("{not json").is_err());
}

#[test]
fn plugins_list_and_tools_list_surface_plugin_help_and_search_help_and_tools() {
    let mut cat = catalog();
    cat.plugins[0].summary = "Read, search, and revision-checked edit workspace files; extract PDF/Office text and inspect local images, audio, or video. Prefer over shell for normal file I/O.".into();
    cat.plugins[0].help = "Use when reading, searching, or editing workspace files, extracting PDF/Office text, or viewing local media. Prefer agena.lsp for symbol navigation.".into();

    // Unfiltered plugins_list keeps the full 160..=280 char summary without truncation and omits Guide.
    let ToolApiAction::Respond(overview) = cat
        .dispatch(&call(ToolApiFunction::PluginsList, json!({})))
        .unwrap()
    else {
        panic!("expected overview response");
    };
    assert!(overview.output_text.contains("Prefer over shell for normal file I/O."));
    assert!(!overview.output_text.contains("Guide:"));

    // Filtered plugins_list includes detailed Guide text.
    let ToolApiAction::Respond(detail) = cat
        .dispatch(&call(ToolApiFunction::PluginsList, json!({"plugin": "fs"})))
        .unwrap()
    else {
        panic!("expected detail response");
    };
    assert!(detail.output_text.contains("Guide: Use when reading, searching, or editing workspace files"));

    // Filtered tools_list prepends Plugin guidance on page 0.
    let ToolApiAction::Respond(list) = cat
        .dispatch(&call(ToolApiFunction::List, json!({"plugin": "agena.fs"})))
        .unwrap()
    else {
        panic!("expected list response");
    };
    assert!(list.output_text.contains("Plugin guidance:\n- agena.fs: Use when reading"));

    // Query matches plugin help and owned tool metadata.
    let ToolApiAction::Respond(by_help) = cat
        .dispatch(&call(ToolApiFunction::PluginsList, json!({"query": "symbol navigation"})))
        .unwrap()
    else {
        panic!("expected query response");
    };
    assert!(by_help.output_text.contains("agena.fs"));
}

#[test]
fn tools_help_renders_input_examples_and_tools_list_searches_input_params() {
    let mut cat = catalog();
    cat.tools[0].summary = "Read workspace files, list directories, extract text from PDF/Office documents, or inspect local images, audio, and video with optional line ranges and revision hashes.".into();
    cat.tools[0].input_schema = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "expected_revision": {"type": "string"}
        },
        "required": ["path"]
    });
    cat.tools[0].input_examples = vec![r#"{"path":"README.md"}"#.into()];

    // tools_list preserves summaries up to TOOL_SUMMARY_MAX_CHARS (240) and matches input parameter names.
    let ToolApiAction::Respond(list) = cat
        .dispatch(&call(ToolApiFunction::List, json!({"query": "expected_revision"})))
        .unwrap()
    else {
        panic!("expected list response");
    };
    assert!(list.output_text.contains("fs.read"));
    assert!(list.output_text.contains("optional line ranges and revision hashes."));

    // tools_help renders Examples when input_examples is populated.
    let ToolApiAction::Respond(help) = cat
        .dispatch(&call(ToolApiFunction::Help, json!({"tool": "fs.read"})))
        .unwrap()
    else {
        panic!("expected help response");
    };
    assert!(help.output_text.contains("Examples:\n  {\"path\":\"README.md\"}"));
}
