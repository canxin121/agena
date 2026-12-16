use std::collections::BTreeMap;

use crate::provider::authenticated::{self, KeyPlacement};
use agena_domain::{AGENA_USER_AGENT, AttachmentKind, AttachmentSource, ThinkingRequest};
use agena_provider::{
    AuthResolveReason, CompletionFinishReason, GeminiContent, GeminiFileData,
    GeminiFunctionResponsePart, GeminiGenerateRequest, GeminiGenerationConfig, GeminiInstruction,
    GeminiLiveClientContent, GeminiLiveConversationRequest, GeminiLiveSetup, GeminiPart,
    GeminiSafetySetting, GeminiThinkingConfig, GeminiUsageMetadata, ProviderErrorKind,
    ResponseFormat, gemini_thinking_config,
};
use agena_runtime_provider::ResolvedAuthMaterial;
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    net::TcpStream,
    time::{Instant, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{self, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use url::Url;

use super::generate_response::{GeminiOutput, replay_model_parts};
use super::protocol::{
    GoogleRpcError, classify_google_rpc_error, google_header_map, normalize_google_base_url,
    set_query_parameter, valid_file_uri, valid_media_mime,
};
use super::{
    AttachmentItem, CompletionRequest, CompletionStreamEvent, GEMINI_FINAL_PART_SIGNATURE_KEY,
    GeminiAdapter, GeminiAdapterOptions, GeminiAuthMode, GeminiCompletionStream, GeminiStreamMode,
    HashMap, ManagedCredential, ModelId, PROVIDER_ID, ProviderError, ProviderHttpClientConfig,
    ProviderId, Role, build_gemini_tools, gemini_tool_response_name, parse_json_or_object,
    parse_json_or_string_object, utils, wire_message,
};

type LiveSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const LIVE_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const LIVE_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const GEMINI_INLINE_MEDIA_BUDGET: usize = 19_000_000;

impl GeminiAdapter {
    pub fn new_managed_with_options(
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: GeminiAdapterOptions,
    ) -> Self {
        let default_model = ModelId::new(default_model);
        let user_agent = reqwest::header::USER_AGENT.as_str();
        let mut extra_headers = options.extra_headers;
        utils::ensure_header_case_insensitive(&mut extra_headers, user_agent, || {
            AGENA_USER_AGENT.to_owned()
        });
        let auth_mode = if let Some(name) = options.auth_query_parameter {
            GeminiAuthMode::QueryParameter { name }
        } else if let Some((name, scheme)) = options.auth_header {
            GeminiAuthMode::Header { name, scheme }
        } else {
            GeminiAuthMode::Header {
                name: "x-goog-api-key".to_owned(),
                scheme: None,
            }
        };
        Self {
            client,
            api_key,
            base_url: normalize_google_base_url(base_url.into()),
            protocol_path: options.protocol_path,
            capability_family: options.capability_family,
            models_url: options.models_url,
            default_model,
            auth_mode,
            extra_headers,
            stream_mode: options.stream_mode,
            realtime_ws_url: options
                .realtime_ws_url
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            live_timeouts: ProviderHttpClientConfig::default(),
        }
    }

    /// Use the transport timeout policy supplied when constructing the HTTP client.
    pub fn with_live_timeout_policy(mut self, policy: ProviderHttpClientConfig) -> Self {
        self.live_timeouts = policy;
        self
    }

    pub(super) fn list_models_endpoint(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<String, ProviderError> {
        if endpoint_override.is_none()
            && let Some(endpoint) = &self.models_url
        {
            return Ok(endpoint.clone());
        }
        let base =
            authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
        utils::append_provider_url_path(&base, "models")
    }

    pub(super) fn generate_endpoint(
        &self,
        model: &str,
        sse: bool,
        endpoint_override: Option<&str>,
    ) -> Result<String, ProviderError> {
        let action = if sse {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let model = model.strip_prefix("models/").unwrap_or(model);
        let base =
            authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
        let endpoint = utils::append_provider_url_path(&base, &format!("models/{model}:{action}"))?;
        if !sse {
            return Ok(endpoint);
        }
        let mut endpoint = Url::parse(&endpoint)
            .map_err(|_| ProviderError::Config("invalid Gemini streaming endpoint".into()))?;
        set_query_parameter(&mut endpoint, "alt", "sse");
        Ok(endpoint.into())
    }

    pub(super) fn auth_transport_key(&self) -> &'static str {
        match self.auth_mode {
            GeminiAuthMode::QueryParameter { .. } => "query_parameter",
            GeminiAuthMode::Header { .. } => "header",
        }
    }

    pub(super) fn stream_mode_key(&self) -> &'static str {
        match self.stream_mode {
            GeminiStreamMode::Sse => "sse",
            GeminiStreamMode::RealtimeWebSocket => "realtime_websocket",
        }
    }

    pub(super) fn completion_request_headers(
        &self,
        request: &CompletionRequest,
    ) -> HashMap<String, String> {
        utils::merged_request_headers(&self.extra_headers, &request.request_override.headers)
    }

    fn request_system_and_contents(
        request: &CompletionRequest,
    ) -> Result<(Vec<String>, Vec<GeminiContent>), ProviderError> {
        let mut system_chunks = Vec::new();
        if let Some(system) = request
            .system
            .as_ref()
            .filter(|text| !text.trim().is_empty())
        {
            system_chunks.push(system.clone());
        }

        let native_tool_media = request
            .model
            .as_ref()
            .trim_start_matches("models/")
            .starts_with("gemini-3");
        let mut contents = Vec::new();
        let mut pending_tool_media = Vec::new();
        for run in &request.turns {
            let projected = wire_message::project(run);
            match run.role {
                Role::System => {
                    flush_tool_media(&mut contents, &mut pending_tool_media);
                    if let Some(text) =
                        crate::provider::format_inline_system_reminder(&run.as_text_lossy())
                    {
                        push_system_text(&mut contents, text);
                    }
                }
                Role::Assistant => {
                    flush_tool_media(&mut contents, &mut pending_tool_media);
                    let signatures = &run.provider_state.gemini_thought_signatures;
                    let parts = if let Some(parts) = replay_model_parts(signatures, &projected) {
                        parts
                    } else {
                        legacy_model_parts(signatures, &projected)?
                    };
                    if !parts.is_empty() {
                        push_model_content(&mut contents, parts);
                    }
                    for part in projected {
                        if let wire_message::WirePart::ToolResult {
                            tool_call_id,
                            function,
                            output_json,
                            attachments,
                            ..
                        } = part
                        {
                            push_tool_result(
                                &mut contents,
                                &mut pending_tool_media,
                                &tool_call_id,
                                function.function_name(),
                                &output_json,
                                &attachments,
                                native_tool_media,
                            )?;
                        }
                    }
                }
                _ => {
                    let mut ordinary = Vec::new();
                    for part in projected {
                        match part {
                            wire_message::WirePart::ToolResult {
                                tool_call_id,
                                function,
                                output_json,
                                attachments,
                                ..
                            } => {
                                if !ordinary.is_empty() {
                                    flush_tool_media(&mut contents, &mut pending_tool_media);
                                    push_user_content(&mut contents, std::mem::take(&mut ordinary));
                                }
                                push_tool_result(
                                    &mut contents,
                                    &mut pending_tool_media,
                                    &tool_call_id,
                                    function.function_name(),
                                    &output_json,
                                    &attachments,
                                    native_tool_media,
                                )?;
                            }
                            part if run.role == Role::User => {
                                if let Some(part) = ordinary_part(&part, false)? {
                                    ordinary.push(part);
                                }
                            }
                            _ => {}
                        }
                    }
                    if !ordinary.is_empty() {
                        flush_tool_media(&mut contents, &mut pending_tool_media);
                        push_user_content(&mut contents, ordinary);
                    }
                }
            }
        }
        flush_tool_media(&mut contents, &mut pending_tool_media);
        Ok((system_chunks, contents))
    }

    pub(super) async fn prepare_generate_request(
        &self,
        mut request: CompletionRequest,
    ) -> Result<(utils::PreparedJsonBody, BTreeMap<String, String>), ProviderError> {
        let adapter = self.clone();
        utils::prepare_request_with(move || {
            let (system_chunks, contents) = Self::request_system_and_contents(&request)?;
            validate_candidate_count(request.request_override.body_patch.get("generationConfig"))?;
            validate_candidate_count(request.request_override.body_patch.get("generation_config"))?;
            let safety_settings = take_safety_settings(&mut request.request_override.body_patch)?;
            let body = GeminiGenerateRequest {
                system_instruction: system_instruction(system_chunks),
                contents,
                generation_config: generation_config(&request, false),
                tools: build_gemini_tools(&request)?,
                tool_config: None,
                safety_settings,
            };
            let body =
                utils::prepare_request_body_sync(&body, &request.request_override.body_patch)?;
            let headers =
                utils::configured_request_headers(&adapter.completion_request_headers(&request));
            Ok((body, headers))
        })
        .await
    }

    pub(super) fn uses_live(&self, request: &CompletionRequest) -> bool {
        self.stream_mode == GeminiStreamMode::RealtimeWebSocket
            && !request.turns.iter().any(|turn| {
                turn.parts.iter().any(|part| {
                    matches!(part, agena_provider::CompletionInputPart::ToolResult { .. })
                })
            })
    }

    pub(super) fn validate_live_tools(
        &self,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        if self.uses_live(request) {
            validate_live_tools(request)?;
        }
        Ok(())
    }

    pub(super) fn validate_attachments(items: &[AttachmentItem]) -> Result<(), ProviderError> {
        use agena_runtime_provider::provider::media_input::{self, MediaProtocol};
        let is_remote = |item: &AttachmentItem| {
            matches!(
                item.source,
                AttachmentSource::Url { .. } | AttachmentSource::FileId { .. }
            )
        };
        if !items.iter().any(is_remote) {
            return media_input::validate(MediaProtocol::Gemini, items);
        }
        // Reuse the inline media checks without copying the encoded attachments.
        for inline in items.split(is_remote) {
            media_input::validate(MediaProtocol::Gemini, inline)?;
        }
        let mut inline_total = 0usize;
        for item in items {
            match &item.source {
                AttachmentSource::Url { .. } | AttachmentSource::FileId { .. } => {
                    validated_file_uri(item)?;
                }
                AttachmentSource::Base64 { data } | AttachmentSource::ProviderData { data, .. } => {
                    inline_total = inline_total.saturating_add(data.trim().len());
                }
                AttachmentSource::DataUrl { url } => {
                    inline_total = inline_total.saturating_add(url.trim().len());
                }
                _ => {}
            }
        }
        if inline_total > GEMINI_INLINE_MEDIA_BUDGET {
            return Err(ProviderError::MediaBudgetExceeded {
                protocol: "Gemini",
                limit: GEMINI_INLINE_MEDIA_BUDGET,
            });
        }
        Ok(())
    }

    fn realtime_ws_endpoint(&self, endpoint_override: Option<&str>) -> Result<Url, ProviderError> {
        let mut endpoint = if let Some(ws_url) = self
            .realtime_ws_url
            .as_ref()
            .filter(|_| endpoint_override.is_none())
        {
            Url::parse(ws_url).map_err(|err| {
                ProviderError::Config(format!("gemini realtime websocket url is invalid: {err}"))
            })?
        } else {
            let base =
                authenticated::routed_base(&self.base_url, &self.protocol_path, endpoint_override)?;
            let mut url = Url::parse(&base).map_err(|err| {
                ProviderError::Config(format!("gemini base url is invalid: {err}"))
            })?;
            let (prefix, version) = url.path().trim_end_matches('/').rsplit_once('/')
                .filter(|(_, version)| version.starts_with('v'))
                .ok_or_else(|| ProviderError::Config(
                    "gemini realtime websocket endpoint could not be derived from base_url; configure `realtime_ws_url` explicitly".to_owned(),
                ))?;
            let realtime_path = format!(
                "{prefix}/ws/google.ai.generativelanguage.{version}.GenerativeService.BidiGenerateContent",
            );
            url.set_path(&realtime_path);
            url
        };

        match endpoint.scheme() {
            "http" => endpoint.set_scheme("ws").map_err(|_| {
                ProviderError::Config("gemini realtime websocket url is invalid".to_owned())
            })?,
            "https" => endpoint.set_scheme("wss").map_err(|_| {
                ProviderError::Config("gemini realtime websocket url is invalid".to_owned())
            })?,
            "ws" | "wss" => {}
            other => {
                return Err(ProviderError::Config(format!(
                    "gemini realtime websocket url has unsupported scheme `{other}`"
                )));
            }
        }
        if endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return Err(ProviderError::Config(
                "invalid Gemini Live websocket origin".to_owned(),
            ));
        }
        endpoint.set_fragment(None);
        Ok(endpoint)
    }

    async fn realtime_handshake_request(
        &self,
        mut auth: ResolvedAuthMaterial,
        request_headers: &BTreeMap<String, String>,
        mut force_sign: bool,
    ) -> Result<(http::Request<()>, ResolvedAuthMaterial), ProviderError> {
        for _ in 0..3 {
            let request = self
                .build_live_handshake(auth.clone(), request_headers, force_sign)
                .await?;
            force_sign = false;
            if self.api_key.supports_request_signing() && self.api_key.credential_id().is_some() {
                let current = self
                    .api_key
                    .resolve_auth(false, AuthResolveReason::Initial)
                    .await?;
                if current.credential_version != auth.credential_version {
                    auth = current;
                    continue;
                }
            }
            return Ok((request, auth));
        }
        Err(ProviderError::Provider(
            "credential changed repeatedly while signing the Gemini Live handshake".into(),
        ))
    }

    async fn build_live_handshake(
        &self,
        mut auth: ResolvedAuthMaterial,
        request_headers: &BTreeMap<String, String>,
        force_sign: bool,
    ) -> Result<http::Request<()>, ProviderError> {
        let mut endpoint = self.realtime_ws_endpoint(auth.endpoint_override.as_deref())?;
        let generic = authenticated::is_generic_key(self.api_key.method_id());
        if generic {
            let first_party_key = self.api_key.method_id().as_ref() == agena_provider::CORE_API_KEY
                && matches!(&self.auth_mode, GeminiAuthMode::Header { name, scheme }
                    if name.eq_ignore_ascii_case("x-goog-api-key") && scheme.is_none())
                && endpoint.host_str() == Some("generativelanguage.googleapis.com");
            let placement = if first_party_key {
                KeyPlacement::Query("key")
            } else {
                self.auth_mode.key_placement()
            };
            placement.apply(&mut auth);
        }
        authenticated::apply_query(&mut endpoint, &auth.query_params);
        let mut request = endpoint.as_str().into_client_request().map_err(|_| {
            ProviderError::Config("invalid Gemini Live websocket handshake URL".into())
        })?;
        let name = self.auth_mode.header_name()?;
        let protected: Vec<_> = auth
            .headers
            .keys()
            .map(String::as_str)
            .chain(name.as_ref().map(http::HeaderName::as_str))
            .collect();
        let headers = utils::resolved_request_headers_with_protected_async(
            PROVIDER_ID,
            request_headers.clone(),
            &protected,
        )
        .await?;
        request
            .headers_mut()
            .extend(google_header_map(&headers, name.as_ref())?);
        authenticated::insert_auth_headers(request.headers_mut(), auth.headers)?;

        authenticated::apply_signature(
            &self.api_key,
            "GET",
            endpoint.as_str(),
            request.headers_mut(),
            &[],
            force_sign,
        )
        .await?;
        Ok(request)
    }

    async fn connect_live(
        &self,
        handshake: http::Request<()>,
        model: &ModelId,
        deadline: Instant,
    ) -> Result<LiveSocket, ProviderError> {
        let config = WebSocketConfig::default()
            .max_frame_size(Some(LIVE_MAX_FRAME_BYTES))
            .max_message_size(Some(LIVE_MAX_MESSAGE_BYTES));
        let result = timeout_at(
            deadline,
            connect_async_with_config(handshake, Some(config), false),
        )
        .await
        .map_err(|_| live_timeout("connect"))?;
        match result {
            Ok((socket, _)) => Ok(socket),
            Err(tungstenite::Error::Http(response)) => {
                let body = response
                    .body()
                    .as_deref()
                    .and_then(|body| std::str::from_utf8(body).ok())
                    .unwrap_or_default();
                Err(classify_google_rpc_error(
                    PROVIDER_ID,
                    model.as_ref(),
                    response.status(),
                    response.headers(),
                    body,
                ))
            }
            Err(error) => Err(live_socket_error("connect", &error)),
        }
    }

    pub(super) async fn complete_stream_with_realtime_ws(
        &self,
        mut request: CompletionRequest,
        model: ModelId,
    ) -> Result<GeminiCompletionStream, ProviderError> {
        validate_live_tools(&request)?;
        let adapter = self.clone();
        let (setup, client_content, request_headers) = utils::prepare_request_with(move || {
            let (system_chunks, contents) = Self::request_system_and_contents(&request)?;
            let headers = adapter.completion_request_headers(&request);
            let mut patch = std::mem::take(&mut request.request_override.body_patch);
            let setup_patch = patch.get_mut("setup").and_then(Value::as_object_mut);
            let safety_settings = if let Some(setup_patch) = setup_patch {
                let value = setup_patch
                    .remove("safetySettings")
                    .or_else(|| setup_patch.remove("safety_settings"));
                parse_safety_settings(value)?
            } else {
                Vec::new()
            };
            let model = request.model.as_ref();
            let live_request = GeminiLiveConversationRequest {
                setup: GeminiLiveSetup {
                    model: format!("models/{}", model.trim_start_matches("models/")),
                    generation_config: generation_config(&request, true),
                    system_instruction: system_instruction(system_chunks),
                    tools: build_gemini_tools(&request)?,
                    safety_settings,
                },
                client_content: GeminiLiveClientContent {
                    turns: contents,
                    turn_complete: Some(true),
                },
            };
            let live_json = utils::serialize_request_body_with_patch(&live_request, &patch)?;
            let setup = live_json
                .get("setup")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ProviderError::Config(
                        "gemini realtime request requires a `setup` object".to_owned(),
                    )
                })?;
            let setup_model = setup.get("model").and_then(Value::as_str).unwrap_or(model);
            validate_live_setup(setup, setup_model)?;
            let client_content = live_json
                .get("clientContent")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ProviderError::Config(
                        "gemini realtime request requires a `clientContent` object".to_owned(),
                    )
                })?;
            let setup = serde_json::to_string(&BTreeMap::from([("setup", setup)]))?;
            let client_content =
                serde_json::to_string(&BTreeMap::from([("clientContent", client_content)]))?;
            Ok((
                setup,
                client_content,
                utils::configured_request_headers(&headers),
            ))
        })
        .await?;

        let timeouts = self.live_timeouts;
        let request_deadline = Instant::now()
            .checked_add(timeouts.timeout)
            .ok_or_else(|| {
                ProviderError::Config(
                    "Gemini Live request timeout exceeds the clock range".to_owned(),
                )
            })?;
        let phase_deadline = move || {
            let now = Instant::now();
            now + timeouts
                .connect_timeout
                .min(request_deadline.saturating_duration_since(now))
        };
        let auth = timeout_at(
            request_deadline,
            self.api_key.resolve_auth(false, AuthResolveReason::Initial),
        )
        .await
        .map_err(|_| live_timeout("credentials"))??;
        let (handshake, auth) = timeout_at(
            request_deadline,
            self.realtime_handshake_request(auth, &request_headers, false),
        )
        .await
        .map_err(|_| live_timeout("credentials"))??;
        let mut socket = match self.connect_live(handshake, &model, phase_deadline()).await {
            Err(
                error @ ProviderError::HttpStatus {
                    status: StatusCode::UNAUTHORIZED,
                    ..
                },
            ) if self.api_key.descriptor().supports_refresh => {
                let next = timeout_at(
                    request_deadline,
                    self.api_key
                        .resolve_auth(true, AuthResolveReason::Unauthorized401),
                )
                .await
                .map_err(|_| live_timeout("credential refresh"))??;
                let signing = self.api_key.supports_request_signing();
                if next == auth && !signing {
                    return Err(error);
                }
                let force_sign = signing && next == auth;
                let (handshake, _) = timeout_at(
                    request_deadline,
                    self.realtime_handshake_request(next, &request_headers, force_sign),
                )
                .await
                .map_err(|_| live_timeout("credential refresh"))??;
                self.connect_live(handshake, &model, phase_deadline())
                    .await?
            }
            result => result?,
        };

        let stream = async_stream::try_stream! {
            let provider_id = ProviderId::new(PROVIDER_ID);
            let setup_deadline = phase_deadline();
            send_live(&mut socket, setup, setup_deadline, "send setup").await?;
            loop {
                let frame = read_live(&mut socket, setup_deadline, "setup acknowledgement").await?;
                frame.check_for_errors(model.as_ref())?;
                if frame.setup_complete.is_some() {
                    break;
                }
                if let Some(go_away) = frame.go_away {
                    Err(go_away.error("setup acknowledgement"))?;
                }
            }
            send_live(&mut socket, client_content, request_deadline, "send client content").await?;

            let mut output = GeminiOutput::default();
            loop {
                let frame_deadline = Instant::now()
                    .checked_add(timeouts.timeout)
                    .ok_or_else(|| {
                        ProviderError::Config(
                            "Gemini Live frame timeout exceeds the clock range".to_owned(),
                        )
                    })?;
                let mut frame = read_live(&mut socket, frame_deadline, "turnComplete").await?;
                agena_runtime_provider::record_stream_activity();
                frame.check_for_errors(model.as_ref())?;
                if let Some(usage) = frame.usage_metadata.as_mut() {
                    usage.candidates_token_count = usage.response_token_count.or(usage.candidates_token_count);
                }
                output.update_usage(frame.usage_metadata);
                if let Some(server_content) = frame.server_content {
                    output.set_grounding(server_content.grounding_metadata);
                    for part in output.project(server_content.model_turn)? {
                        if matches!(part, super::OutputPart::Call(_)) {
                            Err(unexpected_live_tool_call())?;
                        }
                        yield part.stream_event(&provider_id, &model);
                    }
                    if server_content.turn_complete
                        && server_content.interaction_status.as_deref() != Some("IN_PROGRESS")
                    {
                        break;
                    }
                }
                if let Some(go_away) = frame.go_away {
                    Err(go_away.error("turnComplete"))?;
                }
            }

            let (usage, provider_metadata) = output.finish()?;
            yield CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason: Some(CompletionFinishReason::Stop),
                usage,
                provider_metadata,
                end_turn: None,
            };
            if let Some(close_deadline) = Instant::now()
                .checked_add(timeouts.connect_timeout.min(timeouts.timeout))
            {
                let _ = timeout_at(close_deadline, socket.close(None)).await;
            }
        };
        Ok(Box::pin(stream))
    }
}

