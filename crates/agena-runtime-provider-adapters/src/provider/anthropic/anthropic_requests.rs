use agena_domain::{AttachmentItem, AttachmentKind, AttachmentSource, Role};
use agena_provider::{
    AnthropicMessagesRequest, AnthropicOutputFormat, AnthropicTextBlock, CompletionInputRun,
    CompletionInputToolResultStatus, CompletionRequest, ProviderHostedWebSearchConfig,
    ProviderNativeToolKind, ProviderNativeToolRoute, ResponseFormat,
    anthropic_model_rejects_sampling, anthropic_thinking_parts, anthropic_wire_tool_name,
    normalize_anthropic_model_id,
};
use agena_runtime_provider::provider::media_input::{self, MediaProtocol};
use serde_json::{Value, json};

use super::{
    AnthropicAdapter, AnthropicProfile, BTreeMap, COMPACTION_BETA, COMPACTION_EDIT,
    EXTENDED_CACHE_TTL_BETA, FILE_API_BETA, FIRST_PARTY_ANTHROPIC_HOSTS, ModelId, ProviderError,
    STRUCTURED_OUTPUTS_BETA,
    anthropic_cache::apply_cache_breakpoints,
    anthropic_response::{ResponseOptions, replayable_block},
    anthropic_setup::{add_beta_tokens, has_beta},
    utils,
    wire_message::{self, WirePart},
};

pub(super) struct PreparedMessages {
    pub model: ModelId,
    pub headers: BTreeMap<String, String>,
    pub body: utils::PreparedJsonBody,
    pub response: ResponseOptions,
}

struct Message {
    role: &'static str,
    content: Vec<Value>,
}

impl AnthropicAdapter {
    pub(super) fn build_messages_request(
        &self,
        mut request: CompletionRequest,
        stream: bool,
    ) -> Result<PreparedMessages, ProviderError> {
        let model = ModelId::try_new(normalize_anthropic_model_id(request.model.as_ref()))
            .map_err(|_| ProviderError::Config("invalid Anthropic request model".to_owned()))?;
        let mut headers = self.request_headers(&mut request);
        let max_tokens = request.max_output_tokens.unwrap_or(4096);
        let thinking =
            anthropic_thinking_parts(model.as_ref(), request.thinking.as_ref(), max_tokens);
        let system = request
            .system
            .take()
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .map(AnthropicTextBlock::text)
            .collect::<Vec<_>>();

        let tools = self.tools(&request)?;
        let mut body = utils::serialize_request_body_with_patch(
            &AnthropicMessagesRequest {
                model: model.to_string(),
                max_tokens,
                system: (!system.is_empty()).then_some(system),
                // Install the projected messages below. Their native references
                // and opaque replay blocks carry provider-specific fields.
                messages: Vec::new(),
                tools: (!tools.is_empty()).then_some(tools),
                tool_choice: None,
                temperature: request.temperature,
                stream: stream.then_some(true),
                thinking: thinking.thinking,
                output_config: thinking.output_config,
                stop_sequences: request.stop_sequences,
                top_p: request.top_p,
                top_k: request.top_k,
                context_management: has_beta(&headers, COMPACTION_BETA)
                    .then(|| json!({"edits":[{"type": COMPACTION_EDIT}]})),
            },
            &request.request_override.body_patch,
        )?;
        let effective_thinking = body.get("thinking");
        let thinking_type = effective_thinking.and_then(|thinking| thinking["type"].as_str());
        let thinking_enabled = matches!(thinking_type, Some("adaptive" | "enabled"));
        let show_thinking = thinking_type != Some("disabled")
            && effective_thinking.and_then(|thinking| thinking["display"].as_str())
                != Some("omitted");
        let object = body.as_object_mut().ok_or_else(|| {
            ProviderError::Internal("Anthropic Messages request must be an object".to_owned())
        })?;
        if thinking_enabled || anthropic_model_rejects_sampling(model.as_ref()) {
            for parameter in ["temperature", "top_p", "top_k"] {
                object.remove(parameter);
            }
        }

        let synthetic_tool = match request.response_format {
            Some(ResponseFormat::JsonSchema { name, schema, .. }) => {
                if self
                    .effective_capabilities(&model)
                    .structured_output
                    .is_supported()
                {
                    let output_config = object.entry("output_config").or_insert_with(|| json!({}));
                    let output_config = output_config.as_object_mut().ok_or_else(|| {
                        ProviderError::Config(
                            "Anthropic output_config must be an object".to_owned(),
                        )
                    })?;
                    output_config.insert(
                        "format".to_owned(),
                        serde_json::to_value(AnthropicOutputFormat {
                            kind: "json_schema",
                            schema,
                        })?,
                    );
                    add_beta_tokens(&mut headers, STRUCTURED_OUTPUTS_BETA);
                    None
                } else if !thinking_enabled && self.supports_schema_tool(&model) {
                    add_structured_output_tool(object, &name, schema)?;
                    Some(name)
                } else {
                    return Err(ProviderError::Config(format!(
                        "Anthropic model `{model}` does not support JSON schema output with this route and thinking configuration"
                    )));
                }
            }
            _ => None,
        };

        let compaction = body
            .pointer("/context_management/edits")
            .and_then(Value::as_array)
            .is_some_and(|edits| edits.iter().any(|edit| edit["type"] == COMPACTION_EDIT));
        if compaction {
            add_beta_tokens(&mut headers, COMPACTION_BETA);
        }
        let messages = self.project_messages(&request.turns, compaction);
        body["messages"] = Value::Array(
            messages
                .into_iter()
                .map(|message| {
                    Value::Object(serde_json::Map::from_iter([
                        ("role".to_owned(), Value::String(message.role.to_owned())),
                        ("content".to_owned(), Value::Array(message.content)),
                    ]))
                })
                .collect(),
        );
        if let Some(name) = self
            .rules
            .vision_header
            .as_deref()
            .or((self.profile == AnthropicProfile::GithubCopilot)
                .then_some("copilot-vision-request"))
        {
            let name = name.to_ascii_lowercase();
            headers.remove(&name);
            if has_image(&body["messages"]) {
                headers.insert(name, "true".to_owned());
            }
        }

        if body_uses_file_source(&body) {
            add_beta_tokens(&mut headers, FILE_API_BETA);
        }
        if apply_cache_breakpoints(&mut body) {
            add_beta_tokens(&mut headers, EXTENDED_CACHE_TTL_BETA);
        }
        Ok(PreparedMessages {
            model,
            headers,
            body: utils::prepare_request_body_sync(&body, &BTreeMap::new())?,
            response: ResponseOptions {
                show_thinking,
                synthetic_tool,
            },
        })
    }

