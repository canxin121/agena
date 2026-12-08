use agena_domain::{RawOutput, ToolInvocation, ToolResultState};

use crate::*;

#[cfg(test)]
mod hosted_image_title_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hosted_image_titles_keep_prompts_out_of_the_headline() {
        for prompt in [
            "A rose".to_owned(),
            "一朵玫瑰，柔和自然光，背景中的细节保持清晰。".repeat(20),
        ] {
            let invocation = ToolInvocation::new(
                "image_generation",
                agena_domain::StructuredObject::try_from(json!({"prompt": prompt})).unwrap(),
            );
            let mut output: RawOutput = serde_json::from_value(json!({
                "payload": {"text": prompt},
                "attachments": [{
                    "kind": "image", "mime": "image/png", "filename": "rose.png",
                    "source": {"source": "local_path", "path": "/generated/rose.png"},
                }],
            }))
            .unwrap();
            assert_eq!(initial_tool_title(&invocation), "Generate image");
            assert_eq!(
                completed_tool_title(&invocation, &output),
                "Generate image · 1 image"
            );
            assert_eq!(
                completed_tool_title_for_state(&invocation, ToolResultState::Failed, &output),
                "Generate image · 1 image · failed",
            );
            output.attachments.push(output.attachments[0].clone());
            assert_eq!(
                completed_tool_title(&invocation, &output),
                "Generate image · 2 images"
            );
            assert_eq!(output.text_content(), prompt);
        }
    }
}

#[cfg(test)]
mod presentation_identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn presentation_aliases_keep_cloud_action_underscores() {
        for name in [
            "chatgpt.web_search",
            "agena.chatgpt.web_search",
            "agena_chatgpt_web_search",
        ] {
            assert_eq!(normalized_tool_identity(name), "chatgpt.web_search");
        }
        for name in [
            "shell.exec",
            "agena.shell.exec",
            "agena_shell_exec",
            " SHELL/EXEC ",
        ] {
            assert_eq!(normalized_tool_identity(name), "shell.exec");
        }
        assert_eq!(
            normalized_tool_identity("custom.Operation_name"),
            "custom.operation_name"
        );
    }

    #[test]
    fn shared_subjects_keep_tool_specific_fields_and_borrow_original_input() {
        let input = json!({
            "paths": ["中文.rs", "second.rs"],
            "description": "not the file target",
            "api_key": "private credential"
        });
        let original = input.clone();
        assert_eq!(
            invocation_title_subject("agena.fs.read_many", &input),
            "中文.rs +1"
        );
        assert_eq!(input, original);
        assert_eq!(
            invocation_title_subject("shell.read", &json!({"process_id": 42})),
            "42"
        );
        assert_eq!(
            invocation_title_subject("shell.wait", &json!({"process_id": "proc_42"})),
            "proc_42"
        );
        assert!(
            invocation_title_subject("image_generation", &json!({"prompt": "private prompt"}))
                .is_empty()
        );
        assert!(
            invocation_title_subject("plan.update", &json!({"prompt": "private prompt"}))
                .is_empty()
        );
    }
}

#[cfg(test)]
mod file_search_result_tests {
    use super::*;
    use serde_json::json;

    fn summary(tool_name: &str, payload: serde_json::Value) -> String {
        result_title_fragment_for_tool(
            tool_name,
            &RawOutput {
                payload: Some(payload),
                ..Default::default()
            },
        )
    }

    #[test]
    fn grep_counts_matched_records_without_context_or_per_file_line_totals() {
        assert_eq!(
            summary(
                "fs.grep",
                json!({
                    "mode": "content", "records": [
                        {"kind": "line", "matched": false},
                        {"kind": "line", "matched": true},
                        {"kind": "line", "matched": false}
                    ]
                })
            ),
            "1 match"
        );
        assert_eq!(
            summary(
                "agena.fs.grep",
                json!({
                    "mode": "files", "records": [{"kind": "file"}, {"kind": "file"}]
                })
            ),
            "2 matching files"
        );
        assert_eq!(
            summary(
                "agena_fs_grep",
                json!({
                    "mode": "count", "records": [
                        {"kind": "count", "count": 90, "complete": true},
                        {"kind": "count", "count": 3, "complete": false}
                    ], "truncated": true, "scan_complete": false
                })
            ),
            "2 matching files · truncated"
        );
    }