fn system_instruction(chunks: Vec<String>) -> Option<GeminiInstruction> {
    (!chunks.is_empty()).then(|| GeminiInstruction {
        parts: vec![GeminiPart::text(chunks.join("\n\n"))],
    })
}

fn generation_config(request: &CompletionRequest, live: bool) -> GeminiGenerationConfig {
    let (response_mime_type, response_json_schema) = match request.response_format.as_ref() {
        Some(ResponseFormat::JsonObject) => (Some("application/json".to_owned()), None),
        Some(ResponseFormat::JsonSchema { schema, .. }) => {
            (Some("application/json".to_owned()), Some(schema.clone()))
        }
        _ => (None, None),
    };
    GeminiGenerationConfig {
        temperature: request.temperature,
        max_output_tokens: request.max_output_tokens,
        top_p: request.top_p,
        top_k: request.top_k,
        stop_sequences: request.stop_sequences.clone(),
        response_mime_type,
        response_json_schema,
        thinking_config: if live {
            live_thinking_config(request.model.as_ref(), request.thinking.as_ref())
        } else {
            gemini_thinking_config(request.model.as_ref(), request.thinking.as_ref())
        },
        response_modalities: live.then(|| vec!["TEXT".to_owned()]),
    }
}

fn is_gemini_38_live(model: &str) -> bool {
    model.contains("gemini-3.8-live") || model.contains("gemini-3-8-live")
}

