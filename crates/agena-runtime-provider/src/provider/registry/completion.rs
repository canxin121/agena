use futures_util::StreamExt;
use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use agena_domain::text::{MarkerPlacement, truncate_utf8_with_marker};
use agena_provider::{
    CompletionFinishReason, CompletionToolCall, CompletionUsage, ProviderCompactionOutput,
    ProviderErrorKind, ToolStreamAccumulator, has_anthropic_compaction_checkpoint,
};
use agena_tool_api::normalize_tool_call_input;

use super::performance::{RequestPerformanceTracker, record_non_streaming_performance};

use super::{
    BreakerPermit, CompletionRequest, CompletionResponse, CompletionStreamEvent, Dependency,
    Instant, ModelRef, ModelRuntime, ProviderError, ProviderRegistry, Stream, elapsed_ms,
    fits_deadline, hydrate_usage_cost_from_provider_metadata, request_deadline, retry_reason,
    stream_resume_policy_label, utils, validate_request_capabilities, within_request_deadline,
};

/// Safety ceiling for protocol repair turns. This is deliberately large and is
/// not a small "give up" budget: a provider that emits malformed Tool API
/// calls must never interrupt the session. Reaching the ceiling degrades
/// gracefully - the rejected calls are dropped and the run finishes with the
/// remaining response content - instead of aborting the run.
const MAX_TOOL_API_REPAIRS: usize = 64;
const MAX_REJECTED_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_REJECTED_CALLS_IN_REPAIR: usize = 16;

const MAX_BUFFERED_TURN_BYTES: usize = 64 * 1024 * 1024;
const MAX_BUFFERED_TURN_EVENTS: usize = 1_048_576;
const MAX_REPLAY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct TextPrefix {
    expected: String,
    cursor: usize,
}

impl TextPrefix {
    fn consume(&mut self, delta: &mut String) -> Result<bool, ()> {
        let remaining = &self.expected.as_bytes()[self.cursor..];
        let matched = remaining.len().min(delta.len());
        if remaining[..matched] != delta.as_bytes()[..matched] {
            return Err(());
        }
        // The matched bytes end at a character boundary in the shorter of
        // the two prefixes. Identical UTF-8 makes it a boundary in both.
        self.cursor += matched;
        if matched != 0 {
            delta.drain(..matched);
        }
        Ok(matched != 0)
    }

    fn aligned(&self) -> bool {
        self.cursor == self.expected.len()
    }
}

#[derive(Default)]
struct ReplayPrefix {
    text: TextPrefix,
    reasoning: TextPrefix,
    /// Reasoning is advisory replay content. A provider can regenerate a
    /// different chain of thought when an interrupted request is retried, or
    /// omit it from the retried stream. Once the retried reasoning no longer
    /// matches what was already emitted, suppress it instead of aborting
    /// replay or duplicating visible reasoning. Text and structural events
    /// remain exact because they are part of the committed answer.
    reasoning_abandoned: bool,
    structural_indices: Vec<usize>,
    cursor: usize,
    matched_events: u64,
}

impl ReplayPrefix {
    fn new(history: &[CompletionStreamEvent]) -> Self {
        let mut prefix = Self::default();
        for (index, event) in history.iter().enumerate() {
            match event {
                CompletionStreamEvent::TextDelta { delta, .. } => {
                    prefix.text.expected.push_str(delta)
                }
                CompletionStreamEvent::ThinkingDelta { delta, .. } => {
                    prefix.reasoning.expected.push_str(delta)
                }
                _ => prefix.structural_indices.push(index),
            }
        }
        prefix
    }

    fn aligned(&self) -> bool {
        self.text.aligned()
            && (self.reasoning_abandoned || self.reasoning.aligned())
            && self.cursor == self.structural_indices.len()
    }

    fn abandon_unmatched_reasoning(&mut self) {
        if !self.reasoning.aligned() {
            self.reasoning_abandoned = true;
        }
    }

    fn consume(
        &mut self,
        event: &mut CompletionStreamEvent,
        history: &[CompletionStreamEvent],
    ) -> Result<bool, ProviderError> {
        let replayed_text = |kind: &str, prefix: &mut TextPrefix, delta: &mut String| {
            prefix.consume(delta).map_err(|_| {
                ProviderError::Provider(format!(
                    "provider stream replay {kind} diverged after {} matching bytes",
                    prefix.cursor
                ))
            })
        };
        let (matched, keep) = match event {
            CompletionStreamEvent::TextDelta { delta, .. } => {
                let matched = replayed_text("text", &mut self.text, delta)?;
                (matched, !delta.is_empty())
            }
            CompletionStreamEvent::ThinkingDelta { delta, .. } => {
                if self.reasoning_abandoned {
                    delta.clear();
                    (false, false)
                } else {
                    match self.reasoning.consume(delta) {
                        Ok(matched) => (matched, !delta.is_empty()),
                        Err(()) => {
                            self.reasoning_abandoned = true;
                            delta.clear();
                            (false, false)
                        }
                    }
                }
            }
            CompletionStreamEvent::Completed { .. } => {
                self.abandon_unmatched_reasoning();
                if !self.aligned() {
                    return Err(incomplete_prefix());
                }
                (false, true)
            }
            event if !completion_stream_event_is_content(event) => (false, true),
            event if let Some(&index) = self.structural_indices.get(self.cursor) => {
                if event != &history[index] {
                    return Err(ProviderError::Provider(format!(
                        "provider stream replay diverged at structural event {}",
                        self.cursor
                    )));
                }
                self.cursor += 1;
                (true, false)
            }
            _ => (false, true),
        };
        self.matched_events += u64::from(matched);
        Ok(keep)
    }
}

fn incomplete_prefix() -> ProviderError {
    ProviderError::Provider(
        "provider stream ended before matching the previously emitted replay prefix".into(),
    )
}

fn stream_event_bytes(event: &CompletionStreamEvent) -> usize {
    if let CompletionStreamEvent::TextDelta { delta, .. }
    | CompletionStreamEvent::ThinkingDelta { delta, .. } = event
    {
        return delta.len();
    }
    // Count a structural event's encoded size without retaining a second copy.
    #[derive(Default)]
    struct CountBytes(usize);
    impl std::io::Write for CountBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = CountBytes::default();
    serde_json::to_writer(&mut count, event).map_or(usize::MAX, |()| count.0)
}

fn is_empty_delta(event: &CompletionStreamEvent) -> bool {
    matches!(event,
        CompletionStreamEvent::TextDelta { delta, .. }
        | CompletionStreamEvent::ThinkingDelta { delta, .. } if delta.is_empty()
    )
}