    fn project_messages(&self, turns: &[CompletionInputRun], compaction: bool) -> Vec<Message> {
        let mut messages = Vec::new();
        for run in turns {
            match run.role {
                Role::System => {
                    if let Some(text) =
                        crate::provider::format_inline_system_reminder(&run.as_text_lossy())
                    {
                        push_message(&mut messages, "user", vec![text_block(text)]);
                    }
                }
                Role::Assistant => {
                    let mut assistant = Vec::new();
                    let mut results = Vec::new();
                    // The session supplies provider state only for this route.
                    // Legacy rounds stored just thinking blocks in this field.
                    let saved = &run.provider_state.anthropic_thinking_blocks;
                    let ordered_text = saved
                        .iter()
                        .any(|block| block["type"] == "text" && replayable_block(block));
                    let mut saved_calls = std::collections::HashSet::new();
                    for block in saved {
                        if replayable_block(block) && (block["type"] != "compaction" || compaction)
                        {
                            if block["type"] == "tool_use"
                                && let Some(id) = block["id"].as_str()
                            {
                                saved_calls.insert(id);
                            }
                            assistant.push(block.clone());
                        }
                    }

                    for part in wire_message::project(run) {
                        match part {
                            WirePart::ToolResult {
                                tool_call_id,
                                output_json,
                                status,
                                attachments,
                                ..
                            } if !tool_call_id.trim().is_empty() => {
                                results.push(self.tool_result(
                                    tool_call_id,
                                    output_json,
                                    status,
                                    attachments,
                                ));
                            }
                            WirePart::ToolResult { output_json, .. } => {
                                if !output_json.trim().is_empty() {
                                    assistant.push(text_block(output_json));
                                }
                            }
                            WirePart::Text { .. } if ordered_text => {}
                            WirePart::ToolCall { ref id, .. }
                                if saved_calls.contains(id.as_str()) => {}
                            part => assistant.extend(self.project_part(part)),
                        }
                    }
                    push_message(&mut messages, "assistant", assistant);
                    push_message(&mut messages, "user", results);
                }
                Role::User | Role::Tool => {
                    let content = wire_message::project(run)
                        .into_iter()
                        .filter_map(|part| self.project_part(part))
                        .collect();
                    push_message(&mut messages, "user", content);
                }
            }
        }

        for message in messages.iter_mut().filter(|message| message.role == "user") {
            if message
                .content
                .iter()
                .any(|block| block["type"] == "tool_result")
            {
                let (mut results, mut rest): (Vec<Value>, Vec<Value>) =
                    std::mem::take(&mut message.content)
                        .into_iter()
                        .partition(|block| block["type"] == "tool_result");
                results.append(&mut rest);
                message.content = results;
            }
        }
        messages
    }