fn live_thinking_config(
    model: &str,
    thinking: Option<&ThinkingRequest>,
) -> Option<GeminiThinkingConfig> {
    let normalized = model.to_ascii_lowercase();
    if !is_gemini_38_live(&normalized) {
        return gemini_thinking_config(model, thinking);
    }
    if !normalized.contains("extended-thinking") {
        return None;
    }
    let mut config = gemini_thinking_config("gemini-3.8-flash", thinking)?;
    if config.thinking_level == Some("MINIMAL") {
        config.thinking_level = Some("LOW");
    }
    Some(config)
}

fn validate_candidate_count(generation_config: Option<&Value>) -> Result<(), ProviderError> {
    for key in ["candidateCount", "candidate_count"] {
        if let Some(count) = generation_config.and_then(|config| config.get(key))
            && !count.is_null()
            && count.as_u64() != Some(1)
        {
            return Err(ProviderError::Config(
                "Gemini requires candidateCount to be 1".to_owned(),
            ));
        }
    }
    Ok(())
}

fn take_safety_settings(
    patch: &mut BTreeMap<String, Value>,
) -> Result<Vec<GeminiSafetySetting>, ProviderError> {
    let camel_case = patch.remove("safetySettings");
    let snake_case = patch.remove("safety_settings");
    parse_safety_settings(camel_case.or(snake_case))
}

