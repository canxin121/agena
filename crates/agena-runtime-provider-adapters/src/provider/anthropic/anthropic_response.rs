use agena_domain::{PromptTokenUsageSnapshot, ProviderId, StructuredObject, ToolInvocation};
use agena_provider::{
    AnthropicUsage, CompletionFinishReason, CompletionToolCall, CompletionUsage, ProviderErrorKind,
    map_anthropic_usage, merge_anthropic_usage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{CompletionResponse, ModelId, ProviderError};

pub(super) struct ResponseOptions {
    pub show_thinking: bool,
    pub synthetic_tool: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct MessagesResponse {
    #[serde(flatten)]
    message: MessageUpdate,
    #[serde(default)]
    content: Vec<ContentBlock>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct MessageUpdate {
    model: Option<String>,
    stop_reason: Option<String>,
    stop_sequence: Option<String>,
    context_management: Option<Value>,
    pub usage: Option<AnthropicUsage>,
}

impl MessageUpdate {
    pub(super) fn has_non_empty_stop_reason(&self) -> bool {
        self.stop_reason
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ContentBlock {
    Text {
        #[serde(default)]
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        citations: Option<Vec<Value>>,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    #[serde(rename = "tool_use")]
    ClientToolUse(ToolUse),
    ServerToolUse(ToolUse),
    WebSearchToolResult(WebSearchToolResult),
    Compaction {
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_changes: Option<Vec<Value>>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ToolUse {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<Value>,
    #[serde(skip)]
    pub partial_json: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct WebSearchToolResult {
    pub tool_use_id: String,
    pub content: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<Value>,
}

impl ToolUse {
    pub(super) fn validate_identity(&self, provider: &str) -> Result<(), ProviderError> {
        if self.id.trim().is_empty() || self.name.trim().is_empty() {
            return Err(malformed(
                provider,
                "Anthropic tool block is missing a tool id or name",
            ));
        }
        Ok(())
    }

    pub(super) fn finish_input(&mut self, provider: &str) -> Result<String, ProviderError> {
        let mut arguments = std::mem::take(&mut self.partial_json);
        let input = if !arguments.is_empty() {
            parse_tool_input(provider, &arguments)?
        } else {
            match self.input.take() {
                Some(Value::String(encoded)) => {
                    let input = parse_tool_input(provider, &encoded)?;
                    arguments = encoded;
                    input
                }
                Some(input) if input.is_object() => {
                    arguments = input.to_string();
                    input
                }
                None | Some(Value::Null) => {
                    arguments = "{}".to_owned();
                    json!({})
                }
                _ => {
                    return Err(malformed(
                        provider,
                        "Anthropic tool input must be a JSON object",
                    ));
                }
            }
        };
        self.input = Some(input);
        Ok(arguments)
    }

    pub(super) fn invocation(&self, provider: &str) -> Result<ToolInvocation, ProviderError> {
        let input = self
            .input
            .clone()
            .map(StructuredObject::try_from)
            .transpose()
            .map_err(|_| {
                malformed(
                    provider,
                    "Anthropic hosted tool input must be a JSON object",
                )
            })?
            .unwrap_or_default();
        Ok(ToolInvocation::new(self.name.clone(), input))
    }
}

fn parse_tool_input(provider: &str, arguments: &str) -> Result<Value, ProviderError> {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| malformed(provider, "Anthropic tool input must be a JSON object"))
}

pub(super) struct Reply {
    pub provider: ProviderId,
    pub model: ModelId,
    pub options: ResponseOptions,
    stop_reason: Option<String>,
    stop_sequence: Option<String>,
    context_management: Option<Value>,
    usage: Option<AnthropicUsage>,
    serving_model: Option<String>,
    synthetic_output: Option<String>,
    saw_client_tool: bool,
}

pub(super) struct ReplyFinish {
    pub finish_reason: Option<CompletionFinishReason>,
    pub end_turn: Option<bool>,
    pub usage: Option<CompletionUsage>,
    pub metadata: Option<Value>,
    pub synthetic_output: Option<String>,
}

impl Reply {
    pub(super) fn new(provider: ProviderId, model: ModelId, options: ResponseOptions) -> Self {
        Self {
            provider,
            model,
            options,
            stop_reason: None,
            stop_sequence: None,
            context_management: None,
            usage: None,
            serving_model: None,
            synthetic_output: None,
            saw_client_tool: false,
        }
    }

    pub(super) fn update(&mut self, update: MessageUpdate) -> Result<(), ProviderError> {
        if let Some(model) = update.model {
            self.model = ModelId::try_new(model).map_err(|_| {
                malformed(
                    self.provider.as_ref(),
                    "Anthropic response has a blank model id",
                )
            })?;
            self.serving_model = Some(self.model.to_string());
        }
        if let Some(reason) = update
            .stop_reason
            .filter(|reason| !reason.trim().is_empty())
        {
            self.stop_reason = Some(reason);
        }
        if update.stop_sequence.is_some() {
            self.stop_sequence = update.stop_sequence;
        }
        if update.context_management.is_some() {
            self.context_management = update.context_management;
        }
        if let Some(usage) = update.usage {
            self.usage = Some(merge_anthropic_usage(self.usage.take(), usage));
        }
        Ok(())
    }


    pub(super) fn check_client_tool(&self, tool: &ToolUse) -> Result<(), ProviderError> {
        tool.validate_identity(self.provider.as_ref())?;
        if self
            .options
            .synthetic_tool
            .as_ref()
            .is_some_and(|name| &tool.name != name)
        {
            return Err(malformed(
                self.provider.as_ref(),
                "Anthropic returned an unexpected tool for JSON schema output",
            ));
        }
        Ok(())
    }

    pub(super) fn finish_client_tool(
        &mut self,
        tool: &mut ToolUse,
    ) -> Result<Option<String>, ProviderError> {
        self.check_client_tool(tool)?;
        let arguments = tool.finish_input(self.provider.as_ref())?;
        if self.options.synthetic_tool.is_some() {
            if self.synthetic_output.is_some() {
                return Err(malformed(
                    self.provider.as_ref(),
                    "Anthropic returned multiple JSON schema tool calls",
                ));
            }
            self.synthetic_output = Some(arguments);
            Ok(None)
        } else {
            self.saw_client_tool = true;
            Ok(Some(arguments))
        }
    }

    pub(super) fn has_synthetic_output(&self) -> bool {
        self.synthetic_output.is_some()
    }

    pub(super) fn finish(
        self,
        content: impl IntoIterator<Item = ContentBlock>,
    ) -> Result<ReplyFinish, ProviderError> {
        use CompletionFinishReason as Reason;
        let finish_reason = match self.stop_reason.as_deref() {
            Some("stop_sequence") => Some(Reason::Stop),
            Some("compaction") => Some(Reason::PauseTurn),
            Some("tool_use") | None if self.synthetic_output.is_some() => Some(Reason::Stop),
            reason => Reason::normalize_with_tool_calls(
                Reason::from_provider(reason),
                self.saw_client_tool,
            ),
        };
        if self.options.synthetic_tool.is_some()
            && self.synthetic_output.is_none()
            && matches!(finish_reason, None | Some(Reason::Stop | Reason::ToolCalls))
        {
            return Err(malformed(
                self.provider.as_ref(),
                "Anthropic JSON schema response is missing its tool output",
            ));
        }
        let end_turn = match finish_reason {
            Some(Reason::ToolCalls | Reason::PauseTurn) => Some(false),
            Some(
                Reason::Stop
                | Reason::Refusal
                | Reason::Length
                | Reason::ContextWindowExceeded
                | Reason::ContentFilter,
            ) => Some(true),
            _ => None,
        };

        let mut replay = Vec::new();
        let mut citations = Vec::new();
        for block in content {
            if self.options.synthetic_tool.is_some()
                && matches!(
                    block,
                    ContentBlock::Text { .. } | ContentBlock::ClientToolUse(_)
                )
            {
                continue;
            }
            if let ContentBlock::Text {
                citations: Some(items),
                ..
            } = &block
            {
                citations.extend(items.iter().cloned());
            }
            if !matches!(block, ContentBlock::Other) {
                let block = serde_json::to_value(block)?;
                if replayable_block(&block) {
                    replay.push(block);
                }
            }
        }

        let mut metadata = Map::new();
        if !replay.is_empty() {
            // This existing provider state field is persisted per assistant
            // round. Store content in wire order so the signed blocks retain
            // their original positions among text and tool calls.
            metadata.insert("anthropic_thinking_blocks".to_owned(), Value::Array(replay));
        }
        if !citations.is_empty() {
            metadata.insert("citations".to_owned(), Value::Array(citations));
        }
        if let Some(stop_sequence) = self.stop_sequence {
            metadata.insert("stop_sequence".to_owned(), Value::String(stop_sequence));
        }
        if let Some(context) = self.context_management {
            metadata.insert("context_management".to_owned(), context);
        }
        if let Some(model) = self.serving_model {
            metadata.insert("serving_model".to_owned(), Value::String(model));
        }
        Ok(ReplyFinish {
            finish_reason,
            end_turn,
            usage: self.usage.map(account_usage),
            metadata: (!metadata.is_empty()).then_some(Value::Object(metadata)),
            synthetic_output: self.synthetic_output,
        })
    }
}

pub(super) fn normalize_response(
    response: MessagesResponse,
    provider: ProviderId,
    model: ModelId,
    options: ResponseOptions,
) -> Result<CompletionResponse, ProviderError> {
    let mut reply = Reply::new(provider, model, options);
    if response.message.model.is_none() {
        return Err(malformed(
            reply.provider.as_ref(),
            "Anthropic response is missing its model id",
        ));
    }
    reply.update(response.message)?;
    let mut content = response.content;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    for block in &mut content {
        match block {
            ContentBlock::Text { text: delta, .. } if reply.options.synthetic_tool.is_none() => {
                text.push_str(delta)
            }
            ContentBlock::Thinking { thinking, .. } if reply.options.show_thinking => {
                reasoning.push_str(thinking);
            }
            ContentBlock::ClientToolUse(tool) => {
                if let Some(arguments_json) = reply.finish_client_tool(tool)? {
                    tool_calls.push(CompletionToolCall::Function {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        arguments_json,
                    });
                }
            }
            ContentBlock::ServerToolUse(tool) => {
                tool.validate_identity(reply.provider.as_ref())?;
                tool.finish_input(reply.provider.as_ref())?;
            }
            _ => {}
        }
    }
    let provider_id = reply.provider.clone();
    let model = reply.model.clone();
    let mut finish = reply.finish(content)?;
    if let Some(end_turn) = finish.end_turn {
        finish.metadata.get_or_insert_with(|| json!({}))["end_turn"] = Value::Bool(end_turn);
    }
    Ok(CompletionResponse {
        provider_id,
        model,
        text: finish.synthetic_output.unwrap_or(text),
        reasoning_text: (!reasoning.is_empty()).then_some(reasoning),
        finish_reason: finish.finish_reason,
        tool_calls,
        usage: finish.usage,
        provider_metadata: finish.metadata,
    })
}

pub(super) fn replayable_block(block: &Value) -> bool {
    let nonblank = |key| {
        block
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };
    match block["type"].as_str() {
        Some("text") => block["text"].as_str().is_some_and(|text| !text.is_empty()),
        Some("thinking") => nonblank("signature") && block["thinking"].is_string(),
        Some("redacted_thinking") => nonblank("data"),
        Some("tool_use" | "server_tool_use") => {
            nonblank("id") && nonblank("name") && block["input"].is_object()
        }
        Some("web_search_tool_result") => nonblank("tool_use_id") && block.get("content").is_some(),
        Some("compaction") => nonblank("content") || nonblank("encrypted_content"),
        _ => false,
    }
}

fn account_usage(mut usage: AnthropicUsage) -> CompletionUsage {
    let iterations = usage.iterations.take().unwrap_or_default();
    let top_level = [
        usage.input_tokens.is_some(),
        usage.output_tokens.is_some(),
        usage.cache_creation_input_tokens.is_some() || usage.cache_creation.is_some(),
        usage.cache_read_input_tokens.is_some(),
    ];
    let mut mapped = map_anthropic_usage(usage);
    if iterations.is_empty() {
        return mapped;
    }

    // Top-level counters already include all sampling iterations. Compaction
    // is billed separately. Context occupancy uses the last sampling pass.
    let last_message = iterations
        .iter()
        .rev()
        .find(|iteration| iteration.kind.as_deref() == Some("message"));
    let current = mapped.request_usage_snapshot();
    mapped.request_usage = Some(last_message.map_or(current.clone(), |last| {
        PromptTokenUsageSnapshot {
            input_tokens: last.input_tokens.unwrap_or(current.input_tokens),
            output_tokens: last.output_tokens.unwrap_or(
                current
                    .output_tokens
                    .saturating_add(current.reasoning_tokens),
            ),
            reasoning_tokens: 0,
            cache_write_tokens: last
                .cache_creation_input_tokens
                .unwrap_or(current.cache_write_tokens),
            cache_read_tokens: last
                .cache_read_input_tokens
                .unwrap_or(current.cache_read_tokens),
        }
    }));

    for iteration in iterations {
        let compaction = iteration.kind.as_deref() == Some("compaction");
        for ((counter, reported), tokens) in [
            &mut mapped.input_tokens,
            &mut mapped.output_tokens,
            &mut mapped.cache_write_tokens,
            &mut mapped.cache_read_tokens,
        ]
        .into_iter()
        .zip(top_level)
        .zip([
            iteration.input_tokens,
            iteration.output_tokens,
            iteration.cache_creation_input_tokens,
            iteration.cache_read_input_tokens,
        ]) {
            if compaction || !reported {
                *counter = counter.saturating_add(tokens.unwrap_or_default());
            }
        }
    }
    if !top_level[1] {
        mapped.output_tokens = mapped.output_tokens.saturating_sub(mapped.reasoning_tokens);
    }
    mapped
}

pub(super) fn malformed(provider: &str, message: impl Into<String>) -> ProviderError {
    ProviderError::classified(
        provider,
        ProviderErrorKind::MalformedResponse,
        message,
        true,
    )
}