    fn project_part(&self, part: WirePart) -> Option<Value> {
        match part {
            WirePart::Text { text } | WirePart::SystemMessage { text } => {
                (!text.trim().is_empty()).then(|| text_block(text))
            }
            WirePart::Reasoning { .. } => None,
            WirePart::Attachment { item } => Some(self.attachment_block(item)),
            WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => {
                let input: Value = serde_json::from_str::<Value>(&arguments_json)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                Some(
                    json!({"type":"tool_use","id":id,"name":anthropic_wire_tool_name(function.function_name()),"input":input}),
                )
            }
            WirePart::ToolResult {
                tool_call_id,
                output_json,
                status,
                attachments,
                ..
            } => (!tool_call_id.trim().is_empty())
                .then(|| self.tool_result(tool_call_id, output_json, status, attachments)),
        }
    }

    fn tool_result(
        &self,
        id: String,
        output: String,
        status: CompletionInputToolResultStatus,
        attachments: Vec<AttachmentItem>,
    ) -> Value {
        let content = if attachments.is_empty() {
            Value::String(output)
        } else {
            Value::Array(
                (!output.trim().is_empty())
                    .then(|| text_block(output))
                    .into_iter()
                    .chain(
                        attachments
                            .into_iter()
                            .map(|item| self.attachment_block(item)),
                    )
                    .collect(),
            )
        };
        let mut result = wire_block(
            "tool_result",
            [("tool_use_id", Value::String(id)), ("content", content)],
        );
        if matches!(
            status,
            CompletionInputToolResultStatus::Failed | CompletionInputToolResultStatus::Cancelled
        ) {
            result["is_error"] = Value::Bool(true);
        }
        result
    }