fn parse_safety_settings(value: Option<Value>) -> Result<Vec<GeminiSafetySetting>, ProviderError> {
    #[derive(Deserialize)]
    struct SafetySetting {
        category: String,
        threshold: String,
        method: Option<String>,
    }
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let settings: Vec<SafetySetting> = serde_json::from_value(value).map_err(|error| {
        ProviderError::Config(format!("invalid Gemini safetySettings: {error}"))
    })?;
    let mut categories = std::collections::HashSet::new();
    let mut parsed = Vec::with_capacity(settings.len());
    for SafetySetting {
        category,
        threshold,
        method,
    } in settings
    {
        if category.trim().is_empty()
            || threshold.trim().is_empty()
            || method.as_ref().is_some_and(|value| value.trim().is_empty())
            || !categories.insert(category.clone())
        {
            return Err(ProviderError::Config(
                "Gemini safetySettings require unique, nonempty categories and nonempty threshold and method values".to_owned(),
            ));
        }
        parsed.push(GeminiSafetySetting {
            category,
            threshold,
            method,
        });
    }
    Ok(parsed)
}

fn validate_live_tools(request: &CompletionRequest) -> Result<(), ProviderError> {
    if !request.tool_api_functions.is_empty() {
        return Err(live_function_tools_error());
    }
    if let Some(setup) = request
        .request_override
        .body_patch
        .get("setup")
        .and_then(Value::as_object)
    {
        validate_live_setup(setup, request.model.as_ref())?;
    }
    Ok(())
}

