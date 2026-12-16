//! Request-local model input hooks. Hooks operate on a projection and never
//! rewrite the persisted session or its provider replay facts.

use agena_plugin_host::{
    ChatDirection, ChatHeadersInput, ChatMessage, ChatMessageInput, ChatMessagesTransformInput,
    ChatSystemTransformInput, HookSubscription, ModelRequestAfterInput, ModelRequestBeforeInput,
    ModelRequestErrorInput, PluginHost,
};
use agena_prompt_layers::{PromptScope, ResolvedFragment};
use agena_provider::{CompletionInputPart, CompletionInputProviderState, CompletionInputRun};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::SessionProcessor;
use crate::{
    AppError,
    provider::{ProviderError, ProviderRequestHeaderHook},
};
use agena_domain::ModelRef;
use tokio_util::sync::CancellationToken;

const MAX_HOOK_PROJECTION_BYTES: usize = 16 * 1024 * 1024;

fn retain_builtin_prompts(system: &mut String, fragments: &[ResolvedFragment]) {
    let required: Vec<_> = fragments
        .iter()
        .filter(|fragment| fragment.scope == PromptScope::Builtin)
        .map(|fragment| fragment.text.as_str())
        .collect();
    if required
        .iter()
        .try_fold(system.as_str(), |rest, text| {
            rest.split_once(*text).map(|(_, tail)| tail)
        })
        .is_some()
    {
        return;
    }

    // A whole-string hook may replace the optional instructions. Keep the
    // applicable built-ins in the original order and retain the hook's text.
    let mut extra = std::mem::take(system);
    for text in &required {
        extra = extra.replace(*text, "");
    }
    *system = required
        .into_iter()
        .chain(std::iter::once(extra.trim()))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
}

struct ChatHeaderPolicy {
    plugins: Arc<PluginHost>,
    session_id: i64,
}

impl ProviderRequestHeaderHook for ChatHeaderPolicy {
    fn resolve(
        &self,
        provider_id: &str,
        headers: BTreeMap<String, String>,
        cancellation: Option<CancellationToken>,
    ) -> Pin<Box<dyn Future<Output = Result<BTreeMap<String, String>, ProviderError>> + Send + '_>>
    {
        let provider = provider_id.to_owned();
        Box::pin(async move {
            let original = headers.clone();
            match self
                .plugins
                .dispatch_chat_headers_cancellable(
                    ChatHeadersInput {
                        provider,
                        headers,
                        session_id: self.session_id,
                    },
                    cancellation,
                )
                .await
            {
                Ok(output) => Ok(output.headers),
                Err(error) => {
                    tracing::warn!(
                        session_id = self.session_id,
                        diagnostic = %error.diagnostic_message(),
                        "chat.headers hook failed; keeping original headers"
                    );
                    Ok(original)
                }
            }
        })
    }
}

fn invalid_projection(error: impl std::fmt::Display) -> AppError {
    AppError::Config(format!("invalid model input hook projection: {error}"))
}

/// The model message format can represent exact structured replay parts, while
/// preserving the ergonomic string form for text-only hooks.
fn to_chat_message(run: &CompletionInputRun) -> Result<ChatMessage, AppError> {
    let content = match run.parts.as_slice() {
        [CompletionInputPart::Text { text }] => Value::String(text.clone()),
        parts => serde_json::to_value(parts).map_err(invalid_projection)?,
    };
    let role = serde_json::to_value(run.role)
        .map_err(invalid_projection)?
        .as_str()
        .ok_or_else(|| invalid_projection("role is not a string"))?
        .to_owned();
    let provider_state = (!run.provider_state.is_empty())
        .then(|| serde_json::to_value(&run.provider_state))
        .transpose()
        .map_err(invalid_projection)?;
    Ok(ChatMessage {
        role,
        content,
        provider_state,
    })
}

fn from_chat_message(message: ChatMessage) -> Result<Option<CompletionInputRun>, AppError> {
    if message.content.is_null() {
        return Ok(None);
    }
    let role = serde_json::from_value(Value::String(message.role)).map_err(invalid_projection)?;
    let parts = match message.content {
        Value::String(text) => vec![CompletionInputPart::Text { text }],
        Value::Array(parts) => {
            serde_json::from_value(Value::Array(parts)).map_err(invalid_projection)?
        }
        other => {
            return Err(invalid_projection(format!(
                "message content must be text or structured parts, got {other}"
            )));
        }
    };
    let provider_state = message
        .provider_state
        .map(serde_json::from_value)
        .transpose()
        .map_err(invalid_projection)?
        .unwrap_or_else(CompletionInputProviderState::default);
    Ok(Some(CompletionInputRun {
        role,
        parts,
        provider_state,
    }))
}

