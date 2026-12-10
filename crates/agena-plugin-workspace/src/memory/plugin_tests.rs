use super::*;
use serde_json::json;

fn stored_record(body: String) -> MemoryRecord {
    MemoryRecord {
        sha256: "ab".repeat(32),
        file_name: "paged-record.md".to_string(),
        path: PathBuf::from("/isolated/paged-record.md"),
        frontmatter: agena_storage::MemoryFrontmatter {
            schema_version: 2,
            name: "paged-record".to_string(),
            description: "A persisted memory".to_string(),
            revision: 1,
        },
        body,
        metadata: MemoryMetadata::default(),
    }
}

fn recalled(name: &str, body: String, reason: &'static str, query: &str) -> RecalledMemory {
    let document = MemorySearchDocument::new(
        name.to_string(),
        name.to_string(),
        String::new(),
        if reason == "core_preference" {
            MemoryKind::Preference
        } else {
            MemoryKind::Fact
        },
        body,
        format!("/isolated/{name}.md"),
    );
    RecalledMemory {
        hit: document.evidence(query, 1.0, 800),
        metadata: MemoryMetadata {
            kind: if reason == "core_preference" {
                MemoryKind::Preference
            } else {
                MemoryKind::Fact
            },
            ..Default::default()
        },
        reason: reason.to_owned(),
    }
}

#[test]
fn memory_inputs_require_canonical_kind_and_observed_delete_revision() {
    let create = json!({"name":"note", "content":"durable knowledge", "kind":"fact"});
    let input: MemoryWriteInput = serde_json::from_value(create.clone()).unwrap();
    assert_eq!(input.kind, MemoryKind::Fact);
    assert!(input.expected_sha256.is_none());
    for invalid in [
        json!({"name":"note", "content":"missing kind"}),
        json!({"name":"note", "content":"old kind", "memory_type":"project"}),
        json!({"name":"note", "content":"old field", "kind":"fact", "memory_type":"project"}),
        json!({"name":"note", "content":"old value", "kind":"project"}),
    ] {
        assert!(serde_json::from_value::<MemoryWriteInput>(invalid).is_err());
    }
    assert!(serde_json::from_value::<MemoryDeleteInput>(json!({"name":"note"})).is_err());
    assert!(
        serde_json::from_value::<MemoryDeleteInput>(json!({"name":"note", "expected_sha256":null}))
            .is_err()
    );
    let deleted: MemoryDeleteInput =
        serde_json::from_value(json!({"name":"note", "expected_sha256":"ab".repeat(32)})).unwrap();
    assert_eq!(deleted.expected_sha256, "ab".repeat(32));
}

#[test]
fn omitted_settings_use_bounded_defaults_and_invalid_budgets_are_rejected() {
    let config =
        parse_memory_config(json!({"retrieval":{"enabled":true,"limit":3,"min_query_chars":8}}))
            .unwrap();
    assert_eq!(config.retrieval.max_context_tokens, 2048);
    assert!(config.maintenance.enabled);
    assert_eq!(config.maintenance.min_user_messages, 1);
    assert!(parse_memory_config(json!({"retrieval":{"max_context_tokens":0}})).is_err());
    assert!(parse_memory_config(json!({"maintenance":{"idle_seconds":0}})).is_err());
    assert!(parse_memory_config(json!({"maintenance":{"max_output_tokens":100000}})).is_err());
}

#[test]
fn budgeted_context_keeps_the_matched_late_passage() {
    let body = format!(
        "{}\n数据库决策：使用 PostgreSQL，连接池大小为 16。\n{}",
        "无关背景资料。".repeat(400),
        "后续附录。".repeat(400)
    );
    let item = recalled("database", body, "query_match", "数据库");
    let config = MemoryRetrievalConfig {
        max_context_tokens: 256,
        core_context_tokens: 0,
        ..Default::default()
    };
    let context = render_memory_context(&[item], &config);
    assert!(context.contains("PostgreSQL"), "{context}");
    assert!(estimated_tokens(&context) <= 256);
    assert!(context.len() <= 1024);
    assert!(!context.contains(&"无关背景资料。".repeat(30)));
}

#[test]
fn recall_keeps_a_long_callable_record_id_or_omits_the_whole_record() {
    let id = format!("{}-complete-id", "a".repeat(120));
    assert_eq!(normalize_memory_name(&id).unwrap(), id);
    let item = recalled(&id, "recalled marker".into(), "query_match", "marker");
    let context = render_memory_context(std::slice::from_ref(&item), &Default::default());
    assert!(context.contains(&format!("- {id} [")), "{context}");
    assert!(context.contains("recalled marker"), "{context}");

    let mut tight = String::new();
    assert!(append_memory_section(&mut tight, "Memory", &[&item], 64, 130).is_empty());
    assert!(tight.is_empty(), "{tight}");
}