fn validate_live_setup(
    setup: &serde_json::Map<String, Value>,
    model: &str,
) -> Result<(), ProviderError> {
    if setup
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|tool| {
            ["functionDeclarations", "function_declarations"]
                .iter()
                .filter_map(|key| tool.get(key))
                .any(|declarations| {
                    !declarations.is_null() && !declarations.as_array().is_some_and(Vec::is_empty)
                })
        })
    {
        return Err(live_function_tools_error());
    }
    let model = model.to_ascii_lowercase();
    for key in ["generationConfig", "generation_config"] {
        let generation_config = setup.get(key);
        validate_candidate_count(generation_config)?;
        if is_gemini_38_live(&model)
            && !model.contains("extended-thinking")
            && generation_config.is_some_and(|config| {
                ["thinkingConfig", "thinking_config"]
                    .iter()
                    .filter_map(|key| config.get(key))
                    .any(|value| !value.is_null())
            })
        {
            return Err(ProviderError::Config(
                "gemini-3.8-live does not support thinkingConfig in Gemini Live setup".to_owned(),
            ));
        }
    }
    Ok(())
}

fn live_function_tools_error() -> ProviderError {
    ProviderError::Config("Gemini Live function tools require a same-session toolResponse. Use the GenerateContent route for function tools.".to_owned())
}

