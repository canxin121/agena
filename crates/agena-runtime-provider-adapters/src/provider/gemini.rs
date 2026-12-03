use std::{
    collections::{BTreeMap, HashMap},
    pin::Pin,
};

use agena_domain::*;
use agena_provider::{
    CapabilityFamily, CompletionFinishReason, CompletionRequest, CompletionStreamEvent,
    GeminiFunctionCall, GeminiFunctionDeclaration, GeminiModelListResponse, GeminiStreamMode,
    ProviderHttpClientConfig, ProviderNativeToolKind, ProviderNativeToolRoute,
};
use agena_runtime_contracts::part::AttachmentItem;
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::StreamExt;
use serde_json::Value;

use crate::{
    ProviderError,
    provider::{CompletionResponse, ManagedCredential, ModelRuntime, sse, utils, wire_message},
};

mod gemini_adapter;
mod generate_response;
pub(super) mod protocol;

use generate_response::{GenerateProjection, GenerateResponse, OutputPart};
use protocol::GoogleHttpRequest;

const PROVIDER_ID: &str = "google";
const ADAPTER_KIND: &str = "gemini";
const GEMINI_FINAL_PART_SIGNATURE_KEY: &str = "$final_part";

#[derive(Clone)]
/// Adapter for Gemini.
pub struct GeminiAdapter {
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    protocol_path: String,
    capability_family: CapabilityFamily,
    models_url: Option<String>,
    default_model: ModelId,
    auth_mode: GeminiAuthMode,
    extra_headers: HashMap<String, String>,
    stream_mode: GeminiStreamMode,
    realtime_ws_url: Option<String>,
    live_timeouts: ProviderHttpClientConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GeminiAuthMode {
    QueryParameter {
        name: String,
    },
    Header {
        name: String,
        scheme: Option<String>,
    },
}

#[derive(Clone)]
/// Options for the Gemini adapter.
pub struct GeminiAdapterOptions {
    pub auth_header: Option<(String, Option<String>)>,
    pub protocol_path: String,
    pub capability_family: CapabilityFamily,
    pub models_url: Option<String>,
    pub auth_query_parameter: Option<String>,
    pub extra_headers: HashMap<String, String>,
    pub stream_mode: GeminiStreamMode,
    pub realtime_ws_url: Option<String>,
}

impl Default for GeminiAdapterOptions {
    fn default() -> Self {
        Self {
            auth_header: None,
            protocol_path: String::new(),
            capability_family: CapabilityFamily::Gemini,
            models_url: None,
            auth_query_parameter: None,
            extra_headers: HashMap::new(),
            stream_mode: GeminiStreamMode::Sse,
            realtime_ws_url: None,
        }
    }
}

#[async_trait]
impl ModelRuntime for GeminiAdapter {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<agena_provider::CapabilityFamily> {
        Some(self.capability_family)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        _model: &ModelId,
        attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        Self::validate_attachments(attachments)
    }

    fn validate_provider_native_tools_request(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        self.validate_live_tools(request)?;
        validate_gemini_tools(request)
    }

