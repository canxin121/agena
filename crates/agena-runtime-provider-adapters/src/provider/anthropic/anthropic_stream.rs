use std::{collections::BTreeMap, pin::Pin};

use agena_domain::{ProviderId, ToolInvocation, ToolOutput};
use agena_provider::{
    CompletionStreamEvent, ProviderNativeToolOutputBlock, ProviderNativeToolSearchResult,
};
use futures_core::Stream;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;

use super::{
    ADAPTER_KIND, ModelId, ProviderError,
    anthropic_response::{
        ContentBlock, MessageUpdate, Reply, ResponseOptions, WebSearchToolResult, malformed,
    },
    sse, utils,
};

pub(super) const STREAM_OPERATION: &str = "complete_stream.messages";
pub(super) type MessagesStream =
    Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicSseEvent {
    MessageStart {
        message: Box<MessageUpdate>,
    },
    ContentBlockStart {
        index: usize,
        content_block: ContentBlock,
    },
    ContentBlockDelta {
        index: usize,
        delta: ContentDelta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        #[serde(default)]
        delta: Box<MessageUpdate>,
        #[serde(flatten)]
        update: Box<MessageUpdate>,
        message: Option<Box<MessageUpdate>>,
    },
    MessageStop {
        #[serde(flatten)]
        update: Box<MessageUpdate>,
        message: Option<Box<MessageUpdate>>,
    },
    Error {
        #[serde(flatten)]
        payload: Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentDelta {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    SignatureDelta {
        signature: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    CitationsDelta {
        citation: Value,
    },
    CompactionDelta {
        content: Option<String>,
        encrypted_content: Option<String>,
    },
    #[serde(other)]
    Other,
}

struct TrackedBlock {
    content: ContentBlock,
    closed: bool,
}

struct StreamState {
    reply: Reply,
    blocks: BTreeMap<usize, TrackedBlock>,
    hosted: BTreeMap<String, ToolInvocation>,
    budget: sse::StreamAccumulatorBudget,
    saw_message_start: bool,
    raw_event_count: usize,
    message_delta_count: usize,
    saw_non_empty_stop_reason: bool,
}

pub(super) fn messages_stream(
    response: reqwest::Response,
    provider: ProviderId,
    model: ModelId,
    options: ResponseOptions,
) -> MessagesStream {
    let mut events = sse::typed_json_events_with(
        response,
        Some(sse::StreamTrace {
            provider_id: provider.to_string(),
            adapter_kind: ADAPTER_KIND.to_owned(),
            operation: STREAM_OPERATION.to_owned(),
        }),
        sse::SseFraming::Standard,
        |event, data| {
            if event == Some("error") {
                serde_json::from_slice(data).map(|payload| AnthropicSseEvent::Error { payload })
            } else {
                serde_json::from_slice(data)
            }
        },
    );
    let stream = async_stream::try_stream! {
        let mut state = StreamState {
            reply: Reply::new(provider, model, options),
            blocks: BTreeMap::new(),
            hosted: BTreeMap::new(),
            budget: sse::StreamAccumulatorBudget::new(64 * 1024 * 1024, 1_048_576),
            saw_message_start: false,
            raw_event_count: 0,
            message_delta_count: 0,
            saw_non_empty_stop_reason: false,
        };
        let mut terminal_seen = false;
        while let Some(event) = events.next().await {
            let frame = event.map_err(|error| utils::json_stream_error(state.reply.provider.as_ref(), error))?;
            let sse::JsonEventPayload::Event(event) = frame.data else { break };
            state.raw_event_count = state.raw_event_count.saturating_add(1);
            let output = match event {
                AnthropicSseEvent::MessageStart { message } => {
                    if state.saw_message_start || !state.blocks.is_empty() {
                        Err(malformed(state.reply.provider.as_ref(), "Anthropic message_start is out of order"))?;
                    }
                    state.saw_message_start = true;
                    state.reply.update(*message)?;
                    None
                }
                AnthropicSseEvent::ContentBlockStart { index, content_block } => state.start(index, content_block)?,
                AnthropicSseEvent::ContentBlockDelta { index, delta } => state.delta(index, delta)?,
                AnthropicSseEvent::ContentBlockStop { index } => state.close(index)?,
                AnthropicSseEvent::MessageDelta { delta, update, message } => {
                    state.message_delta_count = state.message_delta_count.saturating_add(1);
                    if delta.has_non_empty_stop_reason()
                        || update.has_non_empty_stop_reason()
                        || message
                            .as_deref()
                            .is_some_and(MessageUpdate::has_non_empty_stop_reason)
                    {
                        state.saw_non_empty_stop_reason = true;
                    }
                    if let Some(message) = message {
                        state.reply.update(*message)?;
                    }
                    state.reply.update(*delta)?;
                    state.reply.update(*update)?;
                    None
                }
                AnthropicSseEvent::MessageStop { update, message } => {
                    if state.blocks.values().any(|block| !block.closed) {
                        Err(malformed(state.reply.provider.as_ref(), "Anthropic message_stop arrived with an open content block"))?;
                    }
                    if let Some(message) = message {
                        state.reply.update(*message)?;
                    }
                    state.reply.update(*update)?;
                    terminal_seen = true;
                    break;
                }
                AnthropicSseEvent::Error { payload } => {
                    let provider = state.reply.provider.as_ref();
                    let error = utils::chat_stream_error(provider, &payload)
                        .or_else(|| utils::chat_stream_error(provider, &serde_json::json!({
                            "type": "error", "error": payload,
                        })))
                        .expect("an explicit error event always classifies");
                    Err(error)?
                }
                AnthropicSseEvent::Other => None,
            };
            if let Some(output) = output {
                yield output;
            }
        }

        let provider = state.reply.provider.clone();
        utils::require_terminal_stream_event(provider.as_ref(), "Anthropic Messages", terminal_seen)?;
        if state.saw_message_start
            && !state.saw_non_empty_stop_reason
            && !state.reply.has_synthetic_output()
        {
            Err(malformed(
                provider.as_ref(),
                format!(
                    "Anthropic stream ended without stop_reason (message_delta_count={}, raw_event_count={})",
                    state.message_delta_count, state.raw_event_count
                ),
            ))?;
        }
        let model = state.reply.model.clone();
        let finish = state.reply.finish(state.blocks.into_values().map(|block| block.content))?;
        if let Some(delta) = finish.synthetic_output {
            yield CompletionStreamEvent::TextDelta { provider_id: provider.clone(), model: model.clone(), delta };
        }
        yield CompletionStreamEvent::Completed {
            provider_id: provider,
            model,
            finish_reason: finish.finish_reason,
            usage: finish.usage,
            provider_metadata: finish.metadata,
            end_turn: finish.end_turn,
        };
    };
    Box::pin(stream)
}

impl StreamState {
    fn charge(&mut self, bytes: usize) -> Result<(), ProviderError> {
        self.budget
            .charge(bytes, 1)
            .map_err(|error| utils::json_stream_error(self.reply.provider.as_ref(), error))
    }

    fn start(
        &mut self,
        index: usize,
        content: ContentBlock,
    ) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        self.charge(std::mem::size_of::<TrackedBlock>().saturating_add(block_bytes(&content)))?;
        let provider = &self.reply.provider;
        let model = &self.reply.model;
        let std::collections::btree_map::Entry::Vacant(slot) = self.blocks.entry(index) else {
            return Err(malformed(
                provider.as_ref(),
                format!("Anthropic content block {index} was started twice"),
            ));
        };
        let output = match &content {
            ContentBlock::Text { text, .. }
                if self.reply.options.synthetic_tool.is_none() && !text.is_empty() =>
            {
                Some(CompletionStreamEvent::TextDelta {
                    provider_id: provider.clone(),
                    model: model.clone(),
                    delta: text.clone(),
                })
            }
            ContentBlock::Thinking { thinking, .. }
                if self.reply.options.show_thinking && !thinking.is_empty() =>
            {
                Some(CompletionStreamEvent::ThinkingDelta {
                    provider_id: provider.clone(),
                    model: model.clone(),
                    delta: thinking.clone(),
                })
            }
            ContentBlock::ClientToolUse(tool) => {
                self.reply.check_client_tool(tool)?;
                self.reply.options.synthetic_tool.is_none().then(|| {
                    CompletionStreamEvent::ToolCallDelta {
                        provider_id: provider.clone(),
                        model: model.clone(),
                        stream_key: format!("idx:{index}"),
                        id: Some(tool.id.clone()),
                        name: Some(tool.name.clone()),
                        arguments_delta: String::new(),
                    }
                })
            }
            ContentBlock::ServerToolUse(tool) => {
                tool.validate_identity(provider.as_ref())?;
                None
            }
            ContentBlock::WebSearchToolResult(result) => {
                if result.tool_use_id.trim().is_empty() {
                    return Err(malformed(
                        provider.as_ref(),
                        "Anthropic web search result has no tool id",
                    ));
                }
                // A paused server call can finish in a later request. Open the
                // hosted operation in the round that contains its result.
                let id = result.tool_use_id.clone();
                Some(CompletionStreamEvent::ProviderNativeToolCallStarted {
                    provider_id: provider.clone(),
                    model: model.clone(),
                    stream_key: format!("hosted:{id}"),
                    invocation: self
                        .hosted
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(web_search_invocation),
                    id: Some(id),
                    title: "Web search".to_owned(),
                    raw: None,
                })
            }
            _ => None,
        };
        slot.insert(TrackedBlock {
            content,
            closed: false,
        });
        Ok(output)
    }

    fn delta(
        &mut self,
        index: usize,
        delta: ContentDelta,
    ) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        self.charge(delta_bytes(&delta))?;
        let provider = &self.reply.provider;
        let model = &self.reply.model;
        let content = open_block(&mut self.blocks, provider.as_ref(), index)?;
        match (&mut content.content, delta) {
            (ContentBlock::Text { text, .. }, ContentDelta::TextDelta { text: delta }) => {
                if self.reply.options.synthetic_tool.is_none() {
                    text.push_str(&delta);
                    if !delta.is_empty() {
                        return Ok(Some(CompletionStreamEvent::TextDelta {
                            provider_id: provider.clone(),
                            model: model.clone(),
                            delta,
                        }));
                    }
                }
            }
            (
                ContentBlock::Thinking { thinking, .. },
                ContentDelta::ThinkingDelta { thinking: delta },
            ) => {
                thinking.push_str(&delta);
                if self.reply.options.show_thinking && !delta.is_empty() {
                    return Ok(Some(CompletionStreamEvent::ThinkingDelta {
                        provider_id: provider.clone(),
                        model: model.clone(),
                        delta,
                    }));
                }
            }
            (
                ContentBlock::Thinking { signature, .. }
                | ContentBlock::Compaction { signature, .. },
                ContentDelta::SignatureDelta { signature: delta },
            ) => append_fragment(signature, delta),
            (ContentBlock::ClientToolUse(tool), ContentDelta::InputJsonDelta { partial_json }) => {
                tool.partial_json.push_str(&partial_json);
                if self.reply.options.synthetic_tool.is_none() && !partial_json.is_empty() {
                    return Ok(Some(CompletionStreamEvent::ToolCallDelta {
                        provider_id: provider.clone(),
                        model: model.clone(),
                        stream_key: format!("idx:{index}"),
                        id: None,
                        name: None,
                        arguments_delta: partial_json,
                    }));
                }
            }
            (ContentBlock::ServerToolUse(tool), ContentDelta::InputJsonDelta { partial_json }) => {
                tool.partial_json.push_str(&partial_json);
            }
            (ContentBlock::Text { citations, .. }, ContentDelta::CitationsDelta { citation }) => {
                citations.get_or_insert_with(Vec::new).push(citation);
            }
            (
                ContentBlock::Compaction {
                    content,
                    encrypted_content,
                    ..
                },
                ContentDelta::CompactionDelta {
                    content: next_content,
                    encrypted_content: next_encrypted,
                },
            ) => {
                if let Some(fragment) = next_content {
                    append_fragment(content, fragment);
                }
                if next_encrypted.is_some() {
                    *encrypted_content = next_encrypted;
                }
            }
            (ContentBlock::Other, _) | (_, ContentDelta::Other) => {}
            _ => {
                return Err(malformed(
                    provider.as_ref(),
                    format!("Anthropic delta does not match content block {index}"),
                ));
            }
        }
        Ok(None)
    }

    fn close(&mut self, index: usize) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        let provider = self.reply.provider.clone();
        let model = self.reply.model.clone();
        let block = open_block(&mut self.blocks, provider.as_ref(), index)?;
        block.closed = true;
        match &mut block.content {
            ContentBlock::ClientToolUse(tool) => {
                let arguments = self.reply.finish_client_tool(tool)?;
                Ok(
                    arguments.map(|arguments_json| CompletionStreamEvent::ToolCallSnapshot {
                        provider_id: provider,
                        model,
                        stream_key: format!("idx:{index}"),
                        id: Some(tool.id.clone()),
                        name: Some(tool.name.clone()),
                        arguments_json,
                        authoritative: true,
                    }),
                )
            }
            ContentBlock::ServerToolUse(tool) => {
                tool.finish_input(provider.as_ref())?;
                if tool.name == "web_search" {
                    self.hosted
                        .insert(tool.id.clone(), tool.invocation(provider.as_ref())?);
                }
                Ok(None)
            }
            ContentBlock::WebSearchToolResult(result) => {
                let invocation = self
                    .hosted
                    .remove(&result.tool_use_id)
                    .unwrap_or_else(web_search_invocation);
                Ok(Some(web_search_completed(
                    provider, model, invocation, result,
                )))
            }
            _ => Ok(None),
        }
    }
}