fn unexpected_live_tool_call() -> ProviderError {
    ProviderError::classified(
        PROVIDER_ID,
        ProviderErrorKind::ToolProtocolViolation,
        "Gemini Live sent a tool call requiring a same-session toolResponse",
        false,
    )
}

fn push_user_content(contents: &mut Vec<GeminiContent>, parts: Vec<GeminiPart>) {
    if parts.is_empty() {
        return;
    }
    contents.push(GeminiContent {
        role: Some("user".to_owned()),
        parts,
    });
}

fn push_system_text(contents: &mut Vec<GeminiContent>, text: String) {
    // Gemini rejects a continuation whose function-response turn carries extra
    // parts, so an update after a tool result starts its own user turn.
    if let Some(previous) = contents.last_mut()
        && previous.role.as_deref() == Some("user")
        && !previous
            .parts
            .iter()
            .any(|part| part.function_response.is_some())
    {
        previous.parts.push(GeminiPart::text(text));
        return;
    }
    push_user_content(contents, vec![GeminiPart::text(text)]);
}

fn flush_tool_media(contents: &mut Vec<GeminiContent>, pending: &mut Vec<GeminiPart>) {
    if pending.is_empty() {
        return;
    }
    push_user_content(contents, std::mem::take(pending));
}

fn push_tool_result(
    contents: &mut Vec<GeminiContent>,
    pending_media: &mut Vec<GeminiPart>,
    id: &str,
    name: &str,
    output_json: &str,
    attachments: &[AttachmentItem],
    native: bool,
) -> Result<(), ProviderError> {
    let mut part = GeminiPart::function_response(
        Some(id.to_owned()),
        gemini_tool_response_name(name),
        parse_json_or_string_object(output_json),
    );
    let response = part
        .function_response
        .as_mut()
        .expect("constructed function response");
    for item in attachments {
        let mut part = attachment_part(item)?;
        // Audio/video and older models carry media after the parallel responses.
        if native
            && part.inline_data.as_ref().is_some_and(|data| {
                matches!(
                    data.mime_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "application/pdf" | "text/plain"
                )
            })
            && let Some(data) = part.inline_data.take()
        {
            response
                .parts
                .push(GeminiFunctionResponsePart { inline_data: data });
        } else {
            pending_media.push(GeminiPart::text(format!(
                "Media read by tool call {id} ({}). Analyze the following file contents.",
                item.summary_label(),
            )));
            pending_media.push(part);
        }
    }
    // Gemini requires every response to a parallel call batch in one user turn,
    // so consecutive tool results join the open function-response turn.
    if let Some(previous) = contents.last_mut()
        && previous.role.as_deref() == Some("user")
        && previous
            .parts
            .iter()
            .any(|part| part.function_response.is_some())
    {
        previous.parts.push(part);
    } else {
        push_user_content(contents, vec![part]);
    }
    Ok(())
}

fn push_model_content(contents: &mut Vec<GeminiContent>, mut parts: Vec<GeminiPart>) {
    let previous = contents
        .last_mut()
        .filter(|turn| turn.role.as_deref() == Some("model"));
    if let Some(first_call) = parts.iter_mut().find(|part| part.function_call.is_some())
        && first_call.thought_signature.is_none()
        && previous
            .as_ref()
            .is_none_or(|turn| turn.parts.iter().all(|part| part.function_call.is_none()))
    {
        // Cross-model and legacy histories may lack a signature on the first call,
        // including histories persisted with an older replay layout. Parallel
        // siblings retain their original unsigned parts.
        first_call.thought_signature =
            Some(agena_provider::GEMINI_SKIP_THOUGHT_SIGNATURE.to_owned());
    }
    if let Some(previous) = previous {
        previous.parts.append(&mut parts);
    } else {
        contents.push(GeminiContent {
            role: Some("model".to_owned()),
            parts,
        });
    }
}