    fn prompt_cache_shape(&self, _model: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        let mut fields = vec![
            ("auth_scope", self.api_key.prompt_cache_scope()),
            ("base_url", self.base_url.clone()),
            ("default_model", self.default_model.to_string()),
            ("auth_transport", self.auth_transport_key().to_owned()),
            ("stream_mode", self.stream_mode_key().to_owned()),
            (
                "extra_headers",
                agena_provider::PromptCacheShape::json_field_value(
                    &utils::prompt_cache_header_entries(&self.extra_headers),
                ),
            ),
        ];
        match &self.auth_mode {
            GeminiAuthMode::QueryParameter { name } => {
                fields.push(("auth_query_param", name.clone()));
            }
            GeminiAuthMode::Header { name, scheme } => {
                fields.push(("auth_header", name.clone()));
                if let Some(scheme) = scheme.as_deref() {
                    fields.push(("auth_scheme", scheme.to_owned()));
                }
            }
        }
        if let Some(realtime_ws_url) = self.realtime_ws_url.as_deref() {
            fields.push(("realtime_ws_url", realtime_ws_url.to_owned()));
        }
        Some(agena_provider::PromptCacheShape::from_fields(
            PROVIDER_ID,
            fields,
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        if let Some(models) = crate::provider::authenticated::plugin_models(
            &self.api_key,
            ADAPTER_KIND,
            &self.base_url,
            &self.protocol_path,
        )
        .await?
        {
            return Ok(models);
        }
        let mut next = None;
        let mut pagination = None;
        let headers = utils::configured_request_headers(&self.extra_headers);
        let method = match self.stream_mode {
            GeminiStreamMode::Sse => "generateContent",
            GeminiStreamMode::RealtimeWebSocket => "bidiGenerateContent",
        };
        let mut models = Vec::new();
        loop {
            let mut sent_endpoint = String::new();
            let response = GoogleHttpRequest {
                provider: PROVIDER_ID,
                adapter: ADAPTER_KIND,
                operation: "list_models",
                model: self.default_model.as_ref(),
                headers: &headers,
                body: None,
                sse: false,
            }
            .send(
                &self.client,
                &self.api_key,
                &self.auth_mode,
                |endpoint_override| {
                    sent_endpoint = super::model_pagination::continuation(
                        self.list_models_endpoint(endpoint_override)?,
                        next.as_deref(),
                    )?;
                    Ok(sent_endpoint.clone())
                },
            )
            .await?;
            let pagination = match &mut pagination {
                Some(pagination) => pagination,
                entry => entry.insert(super::model_pagination::ModelPagination::new(
                    &sent_endpoint,
                )?),
            };
            let mut page: Value = utils::parse_json_response_logged(
                PROVIDER_ID,
                ADAPTER_KIND,
                "list_models",
                response,
            )
            .await?;
            next = pagination.next_page(&mut page)?;
            let payload: GeminiModelListResponse =
                utils::parse_json_value(PROVIDER_ID, "model list response", page)?;
            models.extend(payload.models.into_iter().filter_map(|model| {
                if !protocol::supports_model_method(&model, &[method]) {
                    return None;
                }
                let metadata = model.metadata();
                let id = ModelId::new(model.name.trim_start_matches("models/"));
                let capabilities = self.model_capabilities(&id);
                Some(Model {
                    provider_id: ProviderId::new(PROVIDER_ID),
                    adapter_id: None,
                    id,
                    catalog_model_id: None,
                    display_name: model.display_name,
                    native_compaction: true,
                    capabilities,
                    metadata,
                    thinking_modes: Vec::new(),
                    speed_modes: BTreeMap::new(),
                })
            }));
            if next.is_none() {
                break;
            }
        }
        Ok(models)
    }

    #[tracing::instrument(skip_all, fields(provider = "gemini", model = %request.model))]
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let model = request.model.clone();
        if self.uses_live(&request) {
            let stream = self
                .complete_stream_with_realtime_ws(request, model.clone())
                .await?;
            return utils::aggregate_stream(PROVIDER_ID, model, stream).await;
        }

        let (body, headers) = self.prepare_generate_request(request).await?;
        let response = self
            .send_generate_request(&model, &body, &headers, false)
            .await?;
        let response: GenerateResponse = utils::parse_json_response_logged(
            PROVIDER_ID,
            ADAPTER_KIND,
            "complete.generate_content",
            response,
        )
        .await?;

        let mut projection = GenerateProjection::default();
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls = Vec::new();
        for part in projection.project(response, model.as_ref())? {
            match part {
                OutputPart::Text(delta) => text.push_str(&delta),
                OutputPart::Thought(delta) => reasoning.push_str(&delta),
                OutputPart::Call(call) => tool_calls.push(call),
            }
        }
        if !projection.blocked
            && matches!(
                projection.finish_reason,
                None | Some(CompletionFinishReason::Stop)
            )
            && text.is_empty()
            && reasoning.is_empty()
            && tool_calls.is_empty()
        {
            let stream = self
                .stream_generate_request(model.clone(), &body, &headers)
                .await?;
            return utils::aggregate_stream(PROVIDER_ID, model, stream).await;
        }
        let finish_reason = CompletionFinishReason::normalize_with_tool_calls(
            projection.finish_reason,
            !tool_calls.is_empty(),
        );
        let (usage, provider_metadata) = projection.output.finish()?;
        Ok(CompletionResponse {
            provider_id: ProviderId::new(PROVIDER_ID),
            model,
            text,
            reasoning_text: (!reasoning.is_empty()).then_some(reasoning),
            finish_reason,
            tool_calls,
            usage,
            provider_metadata,
        })
    }

    #[tracing::instrument(skip_all, fields(provider = "gemini", model = %request.model))]
    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<GeminiCompletionStream, ProviderError> {
        let model = request.model.clone();
        if self.uses_live(&request) {
            return self.complete_stream_with_realtime_ws(request, model).await;
        }
        let (body, headers) = self.prepare_generate_request(request).await?;
        self.stream_generate_request(model, &body, &headers).await
    }
}

type GeminiCompletionStream =
    Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>;

impl GeminiAdapter {
    async fn send_generate_request(
        &self,
        model: &ModelId,
        body: &utils::PreparedJsonBody,
        headers: &BTreeMap<String, String>,
        sse: bool,
    ) -> Result<reqwest::Response, ProviderError> {
        GoogleHttpRequest {
            provider: PROVIDER_ID,
            adapter: ADAPTER_KIND,
            operation: if sse {
                "complete_stream.generate_content"
            } else {
                "complete.generate_content"
            },
            model: model.as_ref(),
            headers,
            body: Some(body),
            sse,
        }
        .send(
            &self.client,
            &self.api_key,
            &self.auth_mode,
            |endpoint_override| self.generate_endpoint(model.as_ref(), sse, endpoint_override),
        )
        .await
    }