#[test]
fn more_than_three_concise_core_preferences_fit_and_evidence_keeps_a_budget() {
    let mut items = (0..4)
        .map(|n| {
            recalled(
                &format!("preference-{n}"),
                format!("preference-marker-{n}"),
                "core_preference",
                "",
            )
        })
        .collect::<Vec<_>>();
    items.push(recalled(
        "project",
        "project-evidence-marker".to_string(),
        "query_match",
        "project-evidence-marker",
    ));
    let context = render_memory_context(&items, &MemoryRetrievalConfig::default());
    for n in 0..4 {
        assert!(
            context.contains(&format!("preference-marker-{n}")),
            "{context}"
        );
    }
    assert!(context.contains("project-evidence-marker"));
    assert!(estimated_tokens(&context) <= 2048);
}

#[test]
fn search_returns_bounded_evidence_and_a_read_pointer_instead_of_full_documents() {
    let item = recalled(
        "large-note",
        format!("{}\nsearch-marker\n", "background ".repeat(2000)),
        "query_match",
        "search-marker",
    );
    let output = memory_search_output(&item);
    assert_eq!(output["read"]["name"], "large-note");
    assert!(
        output["excerpt"]["text"]
            .as_str()
            .unwrap()
            .contains("search-marker")
    );
    assert!(output.get("searchable_text").is_none());
    assert!(output.get("body").is_none());
    assert!(output["metadata"].is_object());
    assert!(output.to_string().len() < 6000);
}

#[test]
fn matching_core_memory_uses_query_budget_when_core_budget_is_zero_or_full() {
    let item = recalled(
        "matching-preference",
        "preferred-database PostgreSQL".to_string(),
        "core_preference",
        "preferred-database",
    );
    let config = MemoryRetrievalConfig {
        core_context_tokens: 0,
        ..Default::default()
    };
    let context = render_memory_context(&[item], &config);
    assert!(context.contains("PostgreSQL"), "{context}");
    assert!(context.contains("Relevant historical evidence"));
    assert!(estimated_tokens(&context) <= config.max_context_tokens as usize);

    let mut items = (0..5)
        .map(|n| {
            recalled(
                &format!("pref-{n}"),
                format!("preference-marker-{n}"),
                "core_preference",
                "",
            )
        })
        .collect::<Vec<_>>();
    items.push(recalled(
        "matched-sixth",
        "late-query-evidence".to_string(),
        "core_preference",
        "late-query-evidence",
    ));
    let config = MemoryRetrievalConfig {
        core_context_tokens: 384,
        ..Default::default()
    };
    let context = render_memory_context(&items, &config);
    assert!(context.contains("late-query-evidence"), "{context}");
    assert_eq!(context.matches("matched-sixth [").count(), 1, "{context}");
    assert!(estimated_tokens(&context) <= config.max_context_tokens as usize);
}

#[test]
fn suppressed_sources_stay_hidden_even_in_history_and_direct_reads() {
    let mut record = stored_record("forgotten-evidence".to_string());
    record.metadata.source_suppressed = true;
    record.metadata.status = MemoryStatus::Archived;
    let context = MemoryContext::default();
    assert!(!memory_record_is_visible(&record, Some(1), &context, false));
    assert!(!memory_record_is_visible(&record, Some(1), &context, true));
    assert!(require_model_record_read(&record, Some(1), None).is_err());

    record.metadata.source_suppressed = false;
    assert!(memory_record_is_visible(&record, Some(1), &context, true));
    assert!(require_model_record_read(&record, Some(1), None).is_ok());
    record.metadata.scope = MemoryScope::Session {
        session_id: 2,
        instance_id: "other".to_string(),
    };
    assert!(!memory_record_is_visible(&record, Some(1), &context, true));
    assert!(require_model_record_read(&record, Some(1), None).is_err());
}