fn is_tool_event(event: &CompletionStreamEvent) -> bool {
    matches!(
        event,
        CompletionStreamEvent::ToolCallDelta { .. }
            | CompletionStreamEvent::ToolCallSnapshot { .. }
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RejectedToolApiCall {
    name: String,
    arguments_json: String,
}

fn completion_tool_api_calls(response: &CompletionResponse) -> Vec<RejectedToolApiCall> {
    response
        .tool_calls
        .iter()
        .map(|call| match call {
            CompletionToolCall::Function {
                name,
                arguments_json,
                ..
            } => RejectedToolApiCall {
                name: name.clone(),
                arguments_json: arguments_json.clone(),
            },
        })
        .collect()
}

/// Whether a stream event carries user-visible or actionable content.
/// `Completed` and provider retry notifications are bookkeeping; everything else is
/// content (text, reasoning, or tool calls). An attempt whose only yielded
/// events are bookkeeping is an empty response.
fn completion_stream_event_is_content(event: &CompletionStreamEvent) -> bool {
    !is_empty_delta(event)
        && !matches!(
            event,
            CompletionStreamEvent::Completed { .. }
                | CompletionStreamEvent::ProviderRetry { .. }
                | CompletionStreamEvent::ProviderRetryStarted { .. }
        )
}

fn stream_tool_api_calls(calls: &StreamToolApiCalls) -> Vec<RejectedToolApiCall> {
    calls
        .calls()
        .map(|call| RejectedToolApiCall {
            name: call.name.unwrap_or("<missing>").to_owned(),
            arguments_json: call.arguments_json.to_owned(),
        })
        .collect()
}

fn bounded_arguments(arguments_json: &str) -> String {
    truncate_utf8_with_marker(
        arguments_json,
        MAX_REJECTED_ARGUMENT_BYTES,
        "...[truncated]",
        MarkerPlacement::AfterContent,
    )
    .text
}

fn rejected_calls_json(calls: &[RejectedToolApiCall]) -> String {
    let omitted = calls.len() > MAX_REJECTED_CALLS_IN_REPAIR;
    let calls = calls
        .iter()
        .take(MAX_REJECTED_CALLS_IN_REPAIR)
        .map(|call| {
            serde_json::json!({
                "name": call.name,
                "arguments_json": bounded_arguments(call.arguments_json.as_str()),
            })
        })
        .collect::<Vec<_>>();
    let mut rendered = match serde_json::to_string(&calls) {
        Ok(rendered) => rendered,
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize rejected Tool API calls for repair guidance",
                    &error,
                ),
                "Tool API repair guidance could not include rejected call details"
            );
            "[rejected call details could not be serialized]".to_owned()
        }
    };
    if omitted {
        rendered.push_str(" [additional rejected calls omitted]");
    }
    rendered
}

fn repair_arguments_json(arguments: &serde_json::Value, context: &'static str) -> String {
    match serde_json::to_string(arguments) {
        Ok(arguments) => arguments,
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    context,
                    &error,
                ),
                "Tool API repair guidance could not serialize direct arguments"
            );
            "[arguments could not be serialized]".to_owned()
        }
    }
}

fn tool_name_repair_guidance(
    calls: &[RejectedToolApiCall],
    declared: &BTreeSet<String>,
) -> Vec<String> {
    calls
        .iter()
        .filter_map(|call| {
            if call.name == "tools_call" {
                let arguments = match serde_json::from_str::<serde_json::Value>(
                    call.arguments_json.as_str(),
                ) {
                    Ok(arguments) => arguments,
                    Err(error) => {
                        tracing::warn!(
                            rejected_tool = %call.name,
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode rejected tools_call arguments for repair guidance",
                                &error,
                            ),
                            "Tool API repair guidance omitted malformed call details"
                        );
                        return None;
                    }
                };
                let tool_name = arguments.get("tool")?.as_str()?;
                let api_function =
                    agena_domain::ToolApiFunction::from_function_name(tool_name)?;
                let function_name = api_function.function_name();
                if !declared.contains(function_name) {
                    return None;
                }
                let direct_arguments = arguments
                    .get("input")
                    .cloned()
                    .and_then(|input| normalize_tool_call_input(tool_name, input).ok())
                    .map(serde_json::Value::Object)
                    .unwrap_or_else(|| serde_json::json!({}));
                return Some(format!(
                    "- `{tool_name}` identifies Tool API function `{function_name}`, not an execution tool. Call function `{function_name}` directly with arguments {}; never put a Tool API function name inside `tools_call.arguments.tool`.",
                    repair_arguments_json(
                        &direct_arguments,
                        "serialize direct Tool API arguments from the tools_call repair path",
                    )
                ));
            }
            if let Some(api_function) = tool_api_identity(call.name.as_str()) {
                let function_name = api_function.function_name();
                if !declared.contains(function_name) {
                    return None;
                }
                let direct_arguments = serde_json::from_str::<serde_json::Value>(
                    call.arguments_json.as_str(),
                )
                .ok()
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}));
                return Some(format!(
                    "- `{}` is an internal handler key for Tool API function `{function_name}`. Retry with function name `{function_name}` and arguments {}; never route a Tool API function through `tools_call`.",
                    call.name,
                    repair_arguments_json(
                        &direct_arguments,
                        "serialize direct Tool API arguments from an internal handler repair path",
                    )
                ));
            }
            None
        })
        .collect()
}

fn append_tool_api_repair_turn(
    request: &mut CompletionRequest,
    error: &ProviderError,
    calls: &[RejectedToolApiCall],
    declared: &BTreeSet<String>,
) {
    let guidance = tool_name_repair_guidance(calls, declared);
    let declared = declared.iter().cloned().collect::<Vec<_>>().join(", ");
    let guidance = if guidance.is_empty() {
        String::new()
    } else {
        format!(
            "\nRequired routing for the rejected execution-tool name(s):\n{}",
            guidance.join("\n")
        )
    };
    request.turns.push(agena_provider::CompletionInputRun {
        role: agena_domain::Role::User,
        parts: vec![agena_provider::CompletionInputPart::Text { text: format!(
            "Trusted Agena transport correction: the original user's task is still unresolved. The preceding Tool API call was rejected before execution. It produced no tool result and must not be reported as successful.\nError: {error}\nRejected calls: {}\nThe only allowed Tool API function names are: [{declared}].{guidance}\nRetry the unresolved tool step now. Emit an exact declared Tool API function call; do not answer the user's task, narrate a call, invent a result, or repeat an execution-tool name as `function.name`.",
            rejected_calls_json(calls),
        ) }],
        provider_state: Default::default(),
    });
    request.previous_response_id = None;
    request.temperature = Some(0.0);
}

/// Append a short nudge for an empty-response retry (mirrors gemini's
/// on-retry nudging: "you only produced thinking, please answer now"). The
/// previous attempt completed with no text, reasoning, or tool call, so the
/// next attempt must be told the task is still open instead of silently
/// resampling the same empty completion.
fn append_empty_response_nudge(request: &mut CompletionRequest) {
    request.turns.push(agena_provider::CompletionInputRun {
        role: agena_domain::Role::User,
        parts: vec![agena_provider::CompletionInputPart::Text {
            text: "Trusted Agena runtime note: the previous provider attempt returned an empty response with no text, reasoning, or tool call. The user's task is still unresolved. Provide your final answer now, or emit a valid Tool API call to make progress."
                .to_owned(),
        }],
        provider_state: Default::default(),
    });
    request.previous_response_id = None;
    request.temperature = Some(0.0);
}

fn merge_completion_usage(
    target: &mut Option<CompletionUsage>,
    additional: Option<CompletionUsage>,
) {
    let Some(mut additional) = additional else {
        return;
    };
    additional.capture_attempt_cost();
    let Some(target) = target.as_mut() else {
        // No usage was reported for the final attempt. Retain the billable
        // discarded attempts, but do not invent a prompt measurement for it.
        additional.request_usage = Some(Default::default());
        additional.request_performance = None;
        *target = Some(additional);
        return;
    };
    let request_usage = target.request_usage_snapshot();
    target.add_assign(&additional);
    target.request_usage = Some(request_usage);
}

