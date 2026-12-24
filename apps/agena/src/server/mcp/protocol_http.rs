//! MCP HTTP media-type normalization, error mapping, backend adapter, and tool-list rewriting.

use super::*;

pub(super) fn split_media_header(value: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    value.split(move |character| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match character {
            '"' => quoted = !quoted,
            '\\' if quoted => escaped = true,
            _ => return character == delimiter && !quoted,
        }
        false
    })
}

pub(super) fn mcp_accepts_json(headers: &HeaderMap) -> bool {
    if !headers.contains_key(header::ACCEPT) {
        return true;
    }
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| split_media_header(value, ','))
        .filter_map(|range| {
            let mut parts = split_media_header(range, ';');
            let media_type = parts.next()?.trim();
            let specificity = if media_type.eq_ignore_ascii_case("application/json") {
                2
            } else if media_type.eq_ignore_ascii_case("application/*") {
                1
            } else if media_type == "*/*" {
                0
            } else {
                return None;
            };
            let acceptable = parts
                .filter_map(|param| param.split_once('='))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                .is_none_or(|(_, quality)| {
                    quality
                        .trim()
                        .parse::<f32>()
                        .is_ok_and(|quality| quality > 0.0 && quality <= 1.0)
                });
            Some((specificity, acceptable))
        })
        .max()
        .is_some_and(|(_, acceptable)| acceptable)
}

pub(super) fn normalize_mcp_post_media_headers(headers: &mut HeaderMap) -> bool {
    if !mcp_accepts_json(headers) {
        return false;
    }
    // Agena's stateless backend sends a single JSON response or an empty 202.
    // rmcp's transport gate still expects both media types.
    headers.insert(
        header::ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    if let Some(content_type) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        let (media_type, parameters) =
            content_type.split_at(content_type.find(';').unwrap_or(content_type.len()));
        if media_type != "application/json"
            && media_type.trim().eq_ignore_ascii_case("application/json")
        {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::try_from(format!("application/json{parameters}"))
                    .expect("normalized Content-Type preserves valid header parameters"),
            );
        }
    }
    true
}

pub(super) async fn normalize_mcp_post_headers(
    mut request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    if request.method() == Method::POST && !normalize_mcp_post_media_headers(request.headers_mut())
    {
        return (
            StatusCode::NOT_ACCEPTABLE,
            "Not Acceptable: Client must accept application/json",
        )
            .into_response();
    }
    next.run(request).await
}

pub(super) fn mcp_body_error_contains_length_limit(
    error: &(dyn std::error::Error + 'static),
) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        current = cause.source();
    }
    false
}

pub(super) fn mcp_request_body_error(error: &(dyn std::error::Error + 'static)) -> Response {
    let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
        "failed to read MCP request body",
        error,
    );
    if mcp_body_error_contains_length_limit(error) {
        tracing::warn!(
            target: "agena::server::mcp",
            diagnostic = %diagnostic,
            max_bytes = MAX_MCP_METADATA_BODY_BYTES,
            "rejected oversized MCP request body"
        );
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("MCP request body exceeds the {MAX_MCP_METADATA_BODY_BYTES}-byte limit"),
        )
            .into_response();
    }

    tracing::warn!(
        target: "agena::server::mcp",
        diagnostic = %diagnostic,
        "failed to read MCP request body"
    );
    let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
    let public = if public.is_empty() {
        "MCP request body could not be read".to_owned()
    } else {
        public
    };
    (StatusCode::BAD_REQUEST, public).into_response()
}

pub(super) fn mcp_response_body_error(error: &(dyn std::error::Error + 'static)) -> Response {
    let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
        "failed to read MCP tools/list response body",
        error,
    );
    tracing::error!(
        target: "agena::server::mcp",
        diagnostic = %diagnostic,
        max_bytes = MAX_MCP_METADATA_BODY_BYTES,
        "MCP tools/list response could not be read for metadata rewriting"
    );
    let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
    let public = if public.is_empty() {
        "MCP tools/list response could not be read for metadata rewriting".to_owned()
    } else {
        public
    };
    (StatusCode::INTERNAL_SERVER_ERROR, public).into_response()
}