    async fn stream_generate_request(
        &self,
        model: ModelId,
        body: &utils::PreparedJsonBody,
        headers: &BTreeMap<String, String>,
    ) -> Result<GeminiCompletionStream, ProviderError> {
        let response = self
            .send_generate_request(&model, body, headers, true)
            .await?;
        const OPERATION: &str = "complete_stream.generate_content";
        utils::adapter_log_http_response_open(
            PROVIDER_ID,
            ADAPTER_KIND,
            OPERATION,
            response.status(),
            response.headers(),
        );
        let mut events = sse::typed_json_events::<GenerateResponse>(
            response,
            Some(sse::StreamTrace {
                provider_id: PROVIDER_ID.to_owned(),
                adapter_kind: ADAPTER_KIND.to_owned(),
                operation: OPERATION.to_owned(),
            }),
        );
        Ok(Box::pin(async_stream::try_stream! {
            let provider_id = ProviderId::new(PROVIDER_ID);
            let mut projection = GenerateProjection::default();
            while let Some(frame) = events.next().await {
                let frame = frame.map_err(|error| utils::json_stream_error(PROVIDER_ID, error))?;
                let sse::JsonEventPayload::Event(response) = frame.data else { break };
                for part in projection.project(response, model.as_ref())? {
                    yield part.stream_event(&provider_id, &model);
                }
            }
            utils::require_terminal_stream_event(
                PROVIDER_ID, "Gemini generateContent", projection.finish_reason.is_some(),
            )?;
            let finish_reason = CompletionFinishReason::normalize_with_tool_calls(
                projection.finish_reason, projection.output.saw_tool_calls(),
            );
            let (usage, provider_metadata) = projection.output.finish()?;
            yield CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason,
                usage,
                provider_metadata,
                end_turn: None,
            };
        }))
    }
}

fn gemini_tool_response_name(tool_name: &str) -> String {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        "tool_result".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn gemini_tool_call_arguments_json(
    call: &GeminiFunctionCall,
    protocol: &str,
) -> Result<String, ProviderError> {
    if call.name.trim().is_empty() {
        return Err(ProviderError::Provider(format!(
            "gemini {protocol} response returned functionCall without name"
        )));
    }
    if call.args.is_null() {
        return Ok("{}".to_owned());
    }
    if !call.args.is_object() {
        return Err(ProviderError::Provider(format!(
            "gemini {protocol} response returned non-object functionCall.args for `{}`",
            call.name
        )));
    }
    serde_json::to_string(&call.args).map_err(|error| {
        ProviderError::Provider(format!(
            "gemini {protocol} response returned invalid functionCall.args for `{}`: {error}",
            call.name
        ))
    })
}

fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn parse_json_or_object(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return serde_json::Value::Object(Default::default());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(value @ serde_json::Value::Object(_)) => value,
        Ok(other) => {
            tracing::debug!(
                value_kind = %json_value_kind(&other),
                "Gemini object-only compatibility field contained non-object JSON; using an empty object"
            );
            serde_json::Value::Object(Default::default())
        }
        Err(error) => {
            tracing::debug!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "Gemini object-only compatibility field was not valid JSON",
                    &error,
                ),
                input_bytes = trimmed.len(),
                "using an empty object for a malformed Gemini compatibility field"
            );
            serde_json::Value::Object(Default::default())
        }
    }
}