fn legacy_model_parts(
    signatures: &BTreeMap<String, String>,
    projected: &[wire_message::WirePart],
) -> Result<Vec<GeminiPart>, ProviderError> {
    let mut parts = Vec::new();
    let mut has_function_call = false;
    for part in projected {
        match part {
            wire_message::WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => {
                has_function_call = true;
                parts.push(GeminiPart::function_call(
                    Some(id.clone()),
                    function.function_name(),
                    parse_json_or_object(arguments_json),
                    signatures
                        .get(id)
                        .filter(|signature| !signature.trim().is_empty())
                        .cloned(),
                ));
            }
            other => parts.extend(ordinary_part(other, true)?),
        }
    }
    if !has_function_call && let Some(last) = parts.last_mut() {
        last.thought_signature = signatures
            .get(GEMINI_FINAL_PART_SIGNATURE_KEY)
            .filter(|signature| !signature.trim().is_empty())
            .cloned();
    }
    Ok(parts)
}

fn ordinary_part(
    part: &wire_message::WirePart,
    model: bool,
) -> Result<Option<GeminiPart>, ProviderError> {
    use wire_message::WirePart;
    let part = match part {
        WirePart::Text { text } | WirePart::SystemMessage { text } => {
            GeminiPart::text(text.clone())
        }
        WirePart::Reasoning { text } => GeminiPart {
            thought: model.then_some(true),
            ..GeminiPart::text(text.clone())
        },
        WirePart::Attachment { item } => attachment_part(item)?,
        WirePart::ToolCall { .. } | WirePart::ToolResult { .. } => return Ok(None),
    };
    Ok(Some(part))
}

fn attachment_part(item: &AttachmentItem) -> Result<GeminiPart, ProviderError> {
    if let Some(uri) = validated_file_uri(item)? {
        return Ok(GeminiPart {
            file_data: Some(GeminiFileData {
                mime_type: Some(wire_message::normalized_mime(&item.mime).into_owned()),
                file_uri: uri.to_owned(),
            }),
            ..GeminiPart::default()
        });
    }
    Ok(wire_message::base64_with_mime(item)
        .map(|(mime, data)| GeminiPart::inline_data(mime, data))
        .unwrap_or_else(|| GeminiPart::text(wire_message::hint_text(item))))
}