    #[test]
    fn search_preserves_reported_counts_legacy_shapes_and_unknown_results() {
        for (tool_name, payload, expected) in [
            (
                "fs.glob",
                json!({"count": " 12 ", "paths": ["a"], "truncated": true}),
                "12 matches · truncated",
            ),
            ("fs.glob", json!({"paths": ["a"]}), "1 match"),
            (
                "fs.grep",
                json!({"matches": 12, "results": ["a:1: match"]}),
                "12 matches",
            ),
            (
                "fs.grep",
                json!({"matches": 4_294_967_297_u64}),
                "4294967297 matches",
            ),
            (
                "fs.grep",
                json!({"matches": 12, "records": [{"kind": "future"}]}),
                "12 matches",
            ),
            (
                "fs.grep",
                json!({"results": ["a:1: match", "b:2: match"]}),
                "2 matches",
            ),
            (
                "fs.grep",
                json!({"mode": "files", "scan_complete": true}),
                "0 matching files",
            ),
            (
                "fs.grep",
                json!({"mode": "files", "scan_complete": false}),
                "0 matching files · incomplete",
            ),
        ] {
            assert_eq!(summary(tool_name, payload), expected);
        }
        for payload in [
            json!({}),
            json!({"mode":"files"}),
            json!({"records":[{"kind":"future"}]}),
            json!({"mode":"future", "scan_complete":true}),
            json!({"mode":null, "scan_complete":true}),
            json!({"mode":"files", "records":{"kind":"future"}, "scan_complete":true}),
            json!({"results":"malformed", "scan_complete":true}),
        ] {
            assert_eq!(
                FileSearchResultFacts::grep(payload.as_object().unwrap()).count,
                None
            );
        }
    }

    #[test]
    fn search_failure_stays_authoritative_and_summary_never_reads_file_text() {
        let mut raw = RawOutput {
            payload: Some(json!({
                "mode": "content", "matches": 12, "status": "failed",
                "records": [{"kind":"line", "matched":true, "text":"private source content"}],
                "provider_raw": {"access_token":"private credential"}
            })),
            ..Default::default()
        };
        let original = raw.clone();
        assert_eq!(result_title_fragment_for_tool("fs.grep", &raw), "failed");
        assert_eq!(raw, original);
        raw.payload.as_mut().unwrap()["status"] = json!("completed");
        let original = raw.clone();
        assert_eq!(
            result_title_fragment_for_tool("fs.grep", &raw),
            "12 matches"
        );
        assert_eq!(raw, original);
    }
}

#[cfg(test)]
mod headline_contract_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terminal_failure_cannot_be_hidden_by_the_command_or_a_partial_success() {
        let raw = RawOutput {
            payload: Some(json!({"exit_code":0})),
            ..Default::default()
        };
        for command in [
            "echo failed".to_owned(),
            format!("echo failed {}", "界".repeat(200)),
        ] {
            let invocation =
                ToolInvocation::new("shell.exec", json!({"command":command}).try_into().unwrap());
            let title = completed_tool_title_for_state(&invocation, ToolResultState::Failed, &raw);
            assert!(title.ends_with(" · failed"), "{title}");
            assert!(!title.contains("passed"), "{title}");
            assert_eq!(
                completed_tool_title_for_state(&invocation, ToolResultState::Running, &raw),
                initial_tool_title(&invocation),
            );
        }
    }

    #[test]
    fn historical_bash_exit_semantics_can_be_recovered_from_the_invocation() {
        let raw = RawOutput {
            payload: Some(json!({"exit_code":1,"status":"exited","text":"{\"exit_code\":99}"})),
            ..Default::default()
        };
        let call = ToolInvocation::new(
            "bash",
            json!({"command":"diff old new"}).try_into().unwrap(),
        );
        assert!(completed_tool_title(&call, &raw).ends_with(" · differences found"));
        assert!(
            completed_tool_title_for_state(&call, ToolResultState::Failed, &raw)
                .ends_with(" · failed · exit 1")
        );
    }

    #[test]
    fn a_tool_provided_durable_title_is_already_complete() {
        let result = ToolActivityResult {
            title: Some("shell.exec · passed".into()),
            ..Default::default()
        };
        assert_eq!(
            result.durable_title("shell.exec", "description"),
            "shell.exec · passed"
        );
        assert_eq!(
            ToolActivityResult::default().durable_title("shell.exec", "description"),
            "shell.exec · description"
        );
    }
}