/// Wrap non-JSON tool output in `{ "output": "<text>" }` because Gemini's
/// `functionResponse.response` field must be a JSON object.
fn parse_json_or_string_object(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return serde_json::Value::Object(Default::default());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(value @ serde_json::Value::Object(_)) => value,
        Ok(other) => serde_json::json!({ "output": other }),
        Err(error) => {
            tracing::debug!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "Gemini tool output was plain text rather than JSON",
                    &error,
                ),
                output_bytes = raw.len(),
                "wrapping Gemini tool output in an object"
            );
            serde_json::json!({ "output": raw })
        }
    }
}

fn gemini_hosted_tool(
    request: &CompletionRequest,
    tool: ProviderNativeToolKind,
    route: ProviderNativeToolRoute,
) -> Result<
    (
        &'static str,
        Option<u32>,
        Option<&serde_json::Map<String, Value>>,
    ),
    ProviderError,
> {
    if route != ProviderNativeToolRoute::ProviderHosted {
        return Err(ProviderError::Config(format!(
            "gemini provider-native tool `{}` only supports `provider_hosted` routes in the current runtime",
            tool.config_key()
        )));
    }
    let hosted = &request.provider_native_tools.hosted;
    let (key, max_urls, options) = match tool {
        ProviderNativeToolKind::WebSearch => {
            let config = &hosted.web_search;
            if !config.allowed_domains.is_empty()
                || !config.blocked_domains.is_empty()
                || config.freshness.is_some()
                || !config.user_location.is_empty()
                || config.max_results.is_some()
                || config.search_context_size.is_some()
            {
                return Err(ProviderError::Config(
                    "gemini provider-native tool `web_search` currently only supports `provider_options`; other hosted web_search fields are not implemented for Gemini".to_owned(),
                ));
            }
            ("googleSearch", None, config.provider_options.as_ref())
        }
        ProviderNativeToolKind::UrlContext => (
            "urlContext",
            hosted.url_context.max_urls,
            hosted.url_context.provider_options.as_ref(),
        ),
        ProviderNativeToolKind::CodeExecution => {
            let config = &hosted.code_execution;
            if !config.container.is_empty() {
                return Err(ProviderError::Config(
                    "gemini provider-native tool `code_execution` does not support `hosted.code_execution.container`; use `provider_options` for Gemini-specific overrides instead".to_owned(),
                ));
            }
            ("codeExecution", None, config.provider_options.as_ref())
        }
        other => {
            return Err(ProviderError::Config(format!(
                "gemini provider-native tool `{}` is not supported by the current runtime",
                other.config_key()
            )));
        }
    };
    let options = options
        .map(|options| {
            options.as_object().ok_or_else(|| {
                ProviderError::Config(format!(
                    "gemini provider-native tool `{}` provider_options must be a JSON object",
                    tool.config_key(),
                ))
            })
        })
        .transpose()?;
    Ok((key, max_urls, options))
}

fn validate_gemini_tools(request: &CompletionRequest) -> Result<(), ProviderError> {
    let bindings = request.provider_native_tools.bindings();
    if !bindings.is_empty() && !request.tool_api_functions.is_empty() {
        return Err(ProviderError::Config(
            "Gemini provider-hosted tools cannot be combined with function tools in the current API; remove plugin tools or disable provider-hosted tools for this model".to_owned(),
        ));
    }
    for binding in bindings {
        gemini_hosted_tool(request, binding.tool, binding.route)?;
    }
    Ok(())
}

fn build_gemini_tools(request: &CompletionRequest) -> Result<Option<Vec<Value>>, ProviderError> {
    validate_gemini_tools(request)?;
    if !request.tool_api_functions.is_empty() {
        let declarations = request
            .tool_api_functions
            .iter()
            .cloned()
            .map(|tool| GeminiFunctionDeclaration {
                name: tool.name,
                description: tool.description,
                parameters_json_schema: Some(tool.input_schema),
            })
            .collect::<Vec<_>>();
        return Ok(Some(vec![
            serde_json::json!({ "functionDeclarations": declarations }),
        ]));
    }

    let mut tools = Vec::new();
    for binding in request.provider_native_tools.bindings() {
        let (key, max_urls, options) = gemini_hosted_tool(request, binding.tool, binding.route)?;
        let inner = max_urls.map_or_else(
            || serde_json::json!({}),
            |max| serde_json::json!({ "maxUrls": max }),
        );
        let mut tool = serde_json::Map::from_iter([(key.to_owned(), inner)]);
        if let Some(options) = options {
            tool.extend(options.clone());
        }
        tools.push(Value::Object(tool));
    }
    Ok((!tools.is_empty()).then_some(tools))
}

#[cfg(test)]
mod tests;