/// Log the MCP HTTP boundary without logging request bodies.
///
/// Secure MCP Tunnel reports only the upstream HTTP status when forwarding a
/// failure to ChatGPT. Keeping the JSON-RPC method and resulting status in the
/// Agena log makes that report actionable while avoiding tool arguments,
/// access tokens, and tool results. The request body is reconstructed before
/// it is passed downstream because the compatibility layers also need to read
/// the one-shot body.
pub(super) async fn trace_mcp_http_request(
    request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    let http_method = request.method().clone();
    let path = request.uri().path().to_owned();
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let has_bearer = request.headers().contains_key(header::AUTHORIZATION);
    let (mut parts, body) = request.into_parts();
    let (response, metadata) = match to_bytes(body, MAX_MCP_METADATA_BODY_BYTES).await {
        Ok(body) => match request_metadata(&mut parts, body.clone()).await {
            Ok(metadata) => {
                let request = axum::http::Request::from_parts(parts, Body::from(body));
                (next.run(request).await, Some(metadata))
            }
            Err(error) => (mcp_worker_unavailable(error), None),
        },
        Err(error) => (mcp_request_body_error(&error), None),
    };
    let rpc_method = metadata
        .as_ref()
        .and_then(|metadata| metadata.rpc_method.as_deref());
    let has_id = metadata.as_ref().is_some_and(|metadata| metadata.has_id);
    let status = response.status();
    tracing::info!(
        target: "agena::server::mcp",
        %http_method,
        %path,
        rpc_method = rpc_method.unwrap_or("<invalid-or-batch>"),
        has_id,
        has_bearer,
        %status,
        content_type = %content_type,
        "MCP HTTP request"
    );
    response
}

#[derive(Clone)]
pub(super) struct ApplicationMcpBackend {
    pub(super) state: Arc<McpServerState>,
}

#[async_trait]
impl McpServerBackend for ApplicationMcpBackend {
    fn instructions(&self) -> Option<String> {
        const MEDIA_HINT: &str = "When a tool returns media attachments (images are transcoded to compact JPEG), Agena appends short-lived HTTP download URLs under /mcp/media/. Download them with curl into your local sandbox and open the saved file with your local file/image viewer tool.";
        match self.state.resolved_mcp_instructions() {
            Some(instructions) => Some(format!("{instructions}\n\n{MEDIA_HINT}")),
            None => Some(MEDIA_HINT.to_owned()),
        }
    }

    async fn list_tools(&self) -> Result<Vec<ToolDescriptor>, McpServerError> {
        Ok(agena_mcp_server::tool_api_descriptors_with_read_only(
            self.state.advertise_read_only(),
        ))
    }

