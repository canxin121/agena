use std::{path::PathBuf, sync::Arc};

use agena_domain::{ComposerDocument, ComposerNode, ExternalAgent};
use agena_storage::kernel::*;
use agena_storage_sqlite::open_acp_kernel;
use serde_json::json;

fn user_doc(text: &str) -> ComposerDocument {
    ComposerDocument(vec![ComposerNode::Text { text: text.into() }])
}

#[tokio::test]
async fn imported_native_session_over_8_mib_supports_anchor_and_consecutive_resumes() {
    let runtime = open_acp_kernel().await.unwrap();
    let workspace = runtime
        .workspaces
        .ensure_id("/external-agent-continuity")
        .await
        .unwrap();

    // 40 historical tool calls * ~256 KiB output > 10 MiB, strictly exceeding
    // the 8 MiB native LLM provider input-window budget.
    let big_output = "x".repeat(256 * 1024);
    let tools: Vec<ExternalAgentHistoryPart> = (0..40)
        .map(|i| ExternalAgentHistoryPart::Tool {
            start: ToolStart {
                call_id: format!("call-{i}"),
                name: "read_file".into(),
                input: json!({ "path": format!("src/file_{i}.rs") }),
            },
            result: ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "content": big_output }),
            },
            blobs: Vec::new(),
        })
        .collect();

    let turns = vec![ExternalAgentHistoryTurn {
        user: user_doc("Native agy session prompt"),
        cursor: None,
        blobs: Vec::new(),
        prelude: Vec::new(),
        response: tools,
    }];

    let cwd = PathBuf::from("/external-agent-continuity");
    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "Large native agy session".into(),
                link: ExternalAgentLink {
                    native_id: "native-large-1".into(),
                    cwd: cwd.clone(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(turns),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 after import: must NOT fail with "provider input facts exceed 8 MiB".
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Follow-up 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .expect("external agent round must succeed even when imported history exceeds 8 MiB")
        .value;
    let continuity1 = opened1
        .continuity
        .as_ref()
        .expect("continuity must be populated for external agent rounds");
    assert!(continuity1.has_prior_turns);
    assert!(!continuity1.can_resume_previous);
    assert_eq!(
        continuity1.resume_anchor,
        opened1.link.as_ref().and_then(|l| l.resume_at.clone()),
        "Turn 1 anchor must match imported native history tail"
    );
    let facts1 = opened1.round.prompt().await.unwrap();
    assert_eq!(
        facts1.entries.len(),
        1,
        "external agent round should capture only the active turn input"
    );
    assert_eq!(facts1.entries[0].entry.id, exec1.message_id);

    let link1 = ExternalAgentLink {
        native_id: "native-large-1".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    let pending1 = ExternalAgentPendingTurn {
        message: exec1.message_id,
        round: opened1.round.id(),
        input: continuity1.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened1
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending1)
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    let resume1 = ExternalAgentResume {
        session,
        cwd: cwd.clone(),
        round: opened1.round.id(),
        native_id: link1.native_id.clone(),
        incarnation: link1.incarnation,
        input: continuity1.resume_signature_structured,
        message: exec1.message_id,
    };
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(RequestId::new(), resume1)
        .await
        .unwrap();

    // Turn 2: must verify the Turn 1 SHA-256 continuity signature and allow resume.
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Follow-up 2"))
        .await
        .unwrap()
        .value;
    let attempt2 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec2.id)
        .await
        .unwrap()
        .value;
    let opened2 = attempt2
        .begin_external_agent_round(RequestId::new())
        .await
        .expect("second external agent turn over >8 MiB history must succeed")
        .value;
    let continuity2 = opened2.continuity.as_ref().unwrap();
    assert!(continuity2.has_prior_turns);
    assert!(
        continuity2.can_resume_previous,
        "Turn 2 must resume Turn 1 when no intervening history changed"
    );
    opened2
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    let resume2 = ExternalAgentResume {
        session,
        cwd: cwd.clone(),
        round: opened2.round.id(),
        native_id: link1.native_id.clone(),
        incarnation: link1.incarnation,
        input: continuity2.resume_signature_structured,
        message: exec2.message_id,
    };
    attempt2
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt2
        .finish_external_agent(RequestId::new(), resume2)
        .await
        .unwrap();

    // Mutate history by withdrawing Turn 2's message, then send Turn 3:
    // continuity signature must reject resuming the diverged native session.
    runtime
        .ports
        .sessions
        .withdraw(RequestId::new(), session, exec2.message_id)
        .await
        .unwrap();
    let exec3 = runtime
        .ports
        .sessions
        .send(
            RequestId::new(),
            session,
            user_doc("Follow-up 3 after withdraw"),
        )
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity3 = opened3.continuity.as_ref().unwrap();
    assert!(
        !continuity3.can_resume_previous,
        "withdrawing a prior turn must invalidate native resume continuity"
    );
    opened3
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_uncommitted_turn_clears_transient_state_but_preserves_session_options() {
    use agena_domain::{
        ExternalAgentCommand, ExternalAgentOption, ExternalAgentOptionKind,
        ExternalAgentOptionType, ExternalAgentOptionValue, ExternalAgentSessionMetadata,
    };

    let runtime = open_acp_kernel().await.unwrap();
    let workspace = runtime
        .workspaces
        .ensure_id("/external-agent-failure-options")
        .await
        .unwrap();
    let cwd = PathBuf::from("/external-agent-failure-options");
    let option = ExternalAgentOption {
        id: "model".into(),
        kind: ExternalAgentOptionKind::Model,
        name: "Model".into(),
        description: None,
        category: Some("model".into()),
        value_type: ExternalAgentOptionType::Select,
        legacy_mode: false,
        legacy_model: false,
        current_value: "gemini-4-neon".into(),
        choices: vec![ExternalAgentOptionValue {
            value: "gemini-4-neon".into(),
            name: "Gemini 4 Neon".into(),
            description: None,
            group: None,
        }],
    };
    let command = ExternalAgentCommand {
        name: "compact".into(),
        description: "Compact".into(),
        argument_hint: None,
        skill: false,
        skill_inline: false,
        skill_path: None,
    };
    let mut initial_state = ExternalAgentState {
        antigravity_legacy_history: true,
        options: vec![option.clone()],
        commands: vec![command.clone()],
        metadata: ExternalAgentSessionMetadata {
            title: Some("Preserved Title".into()),
            updated_at: None,
        },
        context: Some(ExternalAgentContextUsage {
            used_tokens: 100,
            window_tokens: 4000,
        }),
        ..Default::default()
    };
    initial_state.plans.insert(
        "p1".into(),
        ExternalAgentPlan::Markdown {
            content: "Uncommitted plan".into(),
        },
    );

    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "Preserved Title".into(),
                link: ExternalAgentLink {
                    native_id: "native-fail-1".into(),
                    cwd,
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(Vec::<ExternalAgentHistoryTurn>::new()),
                state: initial_state,
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let exec = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Failing first turn"))
        .await
        .unwrap()
        .value;
    let attempt = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec.id)
        .await
        .unwrap()
        .value;
    attempt
        .finish(RequestId::new(), ExecutionPhase::Failed)
        .await
        .unwrap();

    let config = runtime.ports.reader.configuration(session).await.unwrap();
    let state = &config.external_agent_state;
    assert!(state.antigravity_legacy_history);
    assert_eq!(state.options, vec![option]);
    assert_eq!(state.commands, vec![command]);
    assert_eq!(state.metadata.title.as_deref(), Some("Preserved Title"));
    assert!(state.plans.is_empty());
    assert!(state.context.is_none());
    assert!(state.details.is_empty());
    assert!(state.cursor_tail.is_none());
}

#[tokio::test]
async fn mirrored_external_subagent_allows_terminal_refinement_while_native_stays_immutable() {
    let runtime = open_acp_kernel().await.unwrap();
    let workspace = runtime
        .workspaces
        .ensure_id("/workspace/subagent-terminal")
        .await
        .unwrap();

    let parent = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Antigravity Root".into(),
            SessionConfiguration {
                external_agent: Some(ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let base_agent = SessionAgentConfiguration {
        name: "child_one".into(),
        assignment: agena_domain::AgentAssignment::default(),
        limits: Default::default(),
        status: agena_domain::AgentStatus::Completed,
        started_at_ms: Some(1_000),
        finished_at_ms: Some(2_000),
        origin_message_id: None,
        failure: None,
    };

    // Mirrored external-agent subagent: terminal outcome refinement is permitted.
    let mirrored_child = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Mirrored Child".into(),
            SessionConfiguration {
                parent_session_id: Some(parent),
                relation_kind: agena_domain::SessionRelationKind::Subagent,
                external_agent: Some(ExternalAgent::Antigravity),
                agent: Some(base_agent.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let mut cancelled_agent = base_agent.clone();
    cancelled_agent.status = agena_domain::AgentStatus::Cancelled;
    runtime
        .ports
        .sessions
        .configure(
            RequestId::new(),
            mirrored_child,
            SessionConfigurationChange {
                agent: Some(Some(cancelled_agent.clone())),
                ..Default::default()
            },
        )
        .await
        .expect("mirrored external subagent should allow Completed -> Cancelled refinement");

    let mut failed_agent = cancelled_agent.clone();
    failed_agent.status = agena_domain::AgentStatus::Failed;
    failed_agent.failure = Some(agena_failure::Failure::new(
        agena_failure::FailureCode::new("external_agent.subagent_failed"),
        agena_failure::FailureCategory::DependencyUnavailable,
        agena_failure::FailureResponsibility::Dependency,
        agena_failure::RetryDirective::Never,
        agena_failure::RecoveryDirective::None,
        agena_failure::FailureImpact::OperationFailed,
        agena_failure::UserPresentation::validated_with_context(
            "external_agent.subagent_failed",
            "subagent failed on disk",
        ),
    ));
    runtime
        .ports
        .sessions
        .configure(
            RequestId::new(),
            mirrored_child,
            SessionConfigurationChange {
                agent: Some(Some(failed_agent.clone())),
                ..Default::default()
            },
        )
        .await
        .expect("mirrored external subagent should allow terminal failure refinement");

    let stored = runtime
        .ports
        .reader
        .configuration(mirrored_child)
        .await
        .unwrap();
    assert_eq!(
        stored.agent.as_ref().map(|a| a.status),
        Some(agena_domain::AgentStatus::Failed)
    );

    // Agent identity remains strictly immutable even for mirrored external subagents.
    let mut renamed = failed_agent.clone();
    renamed.name = "renamed_child".into();
    let rename_err = runtime
        .ports
        .sessions
        .configure(
            RequestId::new(),
            mirrored_child,
            SessionConfigurationChange {
                agent: Some(Some(renamed)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(rename_err, KernelError::Conflict(_)));

    // Native Agena subagent (external_agent = None) keeps strict terminal immutability.
    let mut native_base = base_agent;
    native_base.name = "child_two".into();
    let mut native_cancelled = native_base.clone();
    native_cancelled.status = agena_domain::AgentStatus::Cancelled;
    let native_child = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Native Child".into(),
            SessionConfiguration {
                parent_session_id: Some(parent),
                relation_kind: agena_domain::SessionRelationKind::Subagent,
                external_agent: None,
                agent: Some(native_base),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let native_err = runtime
        .ports
        .sessions
        .configure(
            RequestId::new(),
            native_child,
            SessionConfigurationChange {
                agent: Some(Some(native_cancelled)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(native_err, KernelError::Conflict(_)));
}

#[tokio::test]
async fn queued_followup_during_running_turn_preserves_continuity_for_queued_and_next_turns() {
    let runtime = open_acp_kernel().await.unwrap();
    let workspace = runtime
        .workspaces
        .ensure_id("/external-agent-queued-followup")
        .await
        .unwrap();
    let cwd = PathBuf::from("/external-agent-queued-followup");
    let session = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Queued follow-up continuity".into(),
            SessionConfiguration {
                external_agent: Some(ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 starts and binds the native conversation.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity1 = opened1.continuity.as_ref().unwrap();
    let link = ExternalAgentLink {
        native_id: "native-queued-1".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    let pending1 = ExternalAgentPendingTurn {
        message: exec1.message_id,
        round: opened1.round.id(),
        input: continuity1.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened1
        .round
        .bind_external_agent_link(RequestId::new(), link.clone(), pending1)
        .await
        .unwrap();
    let tool1_before = opened1
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-before-queue".into(),
                name: "read_file".into(),
                input: json!({ "path": "a.rs" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool1_before
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();

    // While Turn 1 is still running, the operator queues Turn 2. Its user entry
    // is physically appended before Turn 1's trailing entries.
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 2 queued"))
        .await
        .unwrap()
        .value;

    // Turn 1 emits trailing output after Turn 2 was queued, then finishes.
    let tool1_after = opened1
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-after-queue".into(),
                name: "read_file".into(),
                input: json!({ "path": "b.rs" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool1_after
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened1.round.id(),
                native_id: link.native_id.clone(),
                incarnation: link.incarnation,
                input: continuity1.resume_signature_structured,
                message: exec1.message_id,
            },
        )
        .await
        .unwrap();

    // Turn 2 runs after Turn 1 finishes: must still resume the native session.
    let attempt2 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec2.id)
        .await
        .unwrap()
        .value;
    let opened2 = attempt2
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity2 = opened2.continuity.as_ref().unwrap();
    assert!(
        continuity2.can_resume_previous,
        "queued follow-up sent while prior turn was streaming must resume prior native session"
    );
    let tool2 = opened2
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-turn-2".into(),
                name: "read_file".into(),
                input: json!({ "path": "c.rs" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool2
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();
    opened2
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt2
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt2
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened2.round.id(),
                native_id: link.native_id.clone(),
                incarnation: link.incarnation,
                input: continuity2.resume_signature_structured,
                message: exec2.message_id,
            },
        )
        .await
        .unwrap();

    // Turn 3 sent normally after Turn 2: must also resume Turn 2 without a
    // cascading context reset from Turn 2's earlier interleaved physical order.
    let exec3 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 3 normal"))
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity3 = opened3.continuity.as_ref().unwrap();
    assert!(
        continuity3.can_resume_previous,
        "turn after a queued follow-up must also preserve native resume continuity"
    );
    opened3
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn withdrawing_cancelled_turn_before_reply_preserves_native_link_and_resume_continuity() {
    let runtime = open_acp_kernel().await.unwrap();
    let workspace = runtime
        .workspaces
        .ensure_id("/external-agent-cancel-withdraw")
        .await
        .unwrap();
    let cwd = PathBuf::from("/external-agent-cancel-withdraw");
    let session = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Cancel withdraw continuity".into(),
            SessionConfiguration {
                external_agent: Some(ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 succeeds and establishes the native conversation link.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity1 = opened1.continuity.as_ref().unwrap();
    let link1 = ExternalAgentLink {
        native_id: "native-agy-conv-1".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    let pending1 = ExternalAgentPendingTurn {
        round: opened1.round.id(),
        message: exec1.message_id,
        input: continuity1.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened1
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending1)
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened1.round.id(),
                native_id: link1.native_id.clone(),
                incarnation: link1.incarnation,
                input: continuity1.resume_signature_structured,
                message: exec1.message_id,
            },
        )
        .await
        .unwrap();

    // Case A: Turn 2 is cancelled BEFORE bind_external_agent_link and withdrawn
    // back to the composer input. Turn 3 must still resume Turn 1 cleanly.
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 2 cancelled early"))
        .await
        .unwrap()
        .value;
    runtime
        .ports
        .sessions
        .cancel_owned(RequestId::new(), session, exec2.id)
        .await
        .unwrap();
    runtime
        .ports
        .sessions
        .withdraw(RequestId::new(), session, exec2.message_id)
        .await
        .unwrap();

    let exec3 = runtime
        .ports
        .sessions
        .send(
            RequestId::new(),
            session,
            user_doc("Turn 3 resent after early cancel"),
        )
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity3 = opened3.continuity.as_ref().unwrap();
    assert!(
        continuity3.can_resume_previous,
        "withdrawing an early-cancelled turn must keep external_agent_resume valid"
    );
    assert_eq!(
        opened3.link.as_ref().map(|link| link.native_id.as_str()),
        Some("native-agy-conv-1")
    );

    // Case B: Turn 3 binds the native link (which clears external_agent_resume
    // and records external_agent_pending_turn), then is cancelled BEFORE any
    // assistant response is committed and withdrawn back to the composer input.
    let pending3 = ExternalAgentPendingTurn {
        round: opened3.round.id(),
        message: exec3.message_id,
        input: continuity3.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened3
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending3)
        .await
        .unwrap();
    runtime
        .ports
        .sessions
        .cancel_owned(RequestId::new(), session, exec3.id)
        .await
        .unwrap();
    runtime
        .ports
        .sessions
        .withdraw(RequestId::new(), session, exec3.message_id)
        .await
        .unwrap();

    // Turn 4 (re-sent from the composer) must still see the preserved native
    // link anchored at Turn 1's tail and be able to re-bind the same native ID.
    let exec4 = runtime
        .ports
        .sessions
        .send(
            RequestId::new(),
            session,
            user_doc("Turn 4 resent after bound cancel"),
        )
        .await
        .unwrap()
        .value;
    let attempt4 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec4.id)
        .await
        .unwrap()
        .value;
    let opened4 = attempt4
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity4 = opened4.continuity.as_ref().unwrap();
    assert!(
        opened4.pending.is_none(),
        "withdrawn pending turn must be cleared"
    );
    let link4 = opened4
        .link
        .as_ref()
        .expect("native link must survive withdrawing a cancelled bound turn");
    assert_eq!(link4.native_id, "native-agy-conv-1");
    assert_eq!(link4.incarnation, link1.incarnation);
    assert_eq!(
        link4.resume_at, continuity4.resume_anchor,
        "preserved link anchor must match the next turn's resume_anchor"
    );
    let pending4 = ExternalAgentPendingTurn {
        round: opened4.round.id(),
        message: exec4.message_id,
        input: continuity4.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened4
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending4)
        .await
        .expect("resuming and re-binding the preserved native link must succeed");
    opened4
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}


#[tokio::test]
async fn background_wakeup_preserves_round_inputs_and_next_turn_resume_continuity() {
    let runtime = open_acp_kernel().await.unwrap();
    let cwd = PathBuf::from("/tmp/external-agent-wakeup-ws");
    let workspace = runtime
        .workspaces
        .ensure_id("/tmp/external-agent-wakeup-ws")
        .await
        .unwrap();
    let session = runtime
        .ports
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Wakeup continuity test".into(),
            SessionConfiguration {
                external_agent: Some(ExternalAgent::Antigravity),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1: establish prior history before Turn 2.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity1 = opened1.continuity.as_ref().unwrap();
    let link1 = ExternalAgentLink {
        native_id: "native-agy-wakeup-1".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    let pending1 = ExternalAgentPendingTurn {
        message: exec1.message_id,
        round: opened1.round.id(),
        input: continuity1.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened1
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending1)
        .await
        .unwrap();
    let tool1 = opened1
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-turn-1".into(),
                name: "read_file".into(),
                input: json!({ "path": "a.rs" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool1
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    let resume1 = ExternalAgentResume {
        session,
        cwd: cwd.clone(),
        round: opened1.round.id(),
        native_id: link1.native_id.clone(),
        incarnation: link1.incarnation,
        input: continuity1.resume_signature_structured,
        message: exec1.message_id,
    };
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(RequestId::new(), resume1)
        .await
        .unwrap();

    // Turn 2 (gen 1): spawns a background task and finishes.
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 2 start bg"))
        .await
        .unwrap()
        .value;
    let attempt2 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec2.id)
        .await
        .unwrap()
        .value;
    let opened2 = attempt2
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity2 = opened2.continuity.as_ref().unwrap();
    assert!(continuity2.can_resume_previous);
    let turn2_prefix_sig = continuity2.resume_signature_structured;
    let pending2 = ExternalAgentPendingTurn {
        message: exec2.message_id,
        round: opened2.round.id(),
        input: continuity2.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened2
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), pending2)
        .await
        .unwrap();
    let tool2 = opened2
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-turn-2".into(),
                name: "shell_exec".into(),
                input: json!({ "cmd": "sleep 1" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool2
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "started": true }),
            },
        )
        .await
        .unwrap();
    opened2
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    let resume2 = ExternalAgentResume {
        session,
        cwd: cwd.clone(),
        round: opened2.round.id(),
        native_id: link1.native_id.clone(),
        incarnation: link1.incarnation,
        input: turn2_prefix_sig,
        message: exec2.message_id,
    };
    attempt2
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt2
        .finish_external_agent(RequestId::new(), resume2)
        .await
        .unwrap();

    // Background job finishes and delivers a notice targeting exec2, waking it up.
    let delivered = runtime
        .ports
        .executor
        .deliver(
            RequestId::new(),
            session,
            "shell:sh-42:completed".into(),
            json!({"kind": "system_notification", "operation_kind": "shell"}),
        )
        .await
        .unwrap()
        .value;
    let wakeup_exec = runtime
        .ports
        .executor
        .resume_delivery(
            RequestId::new(),
            session,
            delivered.id,
            exec2.message_id,
            "system notification".into(),
        )
        .await
        .unwrap()
        .value;
    let wakeup_attempt = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, wakeup_exec.id)
        .await
        .unwrap()
        .value;
    let opened_wakeup = wakeup_attempt
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let wakeup_continuity = opened_wakeup.continuity.as_ref().unwrap();
    assert_eq!(
        wakeup_continuity.resume_signature_structured, turn2_prefix_sig,
        "wakeup continuity signature must be snapshotted at message entry, excluding prior round outputs"
    );
    let wakeup_prompt = runtime
        .ports
        .reader
        .prompt(session, opened_wakeup.round.id())
        .await
        .unwrap();
    assert!(
        wakeup_prompt.entries.len() >= 3,
        "wakeup round_inputs must include message, prior round output, and delivery notice (got {})",
        wakeup_prompt.entries.len()
    );
    let wakeup_pending = ExternalAgentPendingTurn {
        message: exec2.message_id,
        round: opened_wakeup.round.id(),
        input: wakeup_continuity.pending_signature,
        delivery: ExternalAgentPromptDelivery::Unsent,
    };
    opened_wakeup
        .round
        .bind_external_agent_link(RequestId::new(), link1.clone(), wakeup_pending)
        .await
        .unwrap();
    let tool_wakeup = opened_wakeup
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-turn-2-wakeup".into(),
                name: "read_file".into(),
                input: json!({ "path": "result.txt" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool_wakeup
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "done": true }),
            },
        )
        .await
        .unwrap();
    opened_wakeup
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    let resume_wakeup = ExternalAgentResume {
        session,
        cwd: cwd.clone(),
        round: opened_wakeup.round.id(),
        native_id: link1.native_id.clone(),
        incarnation: link1.incarnation,
        input: wakeup_continuity.resume_signature_structured,
        message: exec2.message_id,
    };
    wakeup_attempt
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    wakeup_attempt
        .finish_external_agent(RequestId::new(), resume_wakeup)
        .await
        .unwrap();

    // Turn 3: next user message must still be able to resume without resume_unavailable.
    let exec3 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 3 after wakeup"))
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let continuity3 = opened3.continuity.as_ref().unwrap();
    assert!(
        continuity3.can_resume_previous,
        "next user turn after a background wakeup must keep can_resume_previous=true"
    );
    opened3
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}




#[tokio::test]
async fn revision_bump_on_prior_tool_entry_preserves_structured_resume_continuity() {
    let runtime = open_acp_kernel().await.unwrap();
    let cwd = PathBuf::from("/external-agent-rev-bump");
    let workspace = runtime
        .workspaces
        .ensure_id(cwd.to_str().unwrap())
        .await
        .unwrap();

    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "revision bump continuity".into(),
                link: ExternalAgentLink {
                    native_id: "agy-rev-test".into(),
                    cwd: cwd.clone(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(vec![ExternalAgentHistoryTurn {
                    user: user_doc("Seed turn"),
                    cursor: None,
                    blobs: Vec::new(),
                    prelude: Vec::new(),
                    response: vec![ExternalAgentHistoryPart::Text {
                        text: "Seed reply".into(),
                        reasoning: false,
                    }],
                }]),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 succeeds with a tool call that stays in-flight/updated later, establishing incarnation.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let c1 = opened1.continuity.as_ref().unwrap().clone();
    let link1 = ExternalAgentLink {
        native_id: "agy-rev-test".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    opened1
        .round
        .bind_external_agent_link(
            RequestId::new(),
            link1.clone(),
            ExternalAgentPendingTurn {
                message: exec1.message_id,
                round: opened1.round.id(),
                input: c1.pending_signature,
                delivery: ExternalAgentPromptDelivery::Unsent,
            },
        )
        .await
        .unwrap();
    let tool1 = opened1
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-rev-1".into(),
                name: "shell_exec".into(),
                input: json!({ "cmd": "fuzz" }),
            },
        )
        .await
        .unwrap()
        .value;
    let activity = tool1
        .begin_activity(
            RequestId::new(),
            BackgroundActivityStart {
                kind: BackgroundActivityKind::Process,
                label: "background fuzz run".into(),
            },
        )
        .await
        .unwrap()
        .value;
    tool1
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened1.round.id(),
                native_id: link1.native_id.clone(),
                incarnation: link1.incarnation,
                input: c1.resume_signature_structured,
                message: exec1.message_id,
            },
        )
        .await
        .unwrap();

    // Turn 2 succeeds (its resume signature hashes Turn 1's tool entry).
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 2"))
        .await
        .unwrap()
        .value;
    let attempt2 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec2.id)
        .await
        .unwrap()
        .value;
    let opened2 = attempt2
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let c2 = opened2.continuity.as_ref().unwrap().clone();
    assert!(c2.can_resume_previous);
    opened2
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt2
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt2
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened2.round.id(),
                native_id: link1.native_id.clone(),
                incarnation: link1.incarnation,
                input: c2.resume_signature_structured,
                message: exec2.message_id,
            },
        )
        .await
        .unwrap();

    // End Turn 1's background activity after Turn 2 saved its resume (this bumps
    // Turn 1's tool entry `revision` via `activity.rs` + `content.rs`).
    activity
        .end(
            RequestId::new(),
            BackgroundActivityOutcome::Succeeded {
                value: json!({ "done": true }),
            },
        )
        .await
        .unwrap();

    // Turn 3 must still be able to resume without `resume_unavailable`.
    let exec3 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 3 after rev bump"))
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    assert!(
        opened3.continuity.as_ref().unwrap().can_resume_previous,
        "late revision bump on prior structured tool entry must not break resume"
    );
    opened3
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelled_turn_with_partial_output_preserves_subsequent_resume_continuity() {
    let runtime = open_acp_kernel().await.unwrap();
    let cwd = PathBuf::from("/external-agent-cancel-partial");
    let workspace = runtime
        .workspaces
        .ensure_id(cwd.to_str().unwrap())
        .await
        .unwrap();

    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "cancelled partial output continuity".into(),
                link: ExternalAgentLink {
                    native_id: "agy-cancel-test".into(),
                    cwd: cwd.clone(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(vec![ExternalAgentHistoryTurn {
                    user: user_doc("Seed turn"),
                    cursor: None,
                    blobs: Vec::new(),
                    prelude: Vec::new(),
                    response: vec![ExternalAgentHistoryPart::Text {
                        text: "Seed reply".into(),
                        reasoning: false,
                    }],
                }]),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 succeeds.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 1"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let c1 = opened1.continuity.as_ref().unwrap().clone();
    let link1 = ExternalAgentLink {
        native_id: "agy-cancel-test".into(),
        cwd: cwd.clone(),
        incarnation: Some(opened1.round.id()),
        resume_at: None,
    };
    opened1
        .round
        .bind_external_agent_link(
            RequestId::new(),
            link1.clone(),
            ExternalAgentPendingTurn {
                message: exec1.message_id,
                round: opened1.round.id(),
                input: c1.pending_signature,
                delivery: ExternalAgentPromptDelivery::Unsent,
            },
        )
        .await
        .unwrap();
    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt1
        .prepare_stop(RequestId::new(), StopConditions::default())
        .await
        .unwrap();
    attempt1
        .finish_external_agent(
            RequestId::new(),
            ExternalAgentResume {
                session,
                cwd: cwd.clone(),
                round: opened1.round.id(),
                native_id: link1.native_id.clone(),
                incarnation: link1.incarnation,
                input: c1.resume_signature_structured,
                message: exec1.message_id,
            },
        )
        .await
        .unwrap();

    // Turn 2 produces a succeeded round output, then the execution itself is cancelled.
    let exec2 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 2 cancelled"))
        .await
        .unwrap()
        .value;
    let attempt2 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec2.id)
        .await
        .unwrap()
        .value;
    let opened2 = attempt2
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    let tool2 = opened2
        .round
        .begin_tool(
            RequestId::new(),
            ToolStart {
                call_id: "call-cancel-2".into(),
                name: "read_file".into(),
                input: json!({ "path": "a.rs" }),
            },
        )
        .await
        .unwrap()
        .value;
    tool2
        .complete(
            RequestId::new(),
            ToolResult {
                phase: ToolPhase::Succeeded,
                value: json!({ "ok": true }),
            },
        )
        .await
        .unwrap();
    opened2
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
    attempt2
        .finish(RequestId::new(), ExecutionPhase::Cancelled)
        .await
        .unwrap();

    // Turn 3 must still be able to resume from Turn 1.
    let exec3 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Turn 3 after cancel"))
        .await
        .unwrap()
        .value;
    let attempt3 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec3.id)
        .await
        .unwrap()
        .value;
    let opened3 = attempt3
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;
    assert!(
        opened3.continuity.as_ref().unwrap().can_resume_previous,
        "a cancelled turn with partial output must not break resume for subsequent turns"
    );
    opened3
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn fork_external_agent_btw_succeeds_while_parent_is_running() {
    let runtime = open_acp_kernel().await.unwrap();
    let cwd = PathBuf::from("/external-agent-btw-fork");
    let workspace = runtime
        .workspaces
        .ensure_id(cwd.to_str().unwrap())
        .await
        .unwrap();

    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "btw fork while running".into(),
                link: ExternalAgentLink {
                    native_id: "agy-parent-running".into(),
                    cwd: cwd.clone(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(vec![ExternalAgentHistoryTurn {
                    user: user_doc("Seed turn"),
                    cursor: None,
                    blobs: Vec::new(),
                    prelude: Vec::new(),
                    response: vec![ExternalAgentHistoryPart::Text {
                        text: "Seed reply".into(),
                        reasoning: false,
                    }],
                }]),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    // Turn 1 starts and stays actively running.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Long running parent turn"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;

    let snapshot = runtime
        .ports
        .reader
        .control_snapshot(session, 0)
        .await
        .unwrap();
    let link = snapshot.configuration.native_session_link().unwrap();
    let fork = ExternalAgentFork {
        expected_membership: snapshot.metadata.membership_generation,
        expected_head: exec1.message_id,
        expected_agent: ExternalAgent::Antigravity,
        expected_native: link,
        before: None,
        new_native_id: "agy-btw-child".into(),
        title: Some("btw: quick question".into()),
        conversation_mode: Some(agena_domain::ConversationMode::Btw),
    };
    let forked = runtime
        .ports
        .sessions
        .fork_external_agent(RequestId::new(), session, exec1.message_id, fork)
        .await
        .expect("BTW external agent fork must succeed while parent is running")
        .value;

    let child_snap = runtime
        .ports
        .reader
        .control_snapshot(forked.id, 0)
        .await
        .unwrap();
    assert_eq!(
        child_snap
            .configuration
            .conversation
            .as_ref()
            .map(|c| c.mode),
        Some(agena_domain::ConversationMode::Btw)
    );
    assert_eq!(
        child_snap
            .configuration
            .external_agent_link
            .as_ref()
            .map(|l| l.native_id.as_str()),
        Some("agy-btw-child")
    );

    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn fork_external_agent_side_succeeds_while_parent_is_running() {
    let runtime = open_acp_kernel().await.unwrap();
    let cwd = PathBuf::from("/external-agent-side-fork");
    let workspace = runtime
        .workspaces
        .ensure_id(cwd.to_str().unwrap())
        .await
        .unwrap();

    let session = runtime
        .ports
        .sessions
        .import_external_agent(
            RequestId::new(),
            ExternalAgentImport {
                workspace_id: workspace,
                agent: ExternalAgent::Antigravity,
                title: "side fork while running".into(),
                link: ExternalAgentLink {
                    native_id: "agy-parent-running-side".into(),
                    cwd: cwd.clone(),
                    incarnation: None,
                    resume_at: None,
                },
                turns: Arc::from(vec![ExternalAgentHistoryTurn {
                    user: user_doc("Seed turn"),
                    cursor: None,
                    blobs: Vec::new(),
                    prelude: Vec::new(),
                    response: vec![ExternalAgentHistoryPart::Text {
                        text: "Seed reply".into(),
                        reasoning: false,
                    }],
                }]),
                state: ExternalAgentState::default(),
                replace_view: None,
            },
        )
        .await
        .unwrap()
        .value
        .id;

    let parent_history_before = runtime
        .ports
        .reader
        .history(session, None, 10)
        .await
        .unwrap();
    let seed_entry_count = parent_history_before.entries.len();
    assert!(seed_entry_count >= 2);

    // Turn 1 starts and stays actively running.
    let exec1 = runtime
        .ports
        .sessions
        .send(RequestId::new(), session, user_doc("Long running parent turn"))
        .await
        .unwrap()
        .value;
    let attempt1 = runtime
        .ports
        .executor
        .claim_next(RequestId::new(), session, exec1.id)
        .await
        .unwrap()
        .value;
    let opened1 = attempt1
        .begin_external_agent_round(RequestId::new())
        .await
        .unwrap()
        .value;

    let snapshot = runtime
        .ports
        .reader
        .control_snapshot(session, 0)
        .await
        .unwrap();
    let link = snapshot.configuration.native_session_link().unwrap();
    let fork = ExternalAgentFork {
        expected_membership: snapshot.metadata.membership_generation,
        expected_head: exec1.message_id,
        expected_agent: ExternalAgent::Antigravity,
        expected_native: link,
        before: None,
        new_native_id: "agy-side-child".into(),
        title: Some("side: follow-up".into()),
        conversation_mode: Some(agena_domain::ConversationMode::Side),
    };
    let forked = runtime
        .ports
        .sessions
        .fork_external_agent(RequestId::new(), session, exec1.message_id, fork)
        .await
        .expect("Side external agent fork must succeed while parent is running")
        .value;

    let child_snap = runtime
        .ports
        .reader
        .control_snapshot(forked.id, 0)
        .await
        .unwrap();
    assert_eq!(child_snap.metadata.title, "side: follow-up");
    assert_eq!(
        child_snap
            .configuration
            .conversation
            .as_ref()
            .map(|c| c.mode),
        Some(agena_domain::ConversationMode::Side)
    );
    assert_eq!(
        child_snap
            .configuration
            .conversation
            .as_ref()
            .map(|c| c.parent_session_id),
        Some(session.get())
    );
    assert_eq!(
        child_snap
            .configuration
            .external_agent_link
            .as_ref()
            .map(|l| l.native_id.as_str()),
        Some("agy-side-child")
    );

    // Side sessions must be non-temporary and visible in workspace listings and parent child counts.
    let visible = runtime
        .ports
        .reader
        .summaries(workspace, None, 20)
        .await
        .unwrap();
    assert!(
        visible.sessions.iter().any(|item| item.id == forked.id),
        "Side child session must appear in visible non-temporary session listings"
    );
    let parent_summary = runtime.ports.reader.summary(session).await.unwrap();
    assert_eq!(parent_summary.child_session_count, 1);

    // Child inherits the parent history at the fork cut without losing seed turns.
    let child_history = runtime
        .ports
        .reader
        .history(forked.id, None, 10)
        .await
        .unwrap();
    assert!(child_history.entries.len() >= seed_entry_count);
    assert!(
        child_history
            .entries
            .iter()
            .any(|entry| entry.id == exec1.message_id)
    );

    opened1
        .round
        .finish(RequestId::new(), None, true)
        .await
        .unwrap();
}
