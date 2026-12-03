use super::*;

fn network_denial() -> agena_failure::Failure {
    let denial = serde_json::from_value(json!({
        "action": {
            "kind": "network_access",
            "target": "https://192.0.2.7/",
            "host": "192.0.2.7",
            "port": 443,
        },
        "reason": "no native MXC network allow rule matches this destination",
        "authority": "static_policy",
    }))
    .unwrap();
    AppError::PolicyDenied(Box::new(denial)).failure()
}

#[test]
fn provider_failure_results_hide_query_values_without_changing_execution_input() {
    let denied = network_denial();
    let invalid = *agena_plugin_host::sdk::PluginError::invalid_params(
        "credentials must come from the current provider",
    )
    .failure;
    for (name, plugin_name) in [
        ("chatgpt.files", None),
        ("agena.chatgpt.files", None),
        ("agena_chatgpt_files", None),
        ("files", Some("agena.chatgpt")),
        ("claude.files", None),
        ("gemini.files", None),
    ] {
        let input = json!({
            "action": "list",
            "id": "resource_1",
            "query": {"after": "query-secret-canary", "key": "credential-secret-canary"},
            "path": "input.txt",
        });
        let invocation = ToolInvocation {
            name: name.into(),
            plugin_name: plugin_name.map(str::to_owned),
            input: input.clone().try_into().unwrap(),
        };
        for failure in [&denied, &invalid] {
            // Exercise the complete persisted failure result, including its
            // invocation metadata, rather than only the already-safe error.
            let result = ToolResult {
                phase: ToolPhase::Failed,
                value: failure_result_value(failure, &invocation, false, None),
            };
            let public = serde_json::to_string(&result).unwrap();
            assert!(!public.contains("query-secret-canary"), "{name}: {public}");
            assert!(
                !public.contains("credential-secret-canary"),
                "{name}: {public}"
            );
            assert_eq!(
                result.value["failure"],
                serde_json::to_value(failure).unwrap()
            );
            assert_eq!(
                result.value["error"],
                serde_json::to_value(agena_failure::UserProblem::from(failure)).unwrap()
            );
            let displayed: ToolInvocation =
                serde_json::from_value(result.value["invocation"].clone()).unwrap();
            assert_eq!(displayed.name, invocation.name);
            assert_eq!(displayed.plugin_name, invocation.plugin_name);
            assert_eq!(
                Value::from(displayed.input),
                json!({
                    "action": "list", "id": "resource_1", "path": "input.txt"
                })
            );
            assert_eq!(Value::from(invocation.input.clone()), input);
        }
    }
    assert_eq!(denied.code.as_str(), "permission.denied");
    assert_eq!(
        denied.category,
        agena_failure::FailureCategory::PermissionDenied
    );
    assert!(
        denied
            .user
            .fallback
            .contains("no native MXC network allow rule")
    );
}

#[test]
fn non_provider_failure_results_keep_the_existing_invocation_projection() {
    let invocation = ToolInvocation::new(
        "agena.web.search",
        json!({"query": "public search terms"}).try_into().unwrap(),
    );
    let value = failure_result_value(&network_denial(), &invocation, false, None);
    assert_eq!(
        value["invocation"],
        serde_json::to_value(&invocation).unwrap()
    );
}

#[test]
fn model_failure_retains_safe_text_effect_state_and_typed_availability() {
    let unavailable = agena_domain::ToolUnavailableResult {
        tool_name: "fixture.write".into(),
        reason: "The write plugin is loading".into(),
        suggestions: vec!["fs.read".into()],
        source: "plugin_load".into(),
        retryable: true,
    };
    let error = AppError::ToolUnavailable(Box::new(unavailable.clone()));
    let mut failure = error.failure();
    failure.model = Some(
        agena_failure::ModelFeedback::tool_unavailable().with_text("Plugin setup has not finished"),
    );
    let result = failure_result_value(
        &failure,
        &ToolInvocation::new("fixture.write", Default::default()),
        false,
        error.tool_availability(),
    );
    let model = crate::error::replay_tool_failure(&result, ToolPhase::Failed).unwrap();
    assert_eq!(model["code"], "tool.unavailable");
    assert_eq!(model["suggestions"], json!(["fs.read"]));
    assert_eq!(model["retryable"], true);
    assert_eq!(model["model"]["text"], "Plugin setup has not finished");
    assert!(model["next_step"].as_str().unwrap().contains("Refresh"));

    let completed = crate::error::tool_model_failure(&failure, true, error.tool_availability());
    assert_eq!(completed["effect_state"], "completed");
    assert_eq!(completed["retry"], "never");
    assert_eq!(completed["retryable"], false);

    let summary =
        crate::SessionToolExecutionOutcome::ToolUnavailable(Box::new(unavailable)).into_summary();
    let payload = summary.payload.unwrap();
    assert_eq!(payload["retryable"], true);
    assert_eq!(payload["unavailable"]["suggestions"], json!(["fs.read"]));
}