    async fn call_tool(&self, params: CallToolParams) -> Result<CallToolResult, McpServerError> {
        let application = &self.state.application;
        let tools = application.list_operator_tools().await;
        let plugins = if params.name == ToolApiFunction::PluginsList.function_name() {
            let value = application
                .query_plugin_management(agena_api::management::PluginQuery::List)
                .await
                .map_err(|error| McpServerError::Backend(error.to_string()))?;
            serde_json::from_value::<agena_api::resource::PluginListResponse>(value)?.items
        } else {
            Vec::new()
        };
        let overrides = self.state.plugin_overrides();
        let catalog =
            OperatorToolResource::stateless_mcp_catalog_with_overrides(tools, plugins, &overrides);
        let request = match dispatch_tool_api(&catalog, params)? {
            ToolApiAction::Respond(response) => {
                return Ok(agena_mcp_server::text_result(response.output_text));
            }
            ToolApiAction::Execute(request) => request,
        };
        let tool = catalog
            .resolve_tool(&request.tool)
            .ok_or(McpServerError::NotFound(request.tool))?;

        let permissions = self.state.permissions();
        let result = application
            .invoke_operator_tool_with_mcp_permissions_and_attachments(
                self.state.workspace_id,
                &tool.canonical_name,
                Some(serde_json::Value::from(request.input)),
                self.state.next_call_id(),
                &permissions,
            )
            .await;
        match result {
            Ok((summary, attachments)) => {
                let mut text = if summary.output_text.is_empty() {
                    serde_json::to_string_pretty(&summary.payload)
                        .unwrap_or_else(|_| "<empty output>".to_owned())
                } else {
                    summary.output_text
                };
                if !attachments.is_empty() {
                    let prepared = tokio::task::spawn_blocking(move || {
                        attachments
                            .iter()
                            .filter_map(prepare_attachment_for_mcp_media)
                            .collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();
                    let base_url = self.state.public_media_base_url(&HeaderMap::new());
                    let mut published = Vec::with_capacity(prepared.len());
                    for item in prepared {
                        match self.state.media.register(
                            item.bytes,
                            item.mime,
                            item.filename,
                            item.dimensions,
                        ) {
                            Ok(registered) => {
                                let url = build_mcp_media_url(
                                    &base_url,
                                    &registered.token,
                                    &registered.filename,
                                );
                                published.push(PublishedMcpMedia {
                                    url,
                                    filename: registered.filename,
                                    mime: registered.mime,
                                    size_bytes: registered.size_bytes,
                                    dimensions: registered.dimensions,
                                    ttl_secs: registered.ttl_secs,
                                    max_downloads: registered.max_downloads,
                                });
                            }
                            Err(error) => {
                                tracing::warn!(
                                    target: "agena::server::mcp",
                                    %error,
                                    "failed to register ephemeral MCP media attachment"
                                );
                            }
                        }
                    }
                    let appendix = format_mcp_media_appendix(&published);
                    if !appendix.is_empty() {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&appendix);
                    }
                }
                Ok(agena_mcp_server::text_result(text))
            }
            Err(error) => Ok(agena_mcp_server::text_error(error.to_string())),
        }
    }
}

/// Add the per-tool OAuth declaration required by ChatGPT's connector UI.
///
/// `rmcp` currently serializes the standard MCP `Tool` model, which has no
/// top-level `securitySchemes` field. The Apps SDK extension is nevertheless
/// a top-level property on each tool descriptor, so the HTTP adapter promotes
/// it after rmcp has serialized the response. Keeping this transformation
/// here also prevents the OAuth declaration from leaking into Agena's stdio
/// MCP surface, where no HTTP OAuth resource server exists.
pub(super) fn add_tool_security_schemes(
    mut payload: serde_json::Value,
    auth_requirements: &HashMap<String, bool>,
) -> Option<serde_json::Value> {
    fn rewrite_message(
        payload: &mut serde_json::Value,
        auth_requirements: &HashMap<String, bool>,
    ) -> bool {
        if let Some(messages) = payload.as_array_mut() {
            let mut changed = false;
            for message in messages {
                changed |= rewrite_message(message, auth_requirements);
            }
            return changed;
        }
        let Some(tools) = payload
            .get_mut("result")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|result| result.get_mut("tools"))
            .and_then(serde_json::Value::as_array_mut)
        else {
            return false;
        };

        for tool in tools {
            let Some(tool) = tool.as_object_mut() else {
                continue;
            };
            let name = tool
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            // Missing names default closed: a serialized descriptor that does
            // not match the authoritative catalog must never become anonymous.
            let requires_auth = auth_requirements.get(name).copied().unwrap_or(true);
            let security_schemes = if requires_auth {
                serde_json::json!([{
                    "type": "oauth2",
                    "scopes": [MCP_SCOPE],
                }])
            } else {
                serde_json::json!([{"type": "noauth"}])
            };
            tool.insert("securitySchemes".to_owned(), security_schemes);
        }
        true
    }

    rewrite_message(&mut payload, auth_requirements).then_some(payload)
}

pub(super) fn contains_tools_list(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            object.get("method").and_then(serde_json::Value::as_str) == Some("tools/list")
        }
        serde_json::Value::Array(messages) => messages.iter().any(contains_tools_list),
        _ => false,
    }
}

pub(super) fn jsonrpc_method(value: &serde_json::Value) -> Option<&str> {
    match value {
        serde_json::Value::Object(object) => {
            object.get("method").and_then(serde_json::Value::as_str)
        }
        serde_json::Value::Array(messages) => messages.first().and_then(jsonrpc_method),
        _ => None,
    }
}

pub(super) fn jsonrpc_request_id(value: &serde_json::Value) -> Option<&serde_json::Value> {
    match value {
        serde_json::Value::Object(object) => object.get("id").filter(|id| !id.is_null()),
        serde_json::Value::Array(messages) => messages.first().and_then(jsonrpc_request_id),
        _ => None,
    }
}

pub(super) fn rewrite_tool_list_json(
    body: &[u8],
    auth_requirements: &HashMap<String, bool>,
) -> Option<Vec<u8>> {
    let payload = match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                target: "agena::server::mcp",
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "decode MCP tools/list JSON response for metadata rewriting",
                    &error,
                ),
                "MCP tools/list JSON metadata was not rewritten"
            );
            return None;
        }
    };
    let payload = add_tool_security_schemes(payload, auth_requirements)?;
    match serde_json::to_vec(&payload) {
        Ok(payload) => Some(payload),
        Err(error) => {
            tracing::error!(
                target: "agena::server::mcp",
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize rewritten MCP tools/list JSON response",
                    &error,
                ),
                "rewritten MCP tools/list JSON response could not be serialized"
            );
            None
        }
    }
}