#[test]
fn derived_task_projection_must_match_current_host_checkpoint() {
    let mut record = stored_record("current-task".to_string());
    record.metadata.kind = MemoryKind::Task;
    record.metadata.origin = MemoryOrigin::Derived;
    record.metadata.provenance_verified = true;
    record.metadata.scope = MemoryScope::Session {
        session_id: 7,
        instance_id: "database-a".to_string(),
    };
    record.metadata.source = Some(MemorySource {
        session_id: 7,
        instance_id: "database-a".to_string(),
        entry_id: Some(42),
        ..Default::default()
    });
    let mut context = MemoryContext {
        global: false,
        instance_id: Some("database-a".to_string()),
        checkpoint_entry_id: Some(42),
    };
    assert!(memory_record_is_visible(&record, Some(7), &context, false));
    assert!(!memory_record_is_visible(&record, Some(8), &context, false));
    context.checkpoint_entry_id = Some(43);
    assert!(!memory_record_is_visible(&record, Some(7), &context, false));
    assert!(memory_record_is_visible(&record, Some(7), &context, true));
    context.checkpoint_entry_id = None;
    assert!(!memory_record_is_visible(&record, Some(7), &context, false));
    context.checkpoint_entry_id = Some(42);
    context.instance_id = Some("database-b".to_string());
    assert!(!memory_record_is_visible(&record, Some(7), &context, true));
    context.instance_id = Some("database-a".to_string());
    record.metadata.provenance_verified = false;
    assert!(!memory_record_is_visible(&record, Some(7), &context, false));
    record.metadata.origin = MemoryOrigin::Explicit;
    assert!(memory_record_is_visible(&record, Some(7), &context, false));
}

#[test]
fn memory_get_pages_single_line_cjk_without_loss_and_keeps_full_record_revision() {
    let body = "数据库🙂e\u{301}PostgreSQL配置".repeat(3000);
    let record = stored_record(body.clone());
    let total = body.chars().count();
    let mut reconstructed = String::new();
    let mut offset = 0;
    loop {
        let page = memory_record_output(&record, offset, 997);
        assert_eq!(page.body_range.offset, offset);
        assert_eq!(page.body_range.total_chars, total);
        assert_eq!(page.body_range.returned_chars, page.body.chars().count());
        assert!(page.body_range.returned_chars <= 997);
        assert_eq!(page.sha256, record.sha256);
        let text = format_memory_entry(&page);
        assert!(text.len() < 8192);
        reconstructed.push_str(&page.body);
        if let Some(next) = page.body_range.next_offset {
            assert_eq!(next, offset + page.body_range.returned_chars);
            assert!(next > offset);
            assert!(text.contains("Continue with memory.get("));
            offset = next;
        } else {
            break;
        }
    }
    assert_eq!(reconstructed, body);
    let input: MemoryGetInput = serde_json::from_value(json!({"name":"paged-record"})).unwrap();
    assert_eq!(input.offset, 0);
    assert!(input.limit.is_none());
    let default_page = memory_record_output(&record, 0, DEFAULT_MEMORY_GET_CHARS);
    assert_eq!(default_page.body_range.next_offset, Some(8000));
    let capped = memory_record_output(&record, 0, usize::MAX);
    assert_eq!(capped.body_range.returned_chars, 32000);
    let after_end = memory_record_output(&record, usize::MAX, 8000);
    assert_eq!(after_end.body_range.offset, total);
    assert!(after_end.body.is_empty());
    assert!(after_end.body_range.next_offset.is_none());
}

#[test]
fn record_output_uses_canonical_metadata_and_large_write_echo_is_paged() {
    let small = stored_record("完整的小记忆".to_string());
    let output = memory_record_output(&small, 0, DEFAULT_MEMORY_GET_CHARS);
    let payload = serde_json::to_value(&output).unwrap();
    assert_eq!(payload["name"], "paged-record");
    assert_eq!(payload["file_name"], "paged-record.md");
    assert_eq!(payload["body"], small.body);
    assert_eq!(payload["sha256"], small.sha256);
    assert_eq!(payload["metadata"]["kind"], "fact");
    assert!(payload.get("memory_type").is_none());
    assert!(payload["body_range"]["next_offset"].is_null());
    assert!(body_page_note(&output).is_empty());

    let large = stored_record("大型记忆🙂".repeat(10000));
    let output = memory_record_output(&large, 0, DEFAULT_MEMORY_GET_CHARS);
    let payload = serde_json::to_value(&output).unwrap();
    assert_eq!(output.body_range.returned_chars, 8000);
    assert!(output.body_range.next_offset.is_some());
    assert_eq!(payload["sha256"], large.sha256);
    assert!(payload.to_string().len() < 40000);
}