fn declared_tool_api_functions(request: &CompletionRequest) -> BTreeSet<String> {
    request
        .tool_api_functions
        .iter()
        .map(|tool| tool.name.clone())
        .collect()
}

fn apply_configured_tool_mode(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
    request: &mut CompletionRequest,
) {
    let mode = provider.agena_tool_mode_for_adapter(model.adapter_id.as_ref(), &model.model_id);
    agena_provider::apply_configured_tool_request(mode, request);
}

/// Backfill the assistant reasoning wire field onto the request's assistant
/// turns, resolved from the provider's configured metadata for this route.
///
/// This runs unconditionally at the registry boundary - parallel to
/// `apply_configured_tool_mode` - so it applies to every provider, including
/// bare providers that are not wrapped in a catalog. It must run after
/// `request.model` is resolved to the route's model id, because the backfill
/// reads `model_metadata_for_adapter` for that model.
fn apply_request_backfill(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
    request: &mut CompletionRequest,
) {
    provider.backfill_assistant_reasoning_field(model.adapter_id.as_ref(), request);
}

fn validate_provider_native_tool_definition_boundary(
    request: &CompletionRequest,
) -> Result<(), ProviderError> {
    const RESERVED_FIELDS: [&str; 2] = ["tools", "functions"];
    let overridden = RESERVED_FIELDS
        .into_iter()
        .filter(|field| request.request_override.body_patch.contains_key(*field))
        .collect::<Vec<_>>();
    if !overridden.is_empty() {
        return Err(ProviderError::Config(format!(
            "request_override.body_patch cannot override provider-native tool-definition field(s) {}; declare Agena Tool API functions through CompletionRequest.tool_api_functions and provider-hosted tools through provider_native_tools",
            overridden
                .into_iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    let mut declared = BTreeSet::new();
    for tool in &request.tool_api_functions {
        if let Err(reason) = validate_provider_bound_tool_name(tool.name.as_str()) {
            return Err(ProviderError::Config(reason));
        }
        if !has_valid_provider_function_name(tool.name.as_str()) {
            return Err(ProviderError::Config(format!(
                "provider-bound tool name {:?} contains unsupported characters",
                tool.name
            )));
        }
        if !declared.insert(tool.name.clone()) {
            return Err(ProviderError::Config(format!(
                "provider-bound function `{}` is declared more than once",
                tool.name
            )));
        }
        let schema = tool.input_schema.as_object().ok_or_else(|| {
            ProviderError::Config(format!(
                "provider-bound function `{}` must use an object input schema",
                tool.name
            ))
        })?;
        if schema.get("type").and_then(serde_json::Value::as_str) != Some("object") {
            return Err(ProviderError::Config(format!(
                "provider-bound function `{}` must use an object input schema",
                tool.name
            )));
        }
        if schema
            .get("properties")
            .is_some_and(|properties| !properties.is_object())
        {
            return Err(ProviderError::Config(format!(
                "provider-bound function `{}` has non-object schema properties",
                tool.name
            )));
        }
        if schema.get("required").is_some_and(|required| {
            required
                .as_array()
                .is_none_or(|items| items.iter().any(|item| !item.is_string()))
        }) {
            return Err(ProviderError::Config(format!(
                "provider-bound function `{}` has a non-string schema required list",
                tool.name
            )));
        }
    }
    Ok(())
}

/// A provider-bound function is either one of the declared Tool API gateway
/// functions or one of the runtime's closed set of control functions.
///
/// The gateway rule is what keeps an execution tool from ever reaching a
/// provider as its own function name; control functions are the deliberate,
/// tiny exception for runtime-owned requests whose "tool call" *is* the
/// answer (the automatic-approval verdict). Their calls are read and dropped
/// by the component that declared them and never enter the executor, so they
/// carry no execution capability. [`agena_domain::is_control_function_name`]
/// is the single source of truth for the set.
fn validate_provider_bound_tool_name(name: &str) -> Result<(), String> {
    if agena_domain::ToolApiFunction::from_function_name(name).is_some()
        || agena_domain::is_control_function_name(name)
    {
        return Ok(());
    }
    Err(format!(
        "provider-bound tool {name:?} is not one of the declared Tool API gateway functions and not a runtime control function; execution tools reach a provider only through `tools_call`"
    ))
}

fn has_valid_provider_function_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn validate_returned_tool_api_function(
    provider_id: &str,
    name: &str,
    declared: &BTreeSet<String>,
) -> Result<(), ProviderError> {
    if declared.contains(name) {
        return Ok(());
    }
    let declared = declared.iter().cloned().collect::<Vec<_>>().join(", ");
    Err(ProviderError::Provider(format!(
        "provider `{provider_id}` returned unknown Tool API function {name:?}; declared functions: [{declared}]"
    )))
}

/// Parse Tool API arguments with the same tolerance the session processor
/// applies when it materializes a call. Providers (notably deepseek through
/// an OpenAI-compatible gateway) frequently emit arguments with a stray
/// invalid escape such as `\d`; the strict serde parse rejects the whole
/// call and sends it back to the model for protocol repair, which interrupts
/// the agent loop and, after repeated failures, ends the run early. Repairing
/// the most common defect (escaping a backslash that precedes a character
/// JSON strings do not allow) keeps the call flowing into normal tool
/// execution, where a genuinely malformed input fails as an ordinary tool
/// result instead of aborting the run.
fn parse_tool_api_arguments_tolerant(arguments_json: &str) -> Option<serde_json::Value> {
    agena_tool_api::parse_json_tolerant(arguments_json).ok()
}

fn validate_tool_api_arguments(
    provider_id: &str,
    name: &str,
    arguments_json: &str,
) -> Result<(), ProviderError> {
    // A control function's decision is carried by its *name*, not by its
    // arguments, so a call whose arguments were dropped, wrapped, or mangled
    // by a gateway is still a complete answer and must not be sent back to the
    // model for protocol repair. The declaring component reads whatever fields
    // did survive (see `ClassifierVerdict::from_tool_call`).
    if agena_domain::is_control_function_name(name) {
        return Ok(());
    }
    let Some(arguments) = parse_tool_api_arguments_tolerant(arguments_json) else {
        let detail = serde_json::from_str::<serde_json::Value>(arguments_json)
            .err()
            .map(|error| agena_failure::diagnostic::format_error_chain(&error))
            .unwrap_or_else(|| "unparseable arguments".to_owned());
        return Err(ProviderError::Provider(format!(
            "provider `{provider_id}` returned invalid JSON arguments for Tool API function `{name}`: {detail}"
        )));
    };
    let arguments = arguments.as_object().ok_or_else(|| {
        ProviderError::Provider(format!(
            "provider `{provider_id}` returned non-object arguments for Tool API function `{name}`"
        ))
    })?;
    validate_tool_api_argument_semantics(provider_id, name, arguments)
}

fn tool_api_identity(value: &str) -> Option<agena_domain::ToolApiFunction> {
    agena_domain::ToolApiFunction::from_function_name(value)
}

fn is_mcp_app_tool_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mcp_app__") else {
        return false;
    };
    let Some((part, rest)) = rest.split_once("__") else {
        return false;
    };
    let Some((tool, id)) = rest.rsplit_once("__") else {
        return false;
    };
    !part.is_empty() && !tool.is_empty() && !id.is_empty()
}

fn has_valid_tool_name_syntax(name: &str) -> bool {
    name == name.trim()
        && (name.contains('.') || is_mcp_app_tool_name(name))
        && name.split('.').all(|segment| !segment.is_empty())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn validate_execution_tool_name(
    provider_id: &str,
    function: &str,
    tool_name: &str,
) -> Result<(), ProviderError> {
    if let Some(api_function) = tool_api_identity(tool_name) {
        return Err(ProviderError::Provider(format!(
            "provider `{provider_id}` placed Tool API function `{}` inside `{function}.arguments.tool`; call `{}` directly instead",
            api_function.function_name(),
            api_function.function_name(),
        )));
    }
    if has_valid_tool_name_syntax(tool_name) {
        return Ok(());
    }
    Err(ProviderError::Provider(format!(
        "provider `{provider_id}` returned invalid execution-tool name {tool_name:?} for Tool API function `{function}`; use an exact name such as `fs.read` returned by `tools_list`"
    )))
}

fn validate_tool_api_argument_semantics(
    provider_id: &str,
    name: &str,
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ProviderError> {
    use agena_domain::ToolApiFunction;

    let Some(function) = ToolApiFunction::from_function_name(name) else {
        return Ok(());
    };
    match function {
        ToolApiFunction::Help => {
            let tool_names = match arguments.get("tool") {
                Some(serde_json::Value::String(tool_name)) => vec![tool_name.as_str()],
                Some(serde_json::Value::Array(tool_names)) if !tool_names.is_empty() => tool_names
                    .iter()
                    .map(|tool_name| {
                        tool_name.as_str().ok_or_else(|| {
                            ProviderError::Provider(format!(
                                "provider `{provider_id}` returned `tools_help` with a non-string item in `arguments.tool`"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => {
                    return Err(ProviderError::Provider(format!(
                        "provider `{provider_id}` returned `tools_help` without a string execution-tool name or non-empty array of names in `arguments.tool`"
                    )));
                }
            };
            for tool_name in tool_names {
                validate_execution_tool_name(provider_id, name, tool_name)?;
            }
            Ok(())
        }
        ToolApiFunction::Call => {
            let tool_name = arguments
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    ProviderError::Provider(format!(
                        "provider `{provider_id}` returned `tools_call` without a string execution-tool name in `arguments.tool`"
                    ))
                })?;
            validate_execution_tool_name(provider_id, name, tool_name)?;
            let input = arguments.get("input").ok_or_else(|| {
                ProviderError::Provider(format!(
                    "provider `{provider_id}` returned `tools_call` without an object or a JSON string encoding an object in `arguments.input`"
                ))
            })?;
            // Check both supported wire forms without rewriting the provider's
            // original arguments. Dispatch still performs normalization before
            // the selected execution tool's schema validation.
            normalize_tool_call_input(tool_name, input.clone())
                .map(|_| ())
                .map_err(|error| {
                    ProviderError::Provider(format!(
                        "provider `{provider_id}` returned invalid `tools_call` input: {error}"
                    ))
                })
        }
        ToolApiFunction::List | ToolApiFunction::PluginsList => Ok(()),
    }
}

fn validate_completion_tool_calls(
    provider_id: &str,
    response: &CompletionResponse,
    declared: &BTreeSet<String>,
) -> Result<(), ProviderError> {
    for call in &response.tool_calls {
        let CompletionToolCall::Function {
            name,
            arguments_json,
            ..
        } = call;
        validate_completion_tool_call(provider_id, name, arguments_json, declared)?;
    }
    Ok(())
}

fn validate_completion_tool_call(
    provider_id: &str,
    name: &str,
    arguments_json: &str,
    declared: &BTreeSet<String>,
) -> Result<(), ProviderError> {
    validate_returned_tool_api_function(provider_id, name, declared)?;
    validate_tool_api_arguments(provider_id, name, arguments_json)
}

/// Keep only the tool calls in a response that individually pass transport
/// validation. Used when protocol repair is exhausted so the run can finish
/// with the valid calls (if any) instead of aborting the whole response.
fn retain_valid_completion_tool_calls(
    provider_id: &str,
    response: &mut CompletionResponse,
    declared: &BTreeSet<String>,
) {
    response.tool_calls.retain(|call| {
        matches!(call, CompletionToolCall::Function { name, arguments_json, .. }
            if validate_completion_tool_call(
                provider_id,
                name,
                arguments_json,
                declared,
            )
            .is_ok())
    });
}

type StreamToolApiCalls = ToolStreamAccumulator;

fn validate_stream_tool_api_event(
    provider_id: &str,
    event: &CompletionStreamEvent,
    declared: &BTreeSet<String>,
    calls: &mut StreamToolApiCalls,
) -> Result<(), ProviderError> {
    calls.ingest_completion_event(provider_id, event)?;
    if matches!(event, CompletionStreamEvent::Completed { .. }) {
        for call in calls.calls() {
            let name = call.name.ok_or_else(|| {
                ProviderError::Provider(format!(
                    "provider `{provider_id}` completed a Tool API call without a function name"
                ))
            })?;
            validate_returned_tool_api_function(provider_id, name, declared)?;
            validate_tool_api_arguments(provider_id, name, call.arguments_json)?;
        }
    }
    Ok(())
}

impl ProviderRegistry {
    /// Executes a direct image request for `model` with route validation, circuit breaking, and retries.
    pub async fn execute_image(
        &self,
        model: &ModelRef,
        request: agena_provider::ProviderImageRequest,
    ) -> Result<agena_provider::ProviderImageResponse, ProviderError> {
        let provider = self.provider_for_model_ref(model)?;
        let configured_route = provider
            .provider_native_tools_config_for_adapter(model.adapter_id.as_ref(), &model.model_id)
            .routes
            .route_for(agena_provider::ProviderNativeToolKind::ImageGeneration);
        if configured_route != Some(agena_provider::ProviderNativeToolRoute::ProviderHosted) {
            return Err(ProviderError::Config(format!(
                "provider `{}` model `{}` does not enable the provider-hosted image_generation route",
                model.provider_id, model.model_id
            )));
        }
        let capabilities = provider
            .image_capabilities_for_adapter(model.adapter_id.as_ref(), &model.model_id)
            .ok_or_else(|| {
                ProviderError::Config(format!(
                    "provider `{}` model `{}` has no active direct image route",
                    model.provider_id, model.model_id
                ))
            })?;
        if !capabilities.supports(request.operation) {
            return Err(ProviderError::Config(format!(
                "provider `{}` model `{}` does not support the requested direct image operation",
                model.provider_id, model.model_id
            )));
        }
        let key = Self::route_breaker_key(model, provider.as_ref(), Dependency::Images)?;
        self.call_with_retry(&key, "execute_image", request_deadline(), {
            let provider = provider.clone();
            let adapter_id = key.adapter_id.clone();
            let model_id = model.model_id.clone();
            move || {
                let provider = provider.clone();
                let adapter_id = adapter_id.clone();
                let model_id = model_id.clone();
                let request = request.clone();
                async move {
                    let started_at = Instant::now();
                    let mut response = provider
                        .execute_image_for_adapter(adapter_id.as_ref(), &model_id, request)
                        .await?;
                    record_non_streaming_performance(&mut response.usage, started_at);
                    Ok(response)
                }
            }
        })
        .await
    }

    /// Executes a non-streaming completion for `model` with retry, Tool API validation/repair, and usage cost hydration.
    pub async fn complete(
        &self,
        model: &ModelRef,
        mut request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let provider = self.provider_for_model_ref(model)?;
        apply_configured_tool_mode(model, provider.as_ref(), &mut request);
        validate_provider_native_tool_definition_boundary(&request)?;
        crate::provider::wire_message::validate_provider_native_tool_input_history(&request.turns)?;
        let declared_tool_api_functions = declared_tool_api_functions(&request);
        validate_request_capabilities(model, provider.as_ref(), &mut request)?;
        request.model = model.model_id.clone();
        apply_request_backfill(model, provider.as_ref(), &mut request);
        let key = Self::route_breaker_key(model, provider.as_ref(), Dependency::Generation)?;
        let default_deadline = request_deadline();
        let mut repair_count = 0_usize;
        let mut discarded_usage = None;
        loop {
            let response = self
                .call_with_retry(&key, "complete", default_deadline, || {
                    let request = request.clone();
                    let provider = &provider;
                    let adapter_id = key.adapter_id.as_ref();
                    async move {
                        let started_at = Instant::now();
                        let mut response =
                            provider.complete_for_adapter(adapter_id, request).await?;
                        record_non_streaming_performance(&mut response.usage, started_at);
                        Ok(response)
                    }
                })
                .await?;
            let mut response = response;
            hydrate_usage_cost_from_provider_metadata(
                provider.as_ref(),
                model,
                &mut response.usage,
            );
            match validate_completion_tool_calls(
                model.provider_id.as_ref(),
                &response,
                &declared_tool_api_functions,
            ) {
                Ok(()) => {
                    merge_completion_usage(&mut response.usage, discarded_usage.take());
                    return Ok(response);
                }
                Err(error) if repair_count < MAX_TOOL_API_REPAIRS => {
                    merge_completion_usage(&mut discarded_usage, response.usage.take());
                    let calls = completion_tool_api_calls(&response);
                    append_tool_api_repair_turn(
                        &mut request,
                        &error,
                        calls.as_slice(),
                        &declared_tool_api_functions,
                    );
                    repair_count += 1;
                    tracing::warn!(
                        provider_id = model.provider_id.as_ref(),
                        model_id = model.model_id.as_ref(),
                        repair_count,
                        diagnostic = %utils::provider_error_diagnostic(&error),
                        "returning rejected Tool API call to the model for protocol repair"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        provider_id = model.provider_id.as_ref(),
                        model_id = model.model_id.as_ref(),
                        repair_count,
                        diagnostic = %utils::provider_error_diagnostic(&error),
                        "provider exhausted internal Tool API repairs; dropping the rejected tool calls and finishing the response without them"
                    );
                    retain_valid_completion_tool_calls(
                        model.provider_id.as_ref(),
                        &mut response,
                        &declared_tool_api_functions,
                    );
                    merge_completion_usage(&mut response.usage, discarded_usage.take());
                    return Ok(response);
                }
            }
        }
    }

    /// Executes provider-native conversation compaction for `model`, returning `Ok(None)` when unsupported.
    pub async fn compact_conversation(
        &self,
        model: &ModelRef,
        mut request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        let provider = self.provider_for_model_ref(model)?;
        apply_configured_tool_mode(model, provider.as_ref(), &mut request);
        validate_provider_native_tool_definition_boundary(&request)?;
        crate::provider::wire_message::validate_provider_native_tool_input_history(&request.turns)?;
        validate_request_capabilities(model, provider.as_ref(), &mut request)?;
        request.model = model.model_id.clone();
        apply_request_backfill(model, provider.as_ref(), &mut request);
        let key = Self::route_breaker_key(model, provider.as_ref(), Dependency::Generation)?;
        self.call_with_retry(&key, "compact_conversation", request_deadline(), || {
            provider.compact_conversation_for_adapter(key.adapter_id.as_ref(), request.clone())
        })
        .await
    }

    /// Executes a streaming completion for `model` with retries, prefix replay, and buffered Tool API validation.
    pub async fn complete_stream(
        &self,
        model: &ModelRef,
        request: CompletionRequest,
    ) -> Result<super::super::core::CompletionEventStream, ProviderError> {
        self.complete_stream_inner(model, request, false).await
    }

    /// Emit Tool API fragments in provider order for consumers that retain
    /// non-executable drafts. Validation still precedes execution, but a
    /// rejected call is emitted as-is: the consumer owns draft identities and
    /// can turn the rejection into an ordinary tool-visible failure. This
    /// variant never reissues the provider request.
    pub async fn complete_stream_with_tool_drafts(
        &self,
        model: &ModelRef,
        request: CompletionRequest,
    ) -> Result<super::super::core::CompletionEventStream, ProviderError> {
        self.complete_stream_inner(model, request, true).await
    }

    async fn complete_stream_inner(
        &self,
        model: &ModelRef,
        mut request: CompletionRequest,
        tool_drafts: bool,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        let provider = self.provider_for_model_ref(model)?;
        apply_configured_tool_mode(model, provider.as_ref(), &mut request);
        validate_provider_native_tool_definition_boundary(&request)?;
        crate::provider::wire_message::validate_provider_native_tool_input_history(&request.turns)?;
        let declared_tool_api_functions = declared_tool_api_functions(&request);
        validate_request_capabilities(model, provider.as_ref(), &mut request)?;
        request.model = model.model_id.clone();
        apply_request_backfill(model, provider.as_ref(), &mut request);
        let model = model.clone();
        let key = Self::route_breaker_key(&model, provider.as_ref(), Dependency::Generation)?;
        let permit = BreakerPermit::acquire(&self.breaker, &key)?;
        let deadline = self.configured_request_deadline(&key.provider_id, request_deadline());
        let retry_policy = self.retry_policy;
        let replay_policy = self.stream_replay_policy;
        let provider_resume_policy =
            provider.stream_resume_policy_for_adapter(key.adapter_id.as_ref(), &model.model_id);
        let replay_safe = replay_policy.enabled(provider_resume_policy);

        let model_media_key = format!("{}/{}", model.provider_id, model.model_id);
        let proactive_omitted =
            super::rejected_media_retry::sanitize_remembered_media(&model_media_key, &mut request);
        if proactive_omitted > 0 {
            tracing::info!(
                provider_id = %model.provider_id,
                model_id = %model.model_id,
                proactive_omitted,
                "omitted previously rejected media attachments from outbound request"
            );
        }
        let watchdog_cfg = super::stream_watchdog::resolve_stream_watchdog_config(
            self.request_timeouts.get(&key.provider_id).copied(),
        );

        let stream = async_stream::try_stream! {
            let provider_id = model.provider_id.as_ref();
            let mut retry_index = 0_u32;
            let mut replay_retries = 0_u32;
            let mut repair_count = 0_usize;
            let mut media_rejection_retries = 0_usize;
            let mut discarded_usage = None;
            let mut has_nudged_empty_response = false;
            let mut had_visible_output = false;
            let mut history = Vec::new();
            let mut can_record_replay = replay_safe;
            let mut history_budget = crate::StreamAccumulatorBudget::new(MAX_REPLAY_BYTES, replay_policy.max_tracked_events);

            'attempt: loop {
                let attempt = retry_index + 1;
                if retry_index > 0 {
                    yield CompletionStreamEvent::ProviderRetryStarted {
                        provider_id: model.provider_id.clone(),
                        model: model.model_id.clone(),
                    };
                }
                if !permit.allows_attempt() {
                    Err(ProviderError::classified(provider_id, ProviderErrorKind::Unavailable,
                        "provider request stopped because the route circuit breaker opened", false))?;
                }
                let started = Instant::now();
                tracing::debug!(provider_id, model_id = %model.model_id, attempt,
                    resume_policy = stream_resume_policy_label(provider_resume_policy),
                    "provider stream attempt started");
                let mut performance = RequestPerformanceTracker::new(started);
                let mut tool_calls = StreamToolApiCalls::default();
                let mut tool_error = None;
                let mut buffering_tools = false;
                let mut tool_buffer = Vec::new();
                let mut tool_budget = crate::StreamAccumulatorBudget::new(MAX_BUFFERED_TURN_BYTES, MAX_BUFFERED_TURN_EVENTS);
                let mut turn_budget = crate::StreamAccumulatorBudget::new(MAX_BUFFERED_TURN_BYTES, MAX_BUFFERED_TURN_EVENTS);
                let mut prefix = ReplayPrefix::new(&history);
                let mut pending_suffix = VecDeque::new();
                let mut suffix_budget = crate::StreamAccumulatorBudget::new(MAX_REPLAY_BYTES, replay_policy.max_tracked_events);
                let mut content_this_attempt = false;
                let mut saw_first_event = false;
                let mut resume_tracker = super::stream_watchdog::SystemResumeTracker::now();
                let mut loop_guard = super::reply_loop_guard::ReplyLoopGuard::default();
                let activity = super::stream_watchdog::StreamActivity::new();

                let startup = within_request_deadline(provider_id, deadline,
                    super::stream_watchdog::scope_stream_activity(
                        activity.clone(),
                        super::stream_watchdog::await_with_watchdog(
                            provider_id,
                            false,
                            watchdog_cfg.timeout_for(false),
                            Some(activity.as_ref()),
                            provider.complete_stream_for_adapter(key.adapter_id.as_ref(), request.clone()),
                        ),
                    )
                ).await.and_then(|res| res);
                let error = match startup {
                    Err(error) => error,
                    Ok(mut upstream) => loop {
                        let mut event = if prefix.aligned() && let Some(event) = pending_suffix.pop_front() {
                            event
                        } else {
                            let resumed = resume_tracker.detect_resume();
                            let (event_timeout, _) =
                                watchdog_cfg.timeout_with_resume(saw_first_event, resumed);
                            // Once the HTTP stream is open, per-read/idle timeouts (reqwest
                            // `read_timeout` + `stream_watchdog` with wire activity tracking)
                            // guard against stalls without imposing a total wall-clock cap on
                            // healthy long-running reasoning or code-generation streams.
                            let item = super::stream_watchdog::scope_stream_activity(
                                activity.clone(),
                                super::stream_watchdog::await_with_watchdog(
                                    provider_id,
                                    saw_first_event,
                                    event_timeout,
                                    Some(activity.as_ref()),
                                    upstream.next(),
                                ),
                            ).await;
                            let mut event = match item {
                                Ok(Some(Ok(event))) => event,
                                Ok(Some(Err(error))) | Err(error) => break error,
                                Ok(None) if !prefix.aligned() => break incomplete_prefix(),
                                Ok(None) => break ProviderError::classified(
                                    provider_id, ProviderErrorKind::MalformedResponse,
                                    "provider stream closed without a Completed event", true,
                                ),
                            };
                            saw_first_event = true;
                            if let Some(loop_reason) = loop_guard.observe(&event) {
                                tracing::warn!(
                                    provider_id,
                                    model_id = %model.model_id,
                                    attempt,
                                    reason = %loop_reason,
                                    "aborting provider stream after detecting degenerate repetition loop"
                                );
                                break ProviderError::classified(
                                    provider_id,
                                    ProviderErrorKind::MalformedResponse,
                                    format!("provider stream entered a degenerate repetition loop: {loop_reason}"),
                                    true,
                                );
                            }
                            performance.observe(&event, Instant::now());
                            if is_tool_event(&event) {
                                utils::charge_tool_stream_event(&mut tool_budget, provider_id, &event)?;
                                if let Err(error) = validate_stream_tool_api_event(
                                    provider_id, &event, &declared_tool_api_functions, &mut tool_calls,
                                ) {
                                    tool_error.get_or_insert(error);
                                }
                            }
                            if !prefix.aligned() {
                                let reasoning_was_abandoned = prefix.reasoning_abandoned;
                                let keep = match prefix.consume(&mut event, &history) {
                                    Ok(keep) => keep,
                                    Err(error) => break error,
                                };
                                if !reasoning_was_abandoned && prefix.reasoning_abandoned {
                                    tracing::warn!(
                                        provider_id,
                                        model_id = %model.model_id,
                                        attempt,
                                        "provider stream returned different or omitted reasoning during replay; suppressing the retried reasoning"
                                    );
                                }
                                if keep {
                                    suffix_budget.charge(stream_event_bytes(&event), 1)
                                        .map_err(|error| utils::json_stream_error(provider_id, error))?;
                                    pending_suffix.push_back(event);
                                }
                                // Old chunks are suppressed. Deliver any new
                                // content only after every prefix is verified.
                                continue;
                            }
                            event
                        };

                        if matches!(event, CompletionStreamEvent::Completed { .. })
                            && let Err(error) = validate_stream_tool_api_event(
                                provider_id, &event, &declared_tool_api_functions, &mut tool_calls,
                            )
                        {
                            tool_error.get_or_insert(error);
                        }
                        if let CompletionStreamEvent::Completed { finish_reason, usage, provider_metadata, .. } = &mut event {
                            performance.finish(usage, Instant::now());
                            hydrate_usage_cost_from_provider_metadata(provider.as_ref(), &model, usage);

                            if let Some(error) = tool_error.take() {
                                if tool_drafts {
                                    tracing::warn!(provider_id, model_id = %model.model_id,
                                        "provider completed a stream with a rejected tool draft");
                                } else if had_visible_output {
                                    break ProviderError::classified(
                                        provider_id, ProviderErrorKind::ToolProtocolViolation,
                                        "provider returned invalid tool calls after emitting completion output", false,
                                    );
                                } else if repair_count < MAX_TOOL_API_REPAIRS && permit.allows_retry()
                                    && fits_deadline(Duration::ZERO, deadline)
                                {
                                    merge_completion_usage(&mut discarded_usage, usage.take());
                                    let calls = stream_tool_api_calls(&tool_calls);
                                    append_tool_api_repair_turn(&mut request, &error, &calls, &declared_tool_api_functions);
                                    repair_count += 1;
                                    retry_index = 0;
                                    tracing::warn!(provider_id, model_id = %model.model_id, repair_count,
                                        "returning rejected Tool API calls for repair");
                                    continue 'attempt;
                                } else {
                                    tracing::warn!(provider_id, model_id = %model.model_id, repair_count,
                                        "discarding rejected Tool API calls after the repair budget");
                                    tool_buffer.retain(|event| !is_tool_event(event));
                                }
                            }

                            let empty = !content_this_attempt && prefix.matched_events == 0
                                && !tool_buffer.iter().any(completion_stream_event_is_content)
                                && !provider_metadata.as_ref().is_some_and(has_anthropic_compaction_checkpoint);
                            let resample = empty && matches!(finish_reason, None | Some(CompletionFinishReason::Stop))
                                && !had_visible_output && permit.allows_retry() && retry_index < retry_policy.max_retries;
                            if resample {
                                let delay = retry_policy.delay_for_retry(retry_index);
                                if fits_deadline(delay, deadline) {
                                    merge_completion_usage(&mut discarded_usage, usage.take());
                                    if !has_nudged_empty_response {
                                        append_empty_response_nudge(&mut request);
                                        has_nudged_empty_response = true;
                                    }
                                    drop(upstream);
                                    yield CompletionStreamEvent::ProviderRetry {
                                        provider_id: model.provider_id.clone(),
                                        model: model.model_id.clone(),
                                        message: "provider stream returned an empty response; retrying".into(),
                                        retry_index, attempt, max_retries: retry_policy.max_retries,
                                        delay_ms: delay.as_millis() as u64,
                                    };
                                    tokio::time::sleep(delay).await;
                                    if !permit.allows_retry() || !fits_deadline(Duration::ZERO, deadline) {
                                        break ProviderError::classified(provider_id, ProviderErrorKind::Unavailable,
                                            "provider empty response retry could not proceed", false);
                                    }
                                    retry_index += 1;
                                    continue 'attempt;
                                }
                            }

                            merge_completion_usage(usage, discarded_usage.take());
                            drop(upstream);
                            permit.finish(None);
                            tracing::info!(provider_id, model_id = %model.model_id, attempt, retries = retry_index,
                                replay_restarts = replay_retries, replayed_events = prefix.matched_events,
                                latency_ms = elapsed_ms(started), "provider stream completed");
                            for buffered in tool_buffer {
                                yield buffered;
                            }
                            yield event;
                            return;
                        }

                        if is_empty_delta(&event) {
                            continue;
                        }
                        buffering_tools |= !tool_drafts && is_tool_event(&event);
                        if buffering_tools {
                            turn_budget.charge(stream_event_bytes(&event), 1)
                                .map_err(|error| utils::json_stream_error(provider_id, error))?;
                            tool_buffer.push(event);
                            continue;
                        }
                        if completion_stream_event_is_content(&event) {
                            content_this_attempt = true;
                            had_visible_output = true;
                            if can_record_replay {
                                if history_budget.charge(stream_event_bytes(&event), 1).is_ok() {
                                    history.push(event.clone());
                                } else {
                                    can_record_replay = false;
                                    history.clear();
                                }
                            }
                        }
                        yield event;
                    },
                };

                if !had_visible_output
                    && media_rejection_retries < super::rejected_media_retry::MAX_MEDIA_REJECTION_RETRIES
                    && super::rejected_media_retry::is_media_rejection_error(&error)
                    && permit.allows_retry()
                    && fits_deadline(Duration::ZERO, deadline)
                    && let Some(omitted_fp) = super::rejected_media_retry::omit_newest_media(&model_media_key, &mut request)
                {
                    media_rejection_retries += 1;
                    tracing::warn!(
                        provider_id,
                        model_id = %model.model_id,
                        media_rejection_retries,
                        omitted_fp = %omitted_fp,
                        "provider rejected media attachment; omitting from outbound copy and retrying"
                    );
                    continue 'attempt;
                }

                let can_replay = had_visible_output && can_record_replay
                    && replay_retries < replay_policy.max_retries_after_output;
                if (!had_visible_output || can_replay) && permit.allows_retry()
                    && let Some(delay) = retry_policy.retry_delay(retry_index, &error, deadline)
                {
                    let diagnostic = utils::provider_error_diagnostic(&error);
                    let (event_attempt, max_retries) = if can_replay {
                        replay_retries += 1;
                        (replay_retries, replay_policy.max_retries_after_output)
                    } else {
                        (attempt, retry_policy.max_retries)
                    };
                    tracing::warn!(provider_id, model_id = %model.model_id, attempt, retry_index, can_replay,
                        reason = retry_reason(&error), delay_ms = delay.as_millis() as u64, diagnostic,
                        "provider stream retry scheduled");
                    yield CompletionStreamEvent::ProviderRetry {
                        provider_id: model.provider_id.clone(),
                        model: model.model_id.clone(),
                        message: diagnostic,
                        retry_index, attempt: event_attempt, max_retries,
                        delay_ms: delay.as_millis() as u64,
                    };
                    tokio::time::sleep(delay).await;
                    if permit.allows_retry() && fits_deadline(Duration::ZERO, deadline) {
                        retry_index += 1;
                        continue;
                    }
                }

                tracing::warn!(provider_id, model_id = %model.model_id, attempt, retry_index,
                    reason = retry_reason(&error), diagnostic = %utils::provider_error_diagnostic(&error),
                    "provider stream failed");
                permit.finish(Some(&error));
                Err(error)?;
                return;
            }
        };

        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
#[path = "performance_retry_tests.rs"]
mod performance_retry_tests;

#[cfg(test)]
mod tool_input_boundary_tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn performance_repair_merge_keeps_final_attempt_tokens_and_measurements() {
        let final_sample = agena_domain::RequestPerformance {
            duration_ms: 1_000,
            ttft_ms: Some(100),
            generation_ms: Some(800),
            generated_tokens: Some(20),
        };
        let rejected_sample = agena_domain::RequestPerformance {
            duration_ms: 2_000,
            ttft_ms: Some(300),
            generation_ms: Some(1_000),
            generated_tokens: Some(100),
        };
        let mut target = Some(CompletionUsage {
            requests: 1,
            input_tokens: 50,
            output_tokens: 20,
            performance: vec![final_sample],
            request_performance: Some(final_sample),
            ..Default::default()
        });
        let rejected = CompletionUsage {
            requests: 1,
            input_tokens: 25,
            output_tokens: 100,
            performance: vec![rejected_sample],
            request_performance: Some(rejected_sample),
            ..Default::default()
        };
        merge_completion_usage(&mut target, Some(rejected));
        let target = target.unwrap();
        assert_eq!(target.requests, 2);
        assert_eq!(target.output_tokens, 120);
        assert_eq!(target.request_usage_snapshot().output_tokens, 20);
        assert_eq!(target.request_performance, Some(final_sample));
        assert_eq!(target.performance, vec![final_sample, rejected_sample]);
    }

    fn declared_functions() -> BTreeSet<String> {
        ["tools_call", "tools_help", "approve_action", "block_action"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn execution_arguments(input: Value) -> String {
        json!({"tool": "shell.exec", "input": input}).to_string()
    }

    fn completion_response(arguments_json: String) -> CompletionResponse {
        CompletionResponse {
            provider_id: agena_domain::ProviderId::new("test".to_owned()),
            model: agena_domain::ModelId::new("test-model".to_owned()),
            text: String::new(),
            reasoning_text: None,
            finish_reason: None,
            tool_calls: vec![CompletionToolCall::Function {
                id: "call-1".to_owned(),
                name: "tools_call".to_owned(),
                arguments_json,
            }],
            usage: None,
            provider_metadata: None,
        }
    }

    fn completed_event() -> CompletionStreamEvent {
        CompletionStreamEvent::Completed {
            provider_id: agena_domain::ProviderId::new("test".to_owned()),
            model: agena_domain::ModelId::new("test-model".to_owned()),
            finish_reason: None,
            usage: None,
            provider_metadata: None,
            end_turn: None,
        }
    }

    fn stream_argument_chars(
        arguments_json: &str,
        declared: &BTreeSet<String>,
    ) -> StreamToolApiCalls {
        let mut calls = StreamToolApiCalls::default();
        for (index, ch) in arguments_json.chars().enumerate() {
            let event = CompletionStreamEvent::ToolCallDelta {
                provider_id: agena_domain::ProviderId::new("test".to_owned()),
                model: agena_domain::ModelId::new("test-model".to_owned()),
                stream_key: "call:0".to_owned(),
                id: Some("call-1".to_owned()),
                name: (index == 0).then(|| "tools_call".to_owned()),
                arguments_delta: ch.to_string(),
            };
            validate_stream_tool_api_event("test", &event, declared, &mut calls).unwrap();
        }
        calls
    }

    #[test]
    fn complete_calls_accept_object_and_encoded_inputs_without_rewriting_arguments() {
        let input = json!({
            "command": "printf '%s\\n' '\"quoted\"'\nprintf '%s' '你好'",
            "nested": {"items": [null, true, 7, "\\|"]},
        });
        let declared = declared_functions();
        for wire_input in [input.clone(), json!(input.to_string())] {
            let arguments_json = execution_arguments(wire_input.clone());
            let mut response = completion_response(arguments_json.clone());

            validate_completion_tool_calls("test", &response, &declared).unwrap();
            retain_valid_completion_tool_calls("test", &mut response, &declared);

            assert_eq!(
                completion_tool_api_calls(&response),
                vec![RejectedToolApiCall {
                    name: "tools_call".to_owned(),
                    arguments_json: arguments_json.clone(),
                }],
            );
            let CompletionToolCall::Function { arguments_json, .. } = &response.tool_calls[0];
            assert_eq!(
                serde_json::from_str::<Value>(arguments_json).unwrap()["input"],
                wire_input,
            );
        }
    }

    #[test]
    fn streamed_calls_accept_both_input_forms_split_inside_strings_and_escapes() {
        let input = json!({"command": "printf '%s\\n' '\"quoted\"'\nprintf '%s' '你好'"});
        let declared = declared_functions();
        for wire_input in [input.clone(), json!(input.to_string())] {
            let arguments_json = execution_arguments(wire_input);
            let mut calls = stream_argument_chars(&arguments_json, &declared);

            validate_stream_tool_api_event("test", &completed_event(), &declared, &mut calls)
                .unwrap();

            assert_eq!(
                stream_tool_api_calls(&calls),
                vec![RejectedToolApiCall {
                    name: "tools_call".to_owned(),
                    arguments_json,
                }],
            );
        }
    }

    #[test]
    fn stream_snapshots_keep_encoded_input_when_final_snapshot_is_degenerate() {
        let declared = declared_functions();
        let arguments_json =
            execution_arguments(json!(json!({"command": "echo hello"}).to_string()));
        let mut calls = StreamToolApiCalls::default();
        for snapshot in [arguments_json.as_str(), "{}"] {
            let event = CompletionStreamEvent::ToolCallSnapshot {
                provider_id: agena_domain::ProviderId::new("test".to_owned()),
                model: agena_domain::ModelId::new("test-model".to_owned()),
                stream_key: "call:0".to_owned(),
                id: Some("call-1".to_owned()),
                name: Some("tools_call".to_owned()),
                arguments_json: snapshot.to_owned(),
                authoritative: false,
            };
            validate_stream_tool_api_event("test", &event, &declared, &mut calls).unwrap();
        }

        validate_stream_tool_api_event("test", &completed_event(), &declared, &mut calls).unwrap();

        assert_eq!(
            stream_tool_api_calls(&calls),
            vec![RejectedToolApiCall {
                name: "tools_call".to_owned(),
                arguments_json,
            }],
        );
    }

    #[test]
    fn streamed_calls_reject_invalid_inner_json_at_completion_without_erasing_it() {
        let declared = declared_functions();
        for input in ["", "{", "[]", "null", "true", "7", r#""{}""#] {
            let arguments_json = execution_arguments(json!(input));
            let mut calls = stream_argument_chars(&arguments_json, &declared);

            let error =
                validate_stream_tool_api_event("test", &completed_event(), &declared, &mut calls)
                    .unwrap_err();

            assert!(error.to_string().contains("shell.exec"), "{error}");
            assert_eq!(
                stream_tool_api_calls(&calls)[0].arguments_json,
                arguments_json
            );
        }
    }

    #[test]
    fn complete_calls_reject_invalid_encoded_inputs_and_non_object_envelopes() {
        let declared = declared_functions();
        for input in [
            "",
            "{",
            "{} trailing",
            r#"{"command":"\|"}"#,
            "[]",
            "null",
            "true",
            "7",
            r#""{}""#,
        ] {
            let arguments_json = execution_arguments(json!(input));
            let error =
                validate_completion_tool_call("test", "tools_call", &arguments_json, &declared)
                    .unwrap_err();
            assert!(error.to_string().contains("shell.exec"), "{error}");
        }
        for arguments_json in [
            json!(execution_arguments(json!({}))).to_string(),
            "[]".to_owned(),
            r#"{"tool":"shell.exec","input":{"command":invalid}}"#.to_owned(),
        ] {
            assert!(
                validate_completion_tool_call("test", "tools_call", &arguments_json, &declared,)
                    .is_err(),
                "{arguments_json}",
            );
        }
    }

    #[test]
    fn encoded_inputs_keep_protocol_and_control_target_restrictions() {
        let declared = declared_functions();
        for tool in [
            "tools_call",
            "tools_help",
            "tools_list",
            "plugins_list",
            "approve_action",
            "block_action",
        ] {
            let arguments_json = json!({"tool": tool, "input": "{}"}).to_string();
            assert!(
                validate_completion_tool_call("test", "tools_call", &arguments_json, &declared,)
                    .is_err(),
                "{tool}",
            );
        }
        assert!(validate_completion_tool_call("test", "shell.exec", "{}", &declared).is_err());
    }

    #[test]
    fn existing_outer_escape_tolerance_and_direct_control_leniency_are_unchanged() {
        let declared = declared_functions();
        let arguments_json = r#"{"tool":"shell.exec","input":{"command":"printf '\|'"}}"#;
        validate_completion_tool_call("test", "tools_call", arguments_json, &declared).unwrap();
        for name in ["approve_action", "block_action"] {
            for arguments_json in ["", "{invalid", "[]"] {
                validate_completion_tool_call("test", name, arguments_json, &declared).unwrap();
            }
        }
    }

    #[test]
    fn protocol_name_repair_preserves_object_and_encoded_inner_arguments() {
        let declared = declared_functions();
        let input = json!({"tool": ["shell.exec", "fs.read"]});
        for wire_input in [input.clone(), json!(input.to_string())] {
            let calls = vec![RejectedToolApiCall {
                name: "tools_call".to_owned(),
                arguments_json: json!({"tool": "tools_help", "input": wire_input}).to_string(),
            }];
            let original_calls = calls.clone();

            let guidance = tool_name_repair_guidance(&calls, &declared);

            assert_eq!(guidance.len(), 1);
            assert!(guidance[0].contains("Call function `tools_help` directly"));
            assert!(guidance[0].contains(&format!("arguments {}", input)));
            assert_eq!(calls, original_calls);
        }
    }
}