fn open_block<'a>(
    blocks: &'a mut BTreeMap<usize, TrackedBlock>,
    provider: &str,
    index: usize,
) -> Result<&'a mut TrackedBlock, ProviderError> {
    blocks
        .get_mut(&index)
        .filter(|block| !block.closed)
        .ok_or_else(|| {
            malformed(
                provider,
                format!("Anthropic content block {index} is not open"),
            )
        })
}

fn append_fragment(buffer: &mut Option<String>, fragment: String) {
    match buffer {
        Some(buffer) => buffer.push_str(&fragment),
        None => *buffer = Some(fragment),
    }
}

fn web_search_invocation() -> ToolInvocation {
    ToolInvocation::new("web_search", Default::default())
}

fn web_search_completed(
    provider_id: ProviderId,
    model: ModelId,
    invocation: ToolInvocation,
    result: &WebSearchToolResult,
) -> CompletionStreamEvent {
    let query = invocation
        .input
        .get("query")
        .and_then(|query| query.as_text())
        .map(ToOwned::to_owned);
    let results = result
        .content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let uri = item["url"].as_str()?;
            Some(ProviderNativeToolSearchResult {
                title: item["title"].as_str().unwrap_or(uri).to_owned(),
                uri: uri.to_owned(),
                snippet: item["cited_text"].as_str().map(ToOwned::to_owned),
                score: None,
            })
        })
        .collect::<Vec<_>>();
    let failure = (result.content["type"] == "web_search_tool_result_error").then(|| {
        use agena_failure::{
            Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
            RecoveryDirective, RetryDirective, UserPresentation,
        };
        Box::new(Failure::new(
            FailureCode::new("provider.tool_failed"),
            FailureCategory::DependencyUnavailable,
            FailureResponsibility::Dependency,
            RetryDirective::AfterUserAction,
            RecoveryDirective::Retry,
            FailureImpact::OperationFailed,
            UserPresentation::validated_with_context(
                "failure.provider.tool_failed",
                "Anthropic web search failed.",
            ),
        ))
    });
    let (summary, blocks) = if failure.is_some() {
        ("Web search failed".to_owned(), Vec::new())
    } else {
        (
            format!("{} results", results.len()),
            vec![ProviderNativeToolOutputBlock::SearchResults { query, results }],
        )
    };
    let id = result.tool_use_id.clone();
    CompletionStreamEvent::ProviderNativeToolCallCompleted {
        provider_id,
        model,
        stream_key: format!("hosted:{id}"),
        id: Some(id),
        invocation,
        title: "Web search".to_owned(),
        summary,
        failure,
        output_text: String::new(),
        blocks,
        details: ToolOutput::default(),
        raw: None,
    }
}