pub(super) fn rewrite_tool_list_sse(
    body: &[u8],
    auth_requirements: &HashMap<String, bool>,
) -> Option<Vec<u8>> {
    let text = match std::str::from_utf8(body) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(
                target: "agena::server::mcp",
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "decode MCP tools/list SSE response as UTF-8",
                    &error,
                ),
                "MCP tools/list SSE metadata was not rewritten"
            );
            return None;
        }
    };
    let mut changed = false;
    let mut output = String::with_capacity(text.len());

    for line in text.split_inclusive('\n') {
        let line_without_newline = line.strip_suffix('\n').unwrap_or(line);
        let line_without_newline = line_without_newline
            .strip_suffix('\r')
            .unwrap_or(line_without_newline);
        if let Some(data) = line_without_newline.strip_prefix("data:") {
            match serde_json::from_str::<serde_json::Value>(data.trim_start()) {
                Ok(payload) => {
                    if let Some(payload) = add_tool_security_schemes(payload, auth_requirements) {
                        let payload = match serde_json::to_string(&payload) {
                            Ok(payload) => payload,
                            Err(error) => {
                                tracing::error!(
                                    target: "agena::server::mcp",
                                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                        "serialize rewritten MCP tools/list SSE event",
                                        &error,
                                    ),
                                    "rewritten MCP tools/list SSE event could not be serialized"
                                );
                                return None;
                            }
                        };
                        let newline = &line[line_without_newline.len()..];
                        output.push_str("data: ");
                        output.push_str(payload.as_str());
                        output.push_str(newline);
                        changed = true;
                        continue;
                    }
                }
                Err(error) => {
                    tracing::debug!(
                        target: "agena::server::mcp",
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "decode MCP tools/list SSE data event",
                            &error,
                        ),
                        "non-JSON MCP SSE data event was preserved without metadata rewriting"
                    );
                }
            }
        }
        output.push_str(line);
    }

    // `split_inclusive` also returns a final non-newline-terminated line, so
    // the loop above covers both normal SSE responses and test fixtures.
    changed.then_some(output.into_bytes())
}

pub(super) async fn rewrite_tool_security_schemes(
    request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    if request.method() != axum::http::Method::POST {
        return next.run(request).await;
    }

    let (mut parts, body) = request.into_parts();
    let body = match to_bytes(body, MAX_MCP_METADATA_BODY_BYTES).await {
        Ok(body) => body,
        Err(error) => return mcp_request_body_error(&error),
    };
    let metadata = match request_metadata(&mut parts, body.clone()).await {
        Ok(metadata) => metadata,
        Err(error) => return mcp_worker_unavailable(error),
    };
    let request = axum::http::Request::from_parts(parts, Body::from(body));
    let response = next.run(request).await;
    if metadata.tools_list {
        let auth_requirements = ToolApiFunction::ALL
            .into_iter()
            .map(|function| {
                (
                    function.function_name().to_owned(),
                    function == ToolApiFunction::Call,
                )
            })
            .collect();
        rewrite_tool_list_response(response, auth_requirements).await
    } else {
        response
    }
}

pub(super) async fn rewrite_tool_list_response(
    response: Response,
    auth_requirements: HashMap<String, bool>,
) -> Response {
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let is_json = content_type.contains("application/json");
    let is_sse = content_type.contains("text/event-stream");
    if !is_json && !is_sse {
        return response;
    }

    let (parts, body) = response.into_parts();
    let body = match to_bytes(body, MAX_MCP_METADATA_BODY_BYTES).await {
        Ok(body) => body,
        Err(error) => return mcp_response_body_error(&error),
    };
    let (body, rewritten) = match MCP_REWRITES
        .run(move || {
            let rewritten = if is_json {
                rewrite_tool_list_json(&body, &auth_requirements)
            } else {
                rewrite_tool_list_sse(&body, &auth_requirements)
            };
            (body, rewritten)
        })
        .await
    {
        Ok(result) => result,
        Err(error) => {
            return mcp_worker_unavailable(format!("MCP metadata rewrite worker failed: {error}"));
        }
    };
    let Some(rewritten) = rewritten else {
        return Response::from_parts(parts, Body::from(body));
    };

    let mut response = Response::from_parts(parts, Body::from(rewritten));
    response.headers_mut().remove(header::CONTENT_LENGTH);
    response
}