#[test]
fn list_and_record_display_fields_are_bounded_even_with_huge_frontmatter() {
    let mut record = stored_record("body-marker".to_string());
    record.frontmatter.name = format!("{}PRIVATE_NAME_TAIL", "名称\n".repeat(10000));
    record.frontmatter.description = format!("{}PRIVATE_DESCRIPTION_TAIL", "背景\n".repeat(20000));
    let text = format_memory_list(std::slice::from_ref(&record));
    assert_eq!(text.lines().count(), 1);
    assert!(
        text.chars().count() <= MAX_MEMORY_DISPLAY_NAME_CHARS + MAX_MEMORY_DESCRIPTION_CHARS + 32
    );
    assert!(!text.contains("PRIVATE_NAME_TAIL"));
    assert!(!text.contains("PRIVATE_DESCRIPTION_TAIL"));
    let page = memory_record_output(&record, 0, 8000);
    assert!(page.name_truncated && page.description_truncated);
    assert!(format_memory_entry(&page).len() < 4096);
    assert_eq!(page.body, "body-marker");
    let navigation = memory_navigation_output(&record);
    assert!(navigation["name"].as_str().unwrap().chars().count() <= MAX_MEMORY_DISPLAY_NAME_CHARS);
    assert!(
        navigation["description"].as_str().unwrap().chars().count() <= MAX_MEMORY_DESCRIPTION_CHARS
    );
    assert_eq!(navigation["read"]["name"], "paged-record");
}

#[test]
fn recall_lands_before_the_current_request_and_never_rewrites_history() {
    // Two turns of a real conversation. Recall for turn two belongs just before
    // turn two's user message as a cache-safe user message; placing it at index 0
    // or using role="system" would invalidate the provider-cached prefix.
    let messages = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("first request"),
        ChatMessage::assistant("first answer"),
        ChatMessage::user("second request"),
    ];
    let insert_at = recall_insert_index(&messages);
    assert_eq!(insert_at, 3);
    let projected = inject_recalled_memory(
        messages.clone(),
        format_memory_context_message("recalled context\n"),
    )
    .messages
    .unwrap();
    assert_eq!(
        projected[..insert_at]
            .iter()
            .map(|message| (&message.role, &message.content))
            .collect::<Vec<_>>(),
        messages[..insert_at]
            .iter()
            .map(|message| (&message.role, &message.content))
            .collect::<Vec<_>>(),
        "everything before the current request must stay byte-identical"
    );
    assert_eq!(projected[insert_at].role, "user");
    assert_eq!(
        projected[insert_at].content,
        json!("<memory-context>\nrecalled context\n</memory-context>")
    );
    assert_eq!(projected[insert_at + 1].content, json!("second request"));

    // A request with no user message still gets recall after the system runs.
    let system_only = vec![ChatMessage::system("base system")];
    assert_eq!(recall_insert_index(&system_only), 1);
}

#[tokio::test]
async fn frozen_turn_recall_reuses_exact_user_message_across_tool_rounds_and_refreshes_on_new_turn()
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    let plugin = MemoryPlugin::new();
    let compute_calls = AtomicUsize::new(0);

    // Turn 1, round 1: initial user request triggers recall and freezes it.
    let round1_messages = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("check deployment notes and update them"),
    ];
    let round1 = plugin
        .transform_messages_with_frozen_recall(42, round1_messages.clone(), || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "Saved workspace memory\n- deploy: v1\n",
                )))
            }
        })
        .await
        .unwrap()
        .expect("round 1 should inject recalled memory")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 1);
    assert_eq!(round1.len(), 3);
    assert_eq!(round1[1].role, "user");
    assert_eq!(
        round1[1].content,
        json!("<memory-context>\nSaved workspace memory\n- deploy: v1\n</memory-context>")
    );
    assert_eq!(round1[2].content, round1_messages[1].content);

    // Turn 1, round 2: after an assistant tool call + tool result (e.g., memory.write),
    // the latest user message has the same index and content, so recall must stay frozen
    // without re-running search or mutating the prefix.
    let mut round2_messages = round1_messages.clone();
    round2_messages.push(ChatMessage::assistant("calling memory.write"));
    round2_messages.push(ChatMessage {
        role: "tool".into(),
        content: json!({"status": "written", "name": "deploy", "value": "v2"}),
        provider_state: None,
    });
    let round2 = plugin
        .transform_messages_with_frozen_recall(42, round2_messages, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "MUTATED RECALL THAT MUST NOT APPEAR",
                )))
            }
        })
        .await
        .unwrap()
        .expect("round 2 should reuse frozen recalled memory")
        .messages
        .unwrap();
    assert_eq!(
        compute_calls.load(Ordering::SeqCst),
        1,
        "multi-round tool calls on the same turn must not recompute recall"
    );
    assert_eq!(round2.len(), 5);
    assert_eq!(round2[1].role, "user");
    assert_eq!(round2[1].content, round1[1].content);
    assert_eq!(
        round2[..3]
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        round1
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        "prompt prefix through the latest user message must remain byte-identical"
    );

    // Turn 2: a new user message arrives (different index/fingerprint) -> recompute & store new recall.
    let turn2_messages = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("check deployment notes and update them"),
        ChatMessage::assistant("Updated deployment notes to v2."),
        ChatMessage::user("now summarize the deployment notes"),
    ];
    let turn2 = plugin
        .transform_messages_with_frozen_recall(42, turn2_messages, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "Saved workspace memory\n- deploy: v2\n",
                )))
            }
        })
        .await
        .unwrap()
        .expect("turn 2 should inject refreshed recall")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 2);
    assert_eq!(turn2.len(), 6);
    assert_eq!(
        turn2[..round1.len()]
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        round1
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        "turn 1 prefix including its frozen memory-context must stay byte-identical on turn 2"
    );
    assert_eq!(turn2[4].role, "user");
    assert_eq!(
        turn2[4].content,
        json!("<memory-context>\nSaved workspace memory\n- deploy: v2\n</memory-context>")
    );
    assert_eq!(
        turn2[5].content,
        json!("now summarize the deployment notes")
    );

    // Different session with empty recall on round 1 freezes `None` across tool rounds.
    let other_session_round1 = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("start fresh task"),
    ];
    let none_round1 = plugin
        .transform_messages_with_frozen_recall(99, other_session_round1.clone(), || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        })
        .await
        .unwrap();
    assert!(none_round1.is_none());
    assert_eq!(compute_calls.load(Ordering::SeqCst), 3);

    let mut other_session_round2 = other_session_round1;
    other_session_round2.push(ChatMessage::assistant("calling memory.write"));
    other_session_round2.push(ChatMessage {
        role: "tool".into(),
        content: json!({"status": "written"}),
        provider_state: None,
    });
    let none_round2 = plugin
        .transform_messages_with_frozen_recall(99, other_session_round2, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message("should stay frozen as None")))
            }
        })
        .await
        .unwrap();
    assert!(none_round2.is_none());
    assert_eq!(
        compute_calls.load(Ordering::SeqCst),
        3,
        "frozen None recall must not recompute mid-turn"
    );
}