/// A model-input hook can contribute textual context, but cannot reassign,
/// forge, remove or regroup committed tool calls, tool results, or system
/// notices. Roles and message grouping remain part of their identities.
fn committed_parts(
    turns: &[CompletionInputRun],
) -> Vec<(agena_domain::Role, Vec<CompletionInputPart>)> {
    turns
        .iter()
        .filter_map(|run| {
            let parts = run
                .parts
                .iter()
                .filter(|part| {
                    matches!(
                        part,
                        CompletionInputPart::ToolCall { .. }
                            | CompletionInputPart::ToolResult { .. }
                            | CompletionInputPart::SystemMessage { .. }
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            (!parts.is_empty()).then_some((run.role, parts))
        })
        .collect()
}

/// Native provider continuations are committed replay facts. Plugins may edit
/// model-facing text but must not forge or discard opaque protocol state.
fn replay_facts(
    turns: &[CompletionInputRun],
) -> Result<Vec<(agena_domain::Role, Value)>, AppError> {
    turns
        .iter()
        .filter(|run| !run.provider_state.is_empty())
        .map(|run| {
            Ok((
                run.role,
                serde_json::to_value(&run.provider_state).map_err(invalid_projection)?,
            ))
        })
        .collect()
}

fn is_memory_context_turn(run: &CompletionInputRun) -> bool {
    if run.role != agena_domain::Role::User || !run.provider_state.is_empty() {
        return false;
    }
    let [CompletionInputPart::Text { text }] = run.parts.as_slice() else {
        return false;
    };
    let trimmed = text.trim();
    trimmed.starts_with("<memory-context>") && trimmed.ends_with("</memory-context>")
}

/// Enforce Prompt Cache prefix-safety invariants on hook-transformed turns:
/// hooks may not introduce new `Role::System` turns or mutate/delete/arbitrarily
/// prepend before the historical prefix preceding the latest `Role::User` turn.
/// Deterministic replay of `<memory-context>...</memory-context>` user turns
/// immediately before historical `Role::User` turns is permitted.
fn validate_prefix_safety(
    original: &[CompletionInputRun],
    updated: &[CompletionInputRun],
) -> Result<(), AppError> {
    let original_system_turns = original
        .iter()
        .filter(|run| run.role == agena_domain::Role::System)
        .count();
    let updated_system_turns = updated
        .iter()
        .filter(|run| run.role == agena_domain::Role::System)
        .count();
    if updated_system_turns > original_system_turns {
        return Err(invalid_projection(
            "model input hook cannot inject system-role messages into conversation turns; use user-role reminders instead",
        ));
    }

    let prefix_boundary = original
        .iter()
        .rposition(|run| run.role == agena_domain::Role::User)
        .unwrap_or(original.len());

    let mut orig_idx = 0;
    let mut upd_idx = 0;
    while orig_idx < prefix_boundary {
        let Some(next) = updated.get(upd_idx) else {
            return Err(invalid_projection(
                "model input hook cannot modify or prepend before historical turns",
            ));
        };
        let orig = &original[orig_idx];
        if orig.role == next.role && orig.parts == next.parts {
            orig_idx += 1;
            upd_idx += 1;
        } else if is_memory_context_turn(next)
            && orig.role == agena_domain::Role::User
            && updated
                .get(upd_idx + 1)
                .is_some_and(|after| orig.role == after.role && orig.parts == after.parts)
        {
            upd_idx += 1;
        } else {
            return Err(invalid_projection(
                "model input hook cannot modify or prepend before historical turns",
            ));
        }
    }

    Ok(())
}

impl SessionProcessor {
    pub(crate) async fn before_model_request(
        &self,
        session_id: i64,
        route: &ModelRef,
        request_id: String,
    ) -> Result<(), AppError> {
        self.plugins
            .dispatch_model_request_before(ModelRequestBeforeInput {
                session_id,
                provider: route.provider_id.to_string(),
                model: route.model_id.to_string(),
                request_id,
            })
            .await
            .map_err(|error| AppError::Config(error.diagnostic_message().to_owned()))
    }

    pub(crate) async fn after_model_request(
        &self,
        session_id: i64,
        route: &ModelRef,
        request_id: String,
        status: String,
        duration_ms: u64,
        usage: Option<Value>,
    ) {
        self.plugins
            .broadcast_model_request_after(ModelRequestAfterInput {
                session_id,
                provider: route.provider_id.to_string(),
                model: route.model_id.to_string(),
                request_id,
                status,
                duration_ms,
                usage,
            })
            .await;
    }

    pub(crate) async fn recover_model_request(
        &self,
        session_id: i64,
        route: &ModelRef,
        request_id: String,
        message: String,
        attempt: u32,
    ) -> bool {
        self.plugins
            .dispatch_model_request_error(ModelRequestErrorInput {
                session_id,
                provider: route.provider_id.to_string(),
                model: route.model_id.to_string(),
                request_id,
                message,
                attempt,
            })
            .await
    }

    pub(crate) fn request_header_hook(
        &self,
        session_id: i64,
    ) -> Arc<dyn ProviderRequestHeaderHook> {
        Arc::new(ChatHeaderPolicy {
            plugins: Arc::clone(&self.plugins),
            session_id,
        })
    }

    pub(crate) async fn transform_model_system(
        &self,
        session_id: i64,
        system: &mut String,
        fragments: &[ResolvedFragment],
    ) -> Result<(), AppError> {
        if !self
            .plugins
            .has_subscription(HookSubscription::CHAT_SYSTEM_TRANSFORM)
        {
            return Ok(());
        }
        match self
            .plugins
            .dispatch_chat_system_transform(ChatSystemTransformInput {
                session_id,
                current_system: system.clone(),
            })
            .await
        {
            Ok(updated) => *system = updated.current_system,
            Err(error) => {
                tracing::warn!(
                    session_id,
                    diagnostic = %error.diagnostic_message(),
                    "chat.system.transform hook failed; keeping original system prompt"
                );
                return Ok(());
            }
        };
        retain_builtin_prompts(system, fragments);
        if system.len() > MAX_HOOK_PROJECTION_BYTES {
            return Err(invalid_projection("system prompt exceeds hook byte budget"));
        }
        Ok(())
    }

    /// Transform a request projection before token budgeting and provider I/O.
    /// All returned content is validated, bounded, and never persisted back into
    /// the authoritative session history.
    pub(crate) async fn transform_model_messages(
        &self,
        session_id: i64,
        workspace_root: Option<&std::path::Path>,
        turns: &mut Vec<CompletionInputRun>,
    ) -> Result<(), AppError> {
        let message_hook = self
            .plugins
            .has_subscription(HookSubscription::CHAT_MESSAGE);
        let messages_hook = self
            .plugins
            .has_subscription(HookSubscription::CHAT_MESSAGES_TRANSFORM);
        if !message_hook && !messages_hook {
            return Ok(());
        }

        let original_committed_parts = committed_parts(turns);
        let original_replay_facts = replay_facts(turns)?;
        let mut messages = Vec::with_capacity(turns.len());
        for turn in turns.iter() {
            let message = to_chat_message(turn)?;
            let updated = if message_hook {
                let original = message.clone();
                match self
                    .plugins
                    .dispatch_chat_message(ChatMessageInput {
                        session_id,
                        direction: ChatDirection::ToProvider,
                        message,
                    })
                    .await
                {
                    Ok(updated) => updated.message,
                    Err(error) => {
                        tracing::warn!(
                            session_id,
                            diagnostic = %error.diagnostic_message(),
                            "chat.message hook failed; keeping original message"
                        );
                        original
                    }
                }
            } else {
                message
            };
            if !updated.content.is_null() {
                messages.push(updated);
            }
        }

        if messages_hook {
            let original = messages.clone();
            messages = match self
                .plugins
                .dispatch_chat_messages_transform(ChatMessagesTransformInput {
                    session_id,
                    workspace_root: workspace_root.map(|root| root.to_string_lossy().into_owned()),
                    messages,
                })
                .await
            {
                Ok(updated) => updated.messages,
                Err(error) => {
                    tracing::warn!(
                        session_id,
                        diagnostic = %error.diagnostic_message(),
                        "chat.messages.transform hook failed; keeping original messages"
                    );
                    original
                }
            };
        }
        let size = serde_json::to_vec(&messages)
            .map_err(invalid_projection)?
            .len();
        if size > MAX_HOOK_PROJECTION_BYTES {
            return Err(invalid_projection("messages exceed hook byte budget"));
        }
        let updated = messages
            .into_iter()
            .map(from_chat_message)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        if committed_parts(&updated) != original_committed_parts
            || replay_facts(&updated)? != original_replay_facts
        {
            return Err(invalid_projection(
                "model input hook cannot alter committed replay facts",
            ));
        }
        validate_prefix_safety(turns, &updated)?;
        *turns = updated;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_hooks_keep_required_prompts_in_the_configured_order() {
        let fragments = [
            ResolvedFragment::new(
                agena_prompt_layers::FragmentId::parse("agena.system.second").unwrap(),
                "Second",
                PromptScope::Builtin,
                "Second built-in.".to_owned(),
            ),
            ResolvedFragment::new(
                agena_prompt_layers::FragmentId::parse("agena.system.first").unwrap(),
                "First",
                PromptScope::Builtin,
                "First built-in.".to_owned(),
            ),
        ];
        let mut append =
            "Second built-in.\n\nOptional.\n\nFirst built-in.\n\nPlugin append.".to_owned();
        retain_builtin_prompts(&mut append, &fragments);
        assert_eq!(
            append,
            "Second built-in.\n\nOptional.\n\nFirst built-in.\n\nPlugin append."
        );
        let mut replace = "First built-in.\n\nPlugin replacement.".to_owned();
        retain_builtin_prompts(&mut replace, &fragments);
        assert_eq!(
            replace,
            "Second built-in.\n\nFirst built-in.\n\nPlugin replacement."
        );
    }
    use agena_domain::Role;

    #[test]
    fn request_projection_preserves_reasoning_and_tool_replay() {
        let original = CompletionInputRun {
            role: Role::Assistant,
            parts: vec![
                CompletionInputPart::Text {
                    text: "hello".into(),
                },
                CompletionInputPart::Reasoning {
                    text: "opaque".into(),
                },
            ],
            provider_state: CompletionInputProviderState {
                response_id: Some("response-1".into()),
                ..Default::default()
            },
        };
        let message = to_chat_message(&original).unwrap();
        assert_eq!(from_chat_message(message).unwrap(), Some(original));
    }

    #[test]
    fn plain_text_can_be_injected_as_a_system_message() {
        let injected = from_chat_message(ChatMessage::system("memory"))
            .unwrap()
            .unwrap();
        assert_eq!(injected.role, Role::System);
        assert_eq!(
            injected.parts,
            vec![CompletionInputPart::Text {
                text: "memory".into()
            }]
        );
    }

    #[test]
    fn committed_notices_cannot_be_reassigned_to_another_role() {
        let original = CompletionInputRun {
            role: Role::System,
            parts: vec![
                CompletionInputPart::Text {
                    text: "context".into(),
                },
                CompletionInputPart::SystemMessage {
                    text: "trusted notification".into(),
                },
            ],
            provider_state: CompletionInputProviderState::default(),
        };
        let reassigned = CompletionInputRun {
            role: Role::User,
            ..original.clone()
        };
        assert_ne!(
            committed_parts(std::slice::from_ref(&original)),
            committed_parts(&[reassigned]),
        );
        let rewritten_text = CompletionInputRun {
            parts: vec![
                CompletionInputPart::Text {
                    text: "rewritten".into(),
                },
                CompletionInputPart::SystemMessage {
                    text: "trusted notification".into(),
                },
            ],
            ..original.clone()
        };
        assert_eq!(
            committed_parts(&[original]),
            committed_parts(&[rewritten_text])
        );
    }

    #[test]
    fn model_hooks_cannot_forge_provider_continuation_state() {
        let source = CompletionInputRun {
            role: Role::Assistant,
            parts: vec![CompletionInputPart::Text {
                text: "hello".into(),
            }],
            provider_state: CompletionInputProviderState {
                response_id: Some("response-one".into()),
                ..Default::default()
            },
        };
        let forged = CompletionInputRun {
            provider_state: CompletionInputProviderState {
                response_id: Some("response-two".into()),
                ..Default::default()
            },
            ..source.clone()
        };
        assert_ne!(
            replay_facts(&[source]).unwrap(),
            replay_facts(&[forged]).unwrap()
        );
    }

    fn text_run(role: Role, text: &str) -> CompletionInputRun {
        CompletionInputRun {
            role,
            parts: vec![CompletionInputPart::Text {
                text: text.to_owned(),
            }],
            provider_state: CompletionInputProviderState::default(),
        }
    }

    #[test]
    fn model_hooks_reject_injecting_system_role_messages() {
        let original = vec![
            text_run(Role::User, "first question"),
            text_run(Role::Assistant, "first answer"),
            text_run(Role::User, "latest question"),
        ];
        let injected_system = from_chat_message(ChatMessage::system("injected"))
            .unwrap()
            .unwrap();
        let mut updated = original.clone();
        updated.insert(2, injected_system);

        let err = validate_prefix_safety(&original, &updated).unwrap_err();
        assert!(
            err.to_string().contains(
                "model input hook cannot inject system-role messages into conversation turns; use user-role reminders instead"
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn model_hooks_reject_prepending_before_historical_turns() {
        let original = vec![
            text_run(Role::User, "first question"),
            text_run(Role::Assistant, "first answer"),
            text_run(Role::User, "latest question"),
        ];
        let mut prepended = vec![text_run(
            Role::User,
            "<system-reminder>\nstale front insert\n</system-reminder>",
        )];
        prepended.extend(original.iter().cloned());

        let err = validate_prefix_safety(&original, &prepended).unwrap_err();
        assert!(
            err.to_string()
                .contains("model input hook cannot modify or prepend before historical turns"),
            "unexpected error: {err}"
        );

        let mut before_assistant = original.clone();
        before_assistant.insert(
            1,
            text_run(
                Role::User,
                "<memory-context>\ninserted before assistant\n</memory-context>",
            ),
        );
        let err = validate_prefix_safety(&original, &before_assistant).unwrap_err();
        assert!(
            err.to_string()
                .contains("model input hook cannot modify or prepend before historical turns"),
            "unexpected error: {err}"
        );

        let mut mutated = original.clone();
        mutated[0] = text_run(Role::User, "edited historical question");
        let err = validate_prefix_safety(&original, &mutated).unwrap_err();
        assert!(
            err.to_string()
                .contains("model input hook cannot modify or prepend before historical turns"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn model_hooks_allow_deterministic_memory_context_replay_before_historical_user_turns() {
        let original = vec![
            text_run(Role::User, "first question"),
            text_run(Role::Assistant, "first answer"),
            text_run(Role::User, "second question"),
            text_run(Role::Assistant, "second answer"),
            text_run(Role::User, "latest question"),
        ];

        let replayed = vec![
            text_run(
                Role::User,
                "<memory-context>\nreplayed memory for first turn\n</memory-context>",
            ),
            text_run(Role::User, "first question"),
            text_run(Role::Assistant, "first answer"),
            text_run(
                Role::User,
                "<memory-context>\nreplayed memory for second turn\n</memory-context>",
            ),
            text_run(Role::User, "second question"),
            text_run(Role::Assistant, "second answer"),
            text_run(
                Role::User,
                "<memory-context>\nmemory for latest turn\n</memory-context>",
            ),
            text_run(Role::User, "latest question"),
        ];
        validate_prefix_safety(&original, &replayed).unwrap();

        let mut mutated_after_replay = replayed.clone();
        mutated_after_replay[1] = text_run(Role::User, "mutated first question");
        let err = validate_prefix_safety(&original, &mutated_after_replay).unwrap_err();
        assert!(
            err.to_string()
                .contains("model input hook cannot modify or prepend before historical turns"),
            "unexpected error: {err}"
        );

        let mut non_memory_before_historical = original.clone();
        non_memory_before_historical.insert(0, text_run(Role::User, "arbitrary injected context"));
        let err = validate_prefix_safety(&original, &non_memory_before_historical).unwrap_err();
        assert!(
            err.to_string()
                .contains("model input hook cannot modify or prepend before historical turns"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn model_hooks_allow_user_memory_before_latest_user_turn_and_tail_reminder() {
        let original = vec![
            text_run(Role::User, "first question"),
            text_run(Role::Assistant, "first answer"),
            text_run(Role::User, "latest question"),
        ];

        let mut with_memory = original.clone();
        with_memory.insert(
            2,
            text_run(
                Role::User,
                "<memory-context>\nrelevant memory\n</memory-context>",
            ),
        );
        validate_prefix_safety(&original, &with_memory).unwrap();

        let mut with_tail_reminder = original.clone();
        with_tail_reminder.push(text_run(
            Role::User,
            "<system-reminder>\nkeep it concise\n</system-reminder>",
        ));
        validate_prefix_safety(&original, &with_tail_reminder).unwrap();

        let mut with_both = with_memory;
        with_both.push(text_run(
            Role::User,
            "<system-reminder>\nkeep it concise\n</system-reminder>",
        ));
        validate_prefix_safety(&original, &with_both).unwrap();
    }
}