fn block_bytes(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text, citations } => text.len().saturating_add(
            citations
                .iter()
                .flatten()
                .map(json_bytes)
                .fold(0, usize::saturating_add),
        ),
        ContentBlock::Thinking {
            thinking,
            signature,
        } => thinking.len().saturating_add(text_len(signature)),
        ContentBlock::RedactedThinking { data } => data.len(),
        ContentBlock::ClientToolUse(tool) | ContentBlock::ServerToolUse(tool) => tool
            .id
            .len()
            .saturating_add(tool.name.len())
            .saturating_add(tool.input.as_ref().map_or(0, json_bytes))
            .saturating_add(tool.caller.as_ref().map_or(0, json_bytes)),
        ContentBlock::WebSearchToolResult(result) => result
            .tool_use_id
            .len()
            .saturating_add(json_bytes(&result.content))
            .saturating_add(result.caller.as_ref().map_or(0, json_bytes)),
        ContentBlock::Compaction {
            content,
            encrypted_content,
            signature,
            tool_changes,
        } => text_len(content)
            .saturating_add(text_len(encrypted_content))
            .saturating_add(text_len(signature))
            .saturating_add(
                tool_changes
                    .iter()
                    .flatten()
                    .map(json_bytes)
                    .fold(0, usize::saturating_add),
            ),
        ContentBlock::Other => 0,
    }
}