#[tokio::test]
async fn trailing_system_reminder_and_tool_result_user_messages_do_not_invalidate_frozen_recall() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let plugin = MemoryPlugin::new();
    let compute_calls = AtomicUsize::new(0);

    let round1_messages = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("inspect build logs"),
    ];
    let round1 = plugin
        .transform_messages_with_frozen_recall(77, round1_messages.clone(), || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "Saved workspace memory\n- build: cargo-nextest\n",
                )))
            }
        })
        .await
        .unwrap()
        .expect("round 1 should inject recalled memory")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 1);
    assert_eq!(round1.len(), 3);
    assert_eq!(round1[1].role, "user");
    assert_eq!(
        round1[1].content,
        json!("<memory-context>\nSaved workspace memory\n- build: cargo-nextest\n</memory-context>")
    );
    assert_eq!(round1[2].content, json!("inspect build logs"));

    // During a tool loop, Anthropic-style tool_result user arrays and trailing
    // <system-reminder> notices must NOT trigger a new turn or move <memory-context>.
    let mut round2_messages = round1_messages.clone();
    round2_messages.push(ChatMessage::assistant("calling shell.exec"));
    round2_messages.push(ChatMessage {
        role: "user".into(),
        content: json!([
            {"type": "tool_result", "tool_use_id": "call_1", "content": "ok"}
        ]),
        provider_state: None,
    });
    round2_messages.push(ChatMessage::user(
        "  <system-reminder>\nTool loop budget notice.\n</system-reminder>",
    ));
    round2_messages.push(ChatMessage {
        role: "user".into(),
        content: json!([
            {"type": "tool_result", "tool_use_id": "call_2", "content": "done"},
            {"type": "text", "text": "<system-reminder>\nFollow-up notice.\n</system-reminder>"}
        ]),
        provider_state: None,
    });

    assert_eq!(
        latest_user_fingerprint(&round2_messages),
        latest_user_fingerprint(&round1_messages),
        "synthetic notices and tool_result user messages must not change the latest real user fingerprint"
    );
    assert_eq!(
        recall_insert_index(&round2_messages),
        1,
        "recall_insert_index must stay before the real user request"
    );
    assert!(is_real_user_request(&ChatMessage::user("real request")));
    assert!(is_real_user_request(&ChatMessage {
        role: "user".into(),
        content: json!([{"type": "text", "text": "real array request"}]),
        provider_state: None,
    }));
    assert!(!is_real_user_request(&ChatMessage::user(
        "<memory-context>\nstored\n</memory-context>"
    )));
    assert!(!is_real_user_request(&ChatMessage::user(
        "<system-reminder>\nnotice\n</system-reminder>"
    )));
    assert!(!is_real_user_request(&ChatMessage {
        role: "user".into(),
        content: json!([{"type": "tool_result", "tool_use_id": "1", "content": "ok"}]),
        provider_state: None,
    }));

    let round2 = plugin
        .transform_messages_with_frozen_recall(77, round2_messages, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "RECOMPUTED RECALL THAT MUST NOT APPEAR",
                )))
            }
        })
        .await
        .unwrap()
        .expect("round 2 should reuse frozen recalled memory")
        .messages
        .unwrap();
    assert_eq!(
        compute_calls.load(Ordering::SeqCst),
        1,
        "trailing <system-reminder> / tool_result messages must not trigger recall recomputation"
    );
    assert_eq!(round2.len(), 7);
    assert_eq!(
        round2[..round1.len()]
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        round1
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        "recalled <memory-context> must remain before the real user request"
    );
}