    fn attachment_block(&self, mut item: AttachmentItem) -> Value {
        if let Some(kind) = native_media_block(item.kind) {
            let source = match &mut item.source {
                AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. }
                    if !data.trim().is_empty() =>
                {
                    let media_type = wire_message::normalized_mime(&item.mime).into_owned();
                    let data = std::mem::take(data);
                    let data = if data.len() == data.trim().len() { data } else { data.trim().to_owned() };
                    Some(wire_block("base64", [("media_type", Value::String(media_type)), ("data", Value::String(data))]))
                }
                AttachmentSource::DataUrl { .. } => wire_message::base64_with_mime_ref(&item)
                    .map(|(media_type, data)| json!({"type":"base64","media_type":media_type,"data":data})),
                _ if !self.inline_only() => match media_reference(&item) {
                    Some(MediaReference::Url(url)) => Some(json!({"type":"url","url":url})),
                    Some(MediaReference::FileId(id)) => Some(json!({"type":"file","file_id":id})),
                    None => None,
                },
                _ => None,
            };
            if let Some(source) = source {
                return wire_block(kind, [("source", source)]);
            }
        }
        text_block(
            wire_message::attachment_text(&item).unwrap_or_else(|| wire_message::hint_text(&item)),
        )
    }

    pub(super) fn validate_media(&self, items: &[AttachmentItem]) -> Result<(), ProviderError> {
        let protocol = MediaProtocol::Anthropic;
        if self.inline_only()
            || !items.iter().any(|item| {
                matches!(
                    item.source,
                    AttachmentSource::Url { .. } | AttachmentSource::FileId { .. }
                )
            })
        {
            return media_input::validate(protocol, items);
        }

        // Native references have zero inline cost. Validate the other items
        // through the shared port and retain its aggregate Anthropic budget.
        const INLINE_LIMIT: usize = 31_000_000;
        let mut inline_bytes = 0usize;
        for item in items {
            if media_reference(item).is_some() {
                continue;
            }
            media_input::validate(protocol, std::slice::from_ref(item))?;
            let bytes = match &item.source {
                AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. } => {
                    data.trim().len()
                }
                AttachmentSource::DataUrl { url } => url.trim().len(),
                _ => 0,
            };
            inline_bytes = inline_bytes.saturating_add(bytes);
        }
        if inline_bytes > INLINE_LIMIT {
            return Err(ProviderError::MediaBudgetExceeded {
                protocol: "Anthropic",
                limit: INLINE_LIMIT,
            });
        }
        Ok(())
    }

    pub(super) fn is_bundled_base_url(base_url: &str) -> bool {
        url::Url::parse(base_url).ok().is_some_and(|url| {
            url.host_str()
                .is_some_and(|host| FIRST_PARTY_ANTHROPIC_HOSTS.contains(&host))
        })
    }

    pub(super) fn supports_eager_input_streaming(&self) -> bool {
        self.rules
            .eager_tool_streaming
            .or(self.eager_input_streaming_override)
            .unwrap_or_else(|| {
                self.profile == AnthropicProfile::Standard
                    && Self::is_bundled_base_url(
                        self.messages_url.as_deref().unwrap_or(&self.base_url),
                    )
            })
    }

    pub(super) fn validate_native_tools(request: &CompletionRequest) -> Result<(), ProviderError> {
        Self::web_search_config(request).map(|_| ())
    }

    fn web_search_config(
        request: &CompletionRequest,
    ) -> Result<Option<&ProviderHostedWebSearchConfig>, ProviderError> {
        let mut web_search = None;
        for binding in request.provider_native_tools.bindings() {
            if binding.route != ProviderNativeToolRoute::ProviderHosted {
                return Err(ProviderError::Config(format!(
                    "anthropic provider-native tool `{}` only supports `provider_hosted` routes in the current runtime",
                    binding.tool.config_key()
                )));
            }
            if binding.tool != ProviderNativeToolKind::WebSearch {
                return Err(ProviderError::Config(format!(
                    "anthropic provider-native tool `{}` is not supported by the current runtime",
                    binding.tool.config_key()
                )));
            }
            let config = &request.provider_native_tools.hosted.web_search;
            if config.freshness.is_some()
                || config.max_results.is_some()
                || config.search_context_size.is_some()
            {
                return Err(ProviderError::Config(
                    "anthropic provider-native tool `web_search` only supports domain filters, user_location, and provider_options in the current runtime".to_owned(),
                ));
            }
            if !config.allowed_domains.is_empty() && !config.blocked_domains.is_empty() {
                return Err(ProviderError::Config(
                    "anthropic provider-native tool `web_search` cannot set both `allowed_domains` and `blocked_domains` in the same request".to_owned(),
                ));
            }
            if config
                .provider_options
                .as_ref()
                .is_some_and(|options| !options.is_object())
            {
                return Err(ProviderError::Config(
                    "anthropic provider-native tool `web_search` provider_options must be a JSON object".to_owned(),
                ));
            }
            web_search = Some(config);
        }
        Ok(web_search)
    }

    fn tools(&self, request: &CompletionRequest) -> Result<Vec<Value>, ProviderError> {
        let web_search = Self::web_search_config(request)?;
        let eager = self.supports_eager_input_streaming();
        let mut tools = request
            .tool_api_functions
            .iter()
            .map(|tool| {
                let mut wire = json!({
                    "name": anthropic_wire_tool_name(&tool.name),
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                });
                if eager {
                    wire["eager_input_streaming"] = Value::Bool(true);
                }
                wire
            })
            .collect::<Vec<_>>();

        if let Some(config) = web_search {
            let mut tool = serde_json::Map::from_iter([
                ("type".to_owned(), json!("web_search_20250305")),
                ("name".to_owned(), json!("web_search")),
            ]);
            for (key, domains) in [
                ("allowed_domains", &config.allowed_domains),
                ("blocked_domains", &config.blocked_domains),
            ] {
                if !domains.is_empty() {
                    tool.insert(key.to_owned(), json!(domains));
                }
            }
            if !config.user_location.is_empty() {
                let mut location =
                    serde_json::Map::from_iter([("type".to_owned(), json!("approximate"))]);
                for (key, field) in [
                    ("country", &config.user_location.country),
                    ("region", &config.user_location.region),
                    ("city", &config.user_location.city),
                    ("timezone", &config.user_location.timezone),
                ] {
                    if let Some(value) = field {
                        location.insert(key.to_owned(), json!(value));
                    }
                }
                tool.insert("user_location".to_owned(), Value::Object(location));
            }
            if let Some(extra) = config.provider_options.as_ref().and_then(Value::as_object) {
                tool.extend(extra.clone());
            }
            tools.push(Value::Object(tool));
        }

        Ok(tools)
    }
}