fn validated_file_uri(item: &AttachmentItem) -> Result<Option<&str>, ProviderError> {
    let uri = match &item.source {
        AttachmentSource::Url { url } => url.trim(),
        AttachmentSource::FileId { file_id } => file_id.trim(),
        _ => return Ok(None),
    };
    if !valid_file_uri(uri)
        || (matches!(item.source, AttachmentSource::Url { .. }) && uri.starts_with("files/"))
    {
        return Err(ProviderError::Config(
            "Gemini fileData requires an HTTPS URL, a gs:// object URI, or a Gemini files/ resource name".to_owned(),
        ));
    }
    let mime = wire_message::normalized_mime(&item.mime);
    let matches_kind = match item.kind {
        AttachmentKind::Image => mime.starts_with("image/"),
        AttachmentKind::Audio => mime.starts_with("audio/"),
        AttachmentKind::Video => mime.starts_with("video/"),
        AttachmentKind::Pdf => mime == "application/pdf",
        AttachmentKind::File => true,
    };
    if !valid_media_mime(&mime) || !matches_kind {
        return Err(ProviderError::Config(
            "Gemini fileData has an invalid attachment MIME type".to_owned(),
        ));
    }
    Ok(Some(uri))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveMessage {
    setup_complete: Option<serde::de::IgnoredAny>,
    server_content: Option<LiveContent>,
    usage_metadata: Option<GeminiUsageMetadata>,
    tool_call: Option<serde::de::IgnoredAny>,
    tool_call_cancellation: Option<ToolCallCancellation>,
    go_away: Option<GoAway>,
    error: Option<GoogleRpcError>,
}

impl LiveMessage {
    fn check_for_errors(&self, model: &str) -> Result<(), ProviderError> {
        if let Some(error) = self.error.as_ref() {
            return Err(error.stream_error(PROVIDER_ID, model));
        }
        if let Some(cancelled) = self.tool_call_cancellation.as_ref() {
            return Err(ProviderError::classified(
                PROVIDER_ID,
                ProviderErrorKind::ToolProtocolViolation,
                format!("Gemini Live cancelled tool calls {:?}", cancelled.ids),
                false,
            ));
        }
        if self.tool_call.is_some() {
            return Err(unexpected_live_tool_call());
        }
        if self
            .server_content
            .as_ref()
            .is_some_and(|content| content.interrupted)
        {
            return Err(ProviderError::classified(
                PROVIDER_ID,
                ProviderErrorKind::Unavailable,
                "Gemini Live interrupted the turn before completion",
                true,
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveContent {
    #[serde(default)]
    turn_complete: bool,
    #[serde(default)]
    interrupted: bool,
    interaction_status: Option<String>,
    grounding_metadata: Option<Value>,
    model_turn: Option<GeminiContent>,
}

#[derive(Deserialize)]
struct ToolCallCancellation {
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoAway {
    time_left: Option<String>,
}

impl GoAway {
    fn error(self, waiting_for: &str) -> ProviderError {
        let mut message = format!("Gemini Live sent goAway before {waiting_for}");
        if let Some(time) = self.time_left {
            message.push_str(&format!(" (timeLeft={time})"));
        }
        ProviderError::classified(PROVIDER_ID, ProviderErrorKind::Unavailable, message, true)
    }
}

async fn send_live(
    socket: &mut LiveSocket,
    text: String,
    deadline: Instant,
    phase: &str,
) -> Result<(), ProviderError> {
    timeout_at(deadline, socket.send(Message::Text(text.into())))
        .await
        .map_err(|_| live_timeout(phase))?
        .map_err(|error| live_socket_error(phase, &error))
}

async fn read_live(
    socket: &mut LiveSocket,
    deadline: Instant,
    waiting_for: &'static str,
) -> Result<LiveMessage, ProviderError> {
    loop {
        let frame = timeout_at(deadline, socket.next())
            .await
            .map_err(|_| live_timeout(waiting_for))?;
        let Some(frame) = frame else {
            return Err(live_closed(waiting_for, None));
        };
        let bytes = match frame.map_err(|error| live_socket_error(waiting_for, &error))? {
            Message::Text(text) => bytes::Bytes::from(text),
            Message::Binary(bytes) => bytes,
            Message::Close(frame) => return Err(live_closed(waiting_for, frame)),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
        };
        return utils::parse_json_frame(PROVIDER_ID, "Gemini Live frame", bytes).await;
    }
}

fn live_timeout(phase: &str) -> ProviderError {
    ProviderError::classified(
        PROVIDER_ID,
        ProviderErrorKind::Timeout,
        format!("Gemini Live deadline exceeded while waiting for {phase}"),
        true,
    )
}

fn live_socket_error(phase: &str, error: &tungstenite::Error) -> ProviderError {
    let (kind, retryable, summary) = match error {
        tungstenite::Error::Capacity(_) => (
            ProviderErrorKind::MalformedResponse,
            false,
            format!("Gemini Live response exceeded the websocket message limit during {phase}."),
        ),
        tungstenite::Error::Protocol(_) | tungstenite::Error::Utf8(_) => (
            ProviderErrorKind::MalformedResponse,
            true,
            format!("Gemini Live websocket protocol error during {phase}."),
        ),
        tungstenite::Error::Url(_) | tungstenite::Error::HttpFormat(_) => (
            ProviderErrorKind::Misconfiguration,
            false,
            format!("Gemini Live websocket request is misconfigured during {phase}."),
        ),
        tungstenite::Error::Tls(_) => (
            ProviderErrorKind::Connection,
            false,
            format!(
                "Could not establish a secure Gemini Live websocket connection during {phase}."
            ),
        ),
        _ => (
            ProviderErrorKind::Connection,
            true,
            format!("Gemini Live websocket connection failed during {phase}."),
        ),
    };
    tracing::warn!(provider = PROVIDER_ID, phase, %error, ?kind, retryable, "Gemini Live websocket error");
    ProviderError::classified(PROVIDER_ID, kind, summary, retryable)
}

fn live_closed(
    waiting_for: &str,
    frame: Option<tungstenite::protocol::CloseFrame>,
) -> ProviderError {
    if let Some(frame) = frame {
        let code = u16::from(frame.code);
        let safe_reason = agena_failure::diagnostic::scrubbed_preserve(frame.reason.as_str(), 120);
        tracing::warn!(
            provider = PROVIDER_ID,
            waiting_for,
            close_code = code,
            reason = %frame.reason,
            "Gemini Live websocket closed with frame"
        );
        let (kind, retryable, base) = match code {
            1008 => (
                ProviderErrorKind::Authentication,
                false,
                format!("Gemini Live rejected the session before {waiting_for}"),
            ),
            1003 | 1007 | 4000..=4999 => (
                ProviderErrorKind::InvalidRequest,
                false,
                format!("Gemini Live rejected the request before {waiting_for}"),
            ),
            _ => (
                ProviderErrorKind::MalformedResponse,
                true,
                format!("Gemini Live websocket closed before {waiting_for}"),
            ),
        };
        let message = if safe_reason.is_empty() {
            format!("{base} (code={code})")
        } else {
            format!("{base} (code={code}, reason={safe_reason:?})")
        };
        return ProviderError::classified(PROVIDER_ID, kind, message, retryable);
    }
    ProviderError::classified(
        PROVIDER_ID,
        ProviderErrorKind::MalformedResponse,
        format!("Gemini Live websocket closed before {waiting_for}."),
        true,
    )
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    #[tokio::test]
    async fn first_party_live_renders_the_default_api_key_in_the_query() {
        let adapter = GeminiAdapter::new_managed_with_options(
            crate::test_support::client(),
            crate::test_support::api_key("live-fixture"),
            "https://generativelanguage.googleapis.com/v1beta?key=obsolete&tenant=test",
            "gemini-live-test",
            GeminiAdapterOptions::default(),
        );
        let auth = adapter
            .api_key
            .resolve_auth(false, AuthResolveReason::Initial)
            .await
            .unwrap();
        let (request, _) = adapter
            .realtime_handshake_request(auth, &BTreeMap::new(), false)
            .await
            .unwrap();
        let url = Url::parse(&request.uri().to_string()).unwrap();
        assert_eq!(url.scheme(), "wss");
        assert_eq!(
            url.query_pairs().into_owned().collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("key".into(), "live-fixture".into()),
                ("tenant".into(), "test".into())
            ]),
        );
        assert!(!request.headers().contains_key("x-goog-api-key"));
        assert!(!request.headers().contains_key("authorization"));
    }
}