#[tokio::test]
async fn cross_turn_frozen_recall_replays_turn1_prefix_byte_identically_on_turn2() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let plugin = MemoryPlugin::new();
    let compute_calls = AtomicUsize::new(0);

    // Turn 1: [Sys, User1] -> [Sys, Mem1, User1]
    let turn1_raw = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("first question about cache"),
    ];
    let turn1 = plugin
        .transform_messages_with_frozen_recall(88, turn1_raw, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "Turn 1 recalled fact: alpha\n",
                )))
            }
        })
        .await
        .unwrap()
        .expect("turn 1 should inject Mem1")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 1);
    assert_eq!(turn1.len(), 3);

    // Turn 2: [Sys, User1, Asst1, User2] -> [Sys, Mem1, User1, Asst1, Mem2, User2]
    let turn2_raw = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("first question about cache"),
        ChatMessage::assistant("first answer"),
        ChatMessage::user("second question about eviction"),
    ];
    let turn2 = plugin
        .transform_messages_with_frozen_recall(88, turn2_raw, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message(
                    "Turn 2 recalled fact: beta\n",
                )))
            }
        })
        .await
        .unwrap()
        .expect("turn 2 should replay Mem1 and inject Mem2")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 2);
    assert_eq!(turn2.len(), 6);
    assert_eq!(
        turn2[..turn1.len()]
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        turn1
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        "turn2[..turn1_len] must be byte-identical to turn1 for 100% prefix cache hit"
    );
    assert_eq!(
        turn2[4].content,
        json!("<memory-context>\nTurn 2 recalled fact: beta\n</memory-context>")
    );
    assert_eq!(turn2[5].content, json!("second question about eviction"));

    // Turn 3 with empty recall (None) still replays Mem1 and Mem2 so the prefix stays intact.
    let turn3_raw = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("first question about cache"),
        ChatMessage::assistant("first answer"),
        ChatMessage::user("second question about eviction"),
        ChatMessage::assistant("second answer"),
        ChatMessage::user("third question with no memory match"),
    ];
    let turn3 = plugin
        .transform_messages_with_frozen_recall(88, turn3_raw, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        })
        .await
        .unwrap()
        .expect("turn 3 should still replay earlier frozen recalls")
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 3);
    assert_eq!(turn3.len(), 8);
    assert_eq!(
        turn3[..turn2.len()]
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        turn2
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        "turn3[..turn2_len] must remain byte-identical to turn2 even when turn 3 has None recall"
    );
    assert_eq!(
        turn3[7].content,
        json!("third question with no memory match")
    );

    // If the incoming messages already contain the exact preceding <memory-context>,
    // do not duplicate it.
    let already_projected = plugin
        .transform_messages_with_frozen_recall(88, turn1.clone(), || async {
            panic!("already-frozen turn 1 must not recompute")
        })
        .await
        .unwrap();
    assert!(
        already_projected.is_none(),
        "existing identical <memory-context> must not be duplicated"
    );
}

fn call_memory_worker(
    directory: &std::path::Path,
    operation: MemoryWorkerOperation,
) -> SdkResult<serde_json::Value> {
    use agena_runtime_tools::authorization::ExecutionPrincipal;
    use agena_runtime_tools::permission::{PermissionPolicy, ToolPermissionPolicy};
    let mut input = serde_json::to_value(MemoryWorkerRequest {
        directory: directory.to_path_buf(),
        operation,
    })
    .unwrap();
    input["_agena_permission_snapshot"] = serde_json::to_value(
        ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .sandbox_permission_snapshot(directory),
    )
    .unwrap();
    execute_worker("memory.store", input)
}

fn worker_memory_write(directory: &std::path::Path, name: &str, content: &str) -> ToolInvokeOutput {
    serde_json::from_value(
        call_memory_worker(
            directory,
            MemoryWorkerOperation::Write {
                name: name.into(),
                content: content.into(),
                description: "Worker record".into(),
                kind: MemoryKind::Fact,
                expected: None,
                options: MemoryWriteOptions::default(),
                session_id: Some(7),
                instance_id: Some("worker-instance".into()),
            },
        )
        .unwrap(),
    )
    .unwrap()
}