fn delta_bytes(delta: &ContentDelta) -> usize {
    match delta {
        ContentDelta::TextDelta { text } => text.len(),
        ContentDelta::ThinkingDelta { thinking } => thinking.len(),
        ContentDelta::SignatureDelta { signature } => signature.len(),
        ContentDelta::InputJsonDelta { partial_json } => partial_json.len(),
        ContentDelta::CitationsDelta { citation } => json_bytes(citation),
        ContentDelta::CompactionDelta {
            content,
            encrypted_content,
        } => text_len(content).saturating_add(text_len(encrypted_content)),
        ContentDelta::Other => 0,
    }
}

fn text_len(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

// Estimate retained JSON without allocating a serialized copy on the SSE path.
fn json_bytes(value: &Value) -> usize {
    let contents = match value {
        Value::String(value) => value.len(),
        Value::Array(values) => values.iter().map(json_bytes).fold(0, usize::saturating_add),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| key.len().saturating_add(json_bytes(value)))
            .fold(0, usize::saturating_add),
        _ => 0,
    };
    std::mem::size_of::<Value>().saturating_add(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn named_error_frames_classify_nested_and_flat_payloads() {
        use agena_provider::ProviderErrorKind;
        use serde_json::json;

        for (payload, kind, retryable) in [
            (
                json!({"error":{"type":"overloaded_error","message":"private detail"}}),
                ProviderErrorKind::Unavailable,
                true,
            ),
            (
                json!({"type":"rate_limit_error","message":"private detail"}),
                ProviderErrorKind::RateLimited,
                true,
            ),
            (
                json!({"type":"authentication_error","message":"private detail"}),
                ProviderErrorKind::Authentication,
                false,
            ),
        ] {
            let response = http::Response::new(format!("event: error\ndata: {payload}\n\n")).into();
            let mut events = messages_stream(
                response,
                ProviderId::new("anthropic"),
                ModelId::new("claude-test"),
                ResponseOptions {
                    show_thinking: true,
                    synthetic_tool: None,
                },
            );
            let error = events.next().await.unwrap().unwrap_err();
            assert_eq!(error.provider_error_kind(), Some(kind));
            assert_eq!(error.retryable(), retryable);
            assert!(!error.to_string().contains("private detail"));
            assert!(events.next().await.is_none());
        }
    }

    #[test]
    fn budget_counts_accumulated_thinking_and_tool_deltas() {
        use serde_json::json;
        for (block, fragment) in [
            (
                json!({"type":"thinking","thinking":""}),
                json!({"type":"thinking_delta","thinking":"abcd"}),
            ),
            (
                json!({"type":"tool_use","id":"t","name":"tools_call","input":{}}),
                json!({"type":"input_json_delta","partial_json":"abcd"}),
            ),
        ] {
            let content: ContentBlock = serde_json::from_value(block).unwrap();
            let limit = std::mem::size_of::<TrackedBlock>() + block_bytes(&content) + 7;
            let mut state = StreamState {
                reply: Reply::new(
                    ProviderId::new("anthropic"),
                    ModelId::new("fixture"),
                    ResponseOptions {
                        show_thinking: true,
                        synthetic_tool: None,
                    },
                ),
                blocks: BTreeMap::new(),
                hosted: BTreeMap::new(),
                budget: sse::StreamAccumulatorBudget::new(limit, 10),
                saw_message_start: false,
                raw_event_count: 0,
                message_delta_count: 0,
                saw_non_empty_stop_reason: false,
            };
            state.start(0, content).unwrap();
            state
                .delta(0, serde_json::from_value(fragment.clone()).unwrap())
                .unwrap();
            let error = state
                .delta(0, serde_json::from_value(fragment).unwrap())
                .unwrap_err();
            assert_eq!(
                error.provider_error_kind(),
                Some(agena_provider::ProviderErrorKind::MalformedResponse)
            );
            assert!(!error.retryable());
            assert!(error.to_string().contains("stream accumulator"));
        }
    }
}