fn add_structured_output_tool(
    body: &mut serde_json::Map<String, Value>,
    name: &str,
    schema: Value,
) -> Result<(), ProviderError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ProviderError::Config(
            "invalid Anthropic JSON schema tool name".to_owned(),
        ));
    }
    let tools = body.entry("tools").or_insert_with(|| json!([]));
    let tools = tools
        .as_array_mut()
        .ok_or_else(|| ProviderError::Config("Anthropic tools must be an array".to_owned()))?;
    if tools.iter().any(|tool| tool["name"] == name) {
        return Err(ProviderError::Config(
            "Anthropic JSON schema name conflicts with a tool name".to_owned(),
        ));
    }
    tools.push(json!({
        "name": name,
        "description": "Return the requested JSON object.",
        "input_schema": schema,
    }));
    body.insert("tool_choice".to_owned(), json!({"type":"tool","name":name}));
    Ok(())
}

fn push_message(messages: &mut Vec<Message>, role: &'static str, mut content: Vec<Value>) {
    if content.is_empty() {
        return;
    }
    if let Some(message) = messages.last_mut().filter(|message| message.role == role) {
        message.content.append(&mut content);
    } else {
        messages.push(Message { role, content });
    }
}

fn text_block(text: String) -> Value {
    wire_block("text", [("text", Value::String(text))])
}

fn wire_block(kind: &str, fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .chain([("type".to_owned(), Value::String(kind.to_owned()))])
            .collect(),
    )
}

fn has_image(messages: &Value) -> bool {
    messages
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .any(|block| {
            block["type"] == "image"
                || (block["type"] == "tool_result"
                    && block["content"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item["type"] == "image")))
        })
}

enum MediaReference<'a> {
    Url(&'a str),
    FileId(&'a str),
}

fn native_media_block(kind: AttachmentKind) -> Option<&'static str> {
    match kind {
        AttachmentKind::Image => Some("image"),
        AttachmentKind::Pdf => Some("document"),
        _ => None,
    }
}

fn media_reference(item: &AttachmentItem) -> Option<MediaReference<'_>> {
    let mime = wire_message::normalized_mime(&item.mime);
    match item.kind {
        AttachmentKind::Image
            if matches!(
                mime.as_ref(),
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ) && item.width.is_none_or(|width| width <= 8000)
                && item.height.is_none_or(|height| height <= 8000) => {}
        AttachmentKind::Pdf if mime == "application/pdf" => {}
        _ => return None,
    }
    match &item.source {
        AttachmentSource::Url { url } => {
            let value = url.trim();
            let parsed = url::Url::parse(value).ok()?;
            (matches!(parsed.scheme(), "http" | "https")
                && parsed.host().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none())
            .then_some(MediaReference::Url(value))
        }
        AttachmentSource::FileId { file_id } => {
            let id = file_id.trim();
            (!id.is_empty()).then_some(MediaReference::FileId(id))
        }
        _ => None,
    }
}

fn body_uses_file_source(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            (object.get("type").and_then(Value::as_str) == Some("file")
                && object.get("file_id").and_then(Value::as_str).is_some())
                || object.values().any(body_uses_file_source)
        }
        Value::Array(items) => items.iter().any(body_uses_file_source),
        _ => false,
    }
}