fn memory_worker_snapshot(root: &std::path::Path, rule: &str) -> serde_json::Value {
    use agena_runtime_tools::authorization::{ExecutionPrincipal, PermissionConfig};
    use agena_runtime_tools::permission::{PermissionPolicy, ToolPermissionPolicy};
    let config: PermissionConfig = serde_json::from_value(json!({
        "path": {"workspace": "readwrite", "external": "deny", "rules": {
            "<workspace>/memory/protected.md": rule
        }}
    }))
    .unwrap();
    serde_json::to_value(
        ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .try_apply_permission_config(&config)
        .unwrap()
        .sandbox_permission_snapshot(root),
    )
    .unwrap()
}

#[test]
fn memory_worker_roundtrip_preserves_revisions_and_atomic_delete() {
    let directory = tempfile::tempdir().unwrap();
    let store = MemoryStore::at(directory.path().join("chosen-memory"));
    let output = worker_memory_write(store.dir(), "decision", "Original decision");
    let sha = output.payload.as_ref().unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let stale = call_memory_worker(
        store.dir(),
        MemoryWorkerOperation::Write {
            name: "decision".into(),
            content: "Wrong replacement".into(),
            description: String::new(),
            kind: MemoryKind::Fact,
            expected: Some("00".repeat(32)),
            options: MemoryWriteOptions::default(),
            session_id: Some(7),
            instance_id: Some("worker-instance".into()),
        },
    );
    assert!(stale.is_err());
    assert_eq!(store.get("decision").unwrap().body, "Original decision\n");
    let response: ToolInvokeOutput = serde_json::from_value(
        call_memory_worker(
            store.dir(),
            MemoryWorkerOperation::Get {
                name: "decision".into(),
                session_id: Some(7),
                instance_id: Some("worker-instance".into()),
                offset: 0,
                limit: 8000,
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(response.payload.as_ref().unwrap()["sha256"], sha);
    call_memory_worker(
        store.dir(),
        MemoryWorkerOperation::Delete {
            name: "decision".into(),
            expected: sha,
            session_id: Some(7),
            instance_id: Some("worker-instance".into()),
        },
    )
    .unwrap();
    assert!(matches!(
        store.get("decision"),
        Err(MemoryError::NotFound(_))
    ));
}

#[test]
fn memory_worker_list_and_search_respect_denied_record_filter() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let store = MemoryStore::at(root.join("memory"));
    worker_memory_write(store.dir(), "visible", "worker_search_token visible");
    worker_memory_write(
        store.dir(),
        "protected",
        "worker_search_token PRIVATE_MARKER",
    );
    let mut list = serde_json::to_value(MemoryWorkerRequest {
        directory: store.dir().to_path_buf(),
        operation: MemoryWorkerOperation::List {
            limit: 200,
            offset: 0,
            include_history: false,
            session_id: Some(7),
            context: MemoryContext::default(),
        },
    })
    .unwrap();
    list["_agena_permission_snapshot"] = memory_worker_snapshot(&root, "deny");
    let output: ToolInvokeOutput =
        serde_json::from_value(execute_worker("memory.store", list).unwrap()).unwrap();
    let memories = output.payload.as_ref().unwrap()["memories"]
        .as_array()
        .unwrap();
    assert_eq!(memories.len(), 1);
    assert_eq!(memories[0]["name"], "visible");
    let mut search = serde_json::to_value(MemoryWorkerRequest {
        directory: store.dir().to_path_buf(),
        operation: MemoryWorkerOperation::Search {
            query: "worker_search_token".into(),
            limit: 20,
            interactive: true,
            include_history: false,
            session_id: Some(7),
            context: MemoryContext::default(),
        },
    })
    .unwrap();
    search["_agena_permission_snapshot"] = memory_worker_snapshot(&root, "deny");
    let result = execute_worker("memory.store", search).unwrap();
    assert_eq!(result["indexed_records"], 1);
    assert!(!result.to_string().contains("PRIVATE_MARKER"));
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn memory_worker_recovery_keeps_denied_target_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let store = MemoryStore::at(root.join("memory"));
    std::fs::create_dir_all(store.dir()).unwrap();
    let target = store.dir().join("protected.md");
    let journal = store.dir().join(".memory-transaction.json");
    std::fs::write(&target, "interrupted publication").unwrap();
    std::fs::write(
        &journal,
        json!({"schema_version": 1, "entries": [
            {"name": "protected.md", "previous": "last committed revision"}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut request = serde_json::to_value(MemoryWorkerRequest {
        directory: store.dir().to_path_buf(),
        operation: MemoryWorkerOperation::Recover,
    })
    .unwrap();
    request["_agena_permission_snapshot"] = memory_worker_snapshot(&root, "readonly");
    let error = execute_worker("memory.store", request).unwrap_err();
    assert_eq!(
        error.kind,
        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "interrupted publication"
    );
    assert!(journal.exists());
}

#[test]
fn memory_worker_rejects_missing_permission_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let input = serde_json::to_value(MemoryWorkerRequest {
        directory: directory.path().join("memory"),
        operation: MemoryWorkerOperation::Recover,
    })
    .unwrap();
    let error = execute_worker("memory.store", input).unwrap_err();
    assert_eq!(
        error.kind,
        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
    );
    assert!(error.to_string().contains("host permission snapshot"));
    assert!(!directory.path().join("memory").exists());
}

#[test]
fn empty_query_returns_only_core_memories_without_an_index() {
    let directory = tempfile::tempdir().unwrap();
    let store = MemoryStore::at(directory.path().join("memory"));
    for (name, kind) in [
        ("preference", MemoryKind::Preference),
        ("fact", MemoryKind::Fact),
    ] {
        call_memory_worker(
            store.dir(),
            MemoryWorkerOperation::Write {
                name: name.into(),
                content: format!("{name} body"),
                description: String::new(),
                kind,
                expected: None,
                options: MemoryWriteOptions::default(),
                session_id: Some(7),
                instance_id: Some("worker-instance".into()),
            },
        )
        .unwrap();
    }
    let value = execute_memory_request(
        MemoryWorkerRequest {
            directory: store.dir().into(),
            operation: MemoryWorkerOperation::Search {
                query: " \n".into(),
                limit: 3,
                interactive: false,
                include_history: false,
                session_id: Some(7),
                context: MemoryContext::default(),
            },
        },
        &|_| true,
        &|_| false,
        None,
    )
    .unwrap();
    assert_eq!(value["indexed_records"], 0);
    assert_eq!(value["items"].as_array().unwrap().len(), 1);
    assert_eq!(value["items"][0]["reason"], "core_preference");
    assert_eq!(value["items"][0]["hit"]["document"]["id"], "preference");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn search_worker_transfers_only_bounded_anchored_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let store = MemoryStore::at(directory.path().join("memory"));
    let body = format!(
        "{}\nThe exact late needle appears here.\n{}",
        "private_body_outside_excerpt ".repeat(1000),
        "unrelated suffix ".repeat(1000)
    );
    worker_memory_write(store.dir(), "evidence", &body);
    let result = call_memory_worker(
        store.dir(),
        MemoryWorkerOperation::Search {
            query: "needle".into(),
            limit: 1,
            interactive: false,
            include_history: false,
            session_id: Some(7),
            context: MemoryContext::default(),
        },
    )
    .unwrap();
    let hit = &result["items"][0]["hit"];
    assert!(hit["document"].get("body").is_none());
    let excerpt = hit["excerpt"]["text"].as_str().unwrap();
    assert!(excerpt.len() <= 4 * 800);
    assert!(!result.to_string().contains("private_body_outside_excerpt"));
    let start = hit["anchor"]["start"].as_u64().unwrap() as usize;
    let end = hit["anchor"]["end"].as_u64().unwrap() as usize;
    assert_eq!(&excerpt[start..end], "needle");
}


#[tokio::test]
async fn compaction_prefix_change_prevents_stale_memory_collision_for_identical_user_text() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let plugin = MemoryPlugin::new();
    let compute_calls = AtomicUsize::new(0);

    let pre_compaction = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("continue"),
    ];
    let first = plugin
        .transform_messages_with_frozen_recall(99, pre_compaction, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message("old-window memory
")))
            }
        })
        .await
        .unwrap()
        .unwrap()
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        first[1].content,
        json!("<memory-context>
old-window memory
</memory-context>")
    );

    // After compaction, a compaction summary precedes the same short user text "continue".
    // The fingerprint must differ so fresh recall runs instead of replaying stale memory.
    let post_compaction = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("<system-reminder>
Compaction summary of earlier window.
</system-reminder>"),
        ChatMessage::user("continue"),
    ];
    let second = plugin
        .transform_messages_with_frozen_recall(99, post_compaction, || {
            let calls = &compute_calls;
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(format_memory_context_message("new-window memory
")))
            }
        })
        .await
        .unwrap()
        .unwrap()
        .messages
        .unwrap();
    assert_eq!(compute_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        second[2].content,
        json!("<memory-context>
new-window memory
</memory-context>")
    );
}
