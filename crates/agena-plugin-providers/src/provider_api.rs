//! Resource and inference APIs share the active provider connection. Paths are
//! constructed from an allowlist; callers cannot supply endpoints or credentials.
mod accounting;
mod downloads;
mod multipart;
mod output;
pub mod realtime;
pub use realtime::execute_worker as execute_realtime_worker;
#[cfg(test)]
mod performance_tests;
mod routes;
#[cfg(test)]
mod tests;
pub(crate) mod transfer;
pub(crate) mod uploads;

use super::cloud_media::{CLAUDE_FILES_BETA, Service};
use super::official_service;
use agena_macros::ToolInput;
use agena_plugin_sdk::attachment::{AttachmentItem, AttachmentKind, AttachmentSource};
use agena_plugin_sdk::{PluginError, Result, ToolInvokeOutput};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use downloads::{Download, OutputTarget};
use transfer::{MAX_DOWNLOAD, MAX_UPLOAD};

const MAX_INLINE_BINARY: usize = 96 * 1024 * 1024;
const MAX_TRANSCRIPT_PREVIEW: usize = 4096;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    List,
    Create,
    Get,
    Update,
    Delete,
    Download,
    Upload,
    Cancel,
    Wait,
    Search,
    AddFile,
    ListFiles,
    GetFile,
    UpdateFile,
    DeleteFile,
    DownloadFile,
    ImportFile,
    CreateBatch,
    GetBatch,
    CancelBatch,
    ListBatchFiles,
    Results,
    CreateVersion,
    ListVersions,
    GetVersion,
    DeleteVersion,
    Events,
    Items,
    Archive,
    AddPart,
    Complete,
    AddItems,
    GetItem,
    DeleteItem,
    CreateRun,
    ListRuns,
    GetRun,
    CancelRun,
    CreateEvent,
    Pause,
    Unpause,
    Run,
    Compact,
    StreamEvents,
    DeleteRun,
    Validate,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub struct ResourceInput {
    /// Operation. Each tool documents its supported actions. No automatic retries.
    #[serde(
        default,
        deserialize_with = "deserialize_action",
        skip_serializing_if = "Option::is_none"
    )]
    // Keep the catalog schema stable while Serde preserves omission for dispatch.
    #[schemars(with = "Action", default = "default_action_in_schema")]
    pub action: Option<Action>,
    /// Vendor resource ID, or its documented resource name (not an HTTP URL).
    #[serde(default)]
    pub id: Option<String>,
    /// Nested resource ID, such as a vector-store file, skill version or event.
    #[serde(default)]
    pub item_id: Option<String>,
    /// Third-level resource ID, e.g. an eval output item or a subagent turn.
    #[serde(default)]
    pub sub_item_id: Option<String>,
    /// Optional collection for platform/managed-agent operations; see tool help.
    #[serde(default)]
    pub resource: Option<String>,
    /// Defaults to the current session model for model-based requests. Use a
    /// model from this tool's vendor with the required capability; otherwise
    /// explicitly pass model. Resource list/get/delete operations need no model.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// Opt in to a bounded inference event stream. Returns complete received
    /// events and a cursor; does not keep a background connection open.
    #[serde(default)]
    pub stream: bool,
    /// Official API request fields. model/stream are controlled by Agena.
    /// This is request JSON, never local commands or connection configuration.
    #[serde(default)]
    pub parameters: BTreeMap<String, Value>,
    /// Pagination, filters and other official query parameters.
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    /// Explicit local input file for multipart uploads/transcription.
    #[serde(default)]
    pub path: Option<String>,
    /// Additional local paths, e.g. the files of a custom Claude Skill.
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Optional workspace output path. Existing files are never overwritten.
    /// Omit to save downloads as managed attachments.
    #[serde(default)]
    pub output_path: Option<String>,
    /// Bound a wait call to 1..50 seconds. An unfinished task is returned as
    /// pending with its ID; call wait again rather than creating another task.
    #[serde(default = "default_wait")]
    pub wait_seconds: u32,
    /// Official beta feature names only; cannot override authentication headers.
    #[serde(default)]
    pub beta_headers: Vec<String>,
    /// Resume an event stream from the provider's last SSE event ID.
    #[serde(default)]
    pub last_event_id: Option<String>,
}

fn deserialize_action<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Action>, D::Error> {
    Action::deserialize(deserializer).map(Some)
}

fn default_action_in_schema() -> Option<Action> {
    Some(Action::List)
}

fn default_wait() -> u32 {
    20
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Files,
    Knowledge,
    Containers,
    Tasks,
    Batches,
    Skills,
    Caches,
    Operations,
    Inference,
    Images,
    Transcription,
    Speech,
    Video,
    Music,
    Embeddings,
    Moderation,
    Tokens,
    Agents,
    Platform,
}

pub(super) struct Route {
    action: Action,
    method: reqwest::Method,
    path: String,
    model: bool,
    multipart: bool,
    binary: bool,
}

#[derive(Default)]
struct ResourceResponse {
    value: Value,
    request_duration_ms: Option<u64>,
    attachments: Vec<AttachmentItem>,
    batch_usage: accounting::BatchUsage,
    persistence_warnings: Vec<String>,
    accounting_warning: Option<String>,
}

impl ResourceResponse {
    fn unmeasured(value: Value) -> Self {
        Self {
            value,
            ..Self::default()
        }
    }
}

fn invalid(message: impl Into<String>) -> PluginError {
    PluginError::invalid_params(message.into())
}

fn ambiguous(message: impl std::fmt::Display) -> PluginError {
    PluginError::internal(message).with_remote_effect_unknown()
}

fn request_error(family: Family, method: &reqwest::Method, error: PluginError) -> PluginError {
    // Token counting uses POST for a structured read; the HTTP verb alone
    // must not turn an unavailable counting endpoint into partial success.
    if *method == reqwest::Method::GET
        || *method == reqwest::Method::HEAD
        || *method == reqwest::Method::OPTIONS
        || family == Family::Tokens
    {
        error
    } else {
        error.with_remote_effect_unknown()
    }
}

/// Reject path traversal, URL syntax and nested names in individual segments.
fn segment(value: &str, prefix: &str) -> Result<String> {
    let value = value.strip_prefix(prefix).unwrap_or(value);
    if value.is_empty()
        || value.len() > 256
        || value == "."
        || value == ".."
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(invalid(
            "invalid vendor resource ID; supply an ID, not a URL or path",
        ));
    }
    Ok(value.to_owned())
}

pub(crate) async fn invoke_connected<'a>(
    service: impl Future<Output = Result<Service<'a>>>,
    family: Family,
    input: ResourceInput,
) -> Result<ToolInvokeOutput> {
    invoke(service.await?, family, input).await
}

pub async fn invoke(
    service: Service<'_>,
    family: Family,
    input: ResourceInput,
) -> Result<ToolInvokeOutput> {
    let route = routes::resolve(service.provider, family, &input)?;
    validate_input(&input)?;
    if input.stream
        && (!matches!(family, Family::Inference | Family::Tasks) || route.action != Action::Create)
    {
        return Err(invalid(
            "stream is supported only for inference/response creation",
        ));
    }
    if input.stream && !(1..=50).contains(&input.wait_seconds) {
        return Err(invalid("wait_seconds must be 1..50 for event streams"));
    }
    if route.action == Action::Wait && !(1..=50).contains(&input.wait_seconds) {
        return Err(invalid("wait_seconds must be 1..50"));
    }
    let target = OutputTarget::authorize(&service, input.output_path.as_deref()).await?;
    let mut preparation = official_service::ProviderHttpPreparation::default();
    let response = if route.action == Action::Wait {
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_secs(input.wait_seconds as u64);
        let mut last: Option<ResourceResponse> = None;
        loop {
            let current = match tokio::time::timeout_at(
                deadline,
                request(&service, family, &input, &route, &target, &mut preparation),
            )
            .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    if let Some(mut response) = last {
                        response.value["poll_warning"] = json!(error.failure.user.fallback);
                        break response;
                    }
                    return Err(error);
                }
                Err(_) => {
                    let mut response = last.unwrap_or_else(|| {
                        ResourceResponse::unmeasured(
                            json!({"response":{"id":input.id,"status":"pending"}}),
                        )
                    });
                    response.value["poll_warning"] =
                        json!("Polling deadline reached; no task was resubmitted.");
                    break response;
                }
            };
            if !pending(&current.value) || tokio::time::Instant::now() >= deadline {
                break current;
            }
            last = Some(current);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(remaining.min(std::time::Duration::from_secs(2))).await;
        }
    } else {
        request(&service, family, &input, &route, &target, &mut preparation).await?
    };
    output::publish(&service, family, &input, &target, response).await
}

fn validate_input(input: &ResourceInput) -> Result<()> {
    for key in [
        "model",
        "stream",
        "api_key",
        "base_url",
        "headers",
        "authorization",
    ] {
        if input.parameters.contains_key(key) {
            return Err(invalid(format!(
                "parameters.{key} is controlled by Agena; use the top-level model override"
            )));
        }
    }
    if input
        .last_event_id
        .as_ref()
        .is_some_and(|s| s.len() > 1024 || s.chars().any(char::is_control))
    {
        return Err(invalid("invalid last_event_id"));
    }
    if matches!(input.action, Some(Action::Events | Action::StreamEvents))
        && !(1..=50).contains(&input.wait_seconds)
    {
        return Err(invalid("wait_seconds must be 1..50 for event streams"));
    }
    if input.paths.len() > 64 || input.beta_headers.len() > 16 || input.query.len() > 32 {
        return Err(invalid(
            "too many file paths, beta headers or query parameters",
        ));
    }
    for beta in &input.beta_headers {
        if beta.is_empty()
            || beta.len() > 128
            || !beta.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(invalid("invalid beta feature name"));
        }
    }
    for key in input.query.keys() {
        if matches!(
            key.to_ascii_lowercase().as_str(),
            "key" | "api_key" | "access_token" | "authorization"
        ) {
            return Err(invalid("credentials must come from the current provider"));
        }
    }
    Ok(())
}

async fn request(
    service: &Service<'_>,
    family: Family,
    input: &ResourceInput,
    route: &Route,
    target: &OutputTarget,
    preparation: &mut official_service::ProviderHttpPreparation,
) -> Result<ResourceResponse> {
    let path = if route.path.contains("{model}") {
        let model = official_service::configured_model(
            input.model.clone(),
            service.connection.model.as_deref(),
            "provider API",
        )?;
        let model = model.strip_prefix("models/").unwrap_or(&model);
        if model.is_empty() || model.len() > 200 || model.chars().any(char::is_control) {
            return Err(invalid("invalid model"));
        }
        let encoded: String = url::form_urlencoded::byte_serialize(model.as_bytes()).collect();
        route.path.replace("{model}", &encoded)
    } else {
        route.path.clone()
    };
    let mut url = url::Url::parse(&official_service::endpoint(
        &service.connection.base_url,
        &path,
    )?)
    .map_err(|_| invalid("invalid provider endpoint"))?;
    if family == Family::Inference
        && service.provider == "claude"
        && let Some(messages_url) = &service.connection.messages_url
    {
        url = url::Url::parse(messages_url).map_err(|_| invalid("invalid messages endpoint"))?;
    }
    for (key, value) in &input.query {
        url.query_pairs_mut().append_pair(key, value);
    }
    if service.provider == "gemini" && route.binary {
        url.query_pairs_mut().append_pair("alt", "media");
    }
    if family == Family::Knowledge && service.provider == "gemini" && route.action == Action::Upload
    {
        return uploads::file_search(service, input, &url)
            .await
            .map(ResourceResponse::unmeasured);
    }
    let mut body = Value::Object(input.parameters.clone().into_iter().collect());
    if family == Family::Batches && service.provider == "claude" && route.action == Action::Create {
        let requests = body
            .get_mut("requests")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("parameters.requests must contain the batch requests"))?;
        let model = official_service::configured_model(
            input.model.clone(),
            service.connection.model.as_deref(),
            "batch",
        )?;
        for request in requests {
            let params = request
                .get_mut("params")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| invalid("each batch request requires a params object"))?;
            params.entry("model").or_insert_with(|| json!(model));
        }
    }
    if family == Family::Agents && route.action == Action::Create {
        if service.provider == "chatgpt"
            && input.resource.as_deref().is_none_or(|r| r == "sessions")
        {
            body.as_object_mut()
                .unwrap()
                .entry("agent")
                .or_insert_with(|| json!({}));
            if input.model.is_some() && !body["agent"].is_object() {
                return Err(invalid(
                    "a stored agent reference retains its model; use an inline agent object to override model",
                ));
            }
        }
        if service.provider == "gemini"
            && (input.model.is_some() || !body.as_object().unwrap().contains_key("base_agent"))
        {
            body.as_object_mut()
                .unwrap()
                .entry("agent_config")
                .or_insert_with(|| json!({"type":"antigravity"}));
        }
        let nested = match service.provider {
            "chatgpt"
                if input.resource.as_deref().is_none_or(|r| r == "sessions")
                    && body.get("agent").is_some_and(Value::is_object) =>
            {
                Some("agent")
            }
            "gemini" if body.get("agent_config").is_some_and(Value::is_object) => {
                Some("agent_config")
            }
            _ => None,
        };
        if let Some(key) = nested {
            let model = official_service::configured_model(
                input.model.clone(),
                service.connection.model.as_deref(),
                "agent",
            )?;
            let config = body[key].as_object_mut().unwrap();
            if input.model.is_some() || !config.contains_key("model") {
                config.insert("model".into(), json!(model));
            }
        }
    }
    if route.model && !route.path.contains("{model}") {
        if service.provider == "gemini" && body.get("agent").is_some() {
            if input.model.is_some() {
                return Err(invalid("agent and model are mutually exclusive"));
            }
        } else {
            let model = official_service::configured_model(
                input.model.clone(),
                service.connection.model.as_deref(),
                "provider API",
            )?;
            body["model"] = json!(if service.provider == "gemini"
                && matches!(
                    family,
                    Family::Embeddings | Family::Caches | Family::Batches
                ) {
                format!("models/{}", model.strip_prefix("models/").unwrap_or(&model))
            } else {
                model
            });
        }
    }
    if service.provider == "gemini"
        && family == Family::Embeddings
        && route.action == Action::CreateBatch
    {
        let model = official_service::configured_model(
            input.model.clone(),
            service.connection.model.as_deref(),
            "batch embeddings",
        )?;
        let name = format!("models/{}", model.strip_prefix("models/").unwrap_or(&model));
        let requests = body
            .get_mut("requests")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("parameters.requests must contain the embedding requests"))?;
        for request in requests {
            let request = request
                .as_object_mut()
                .ok_or_else(|| invalid("each embedding request must be an object"))?;
            if input.model.is_some() || !request.contains_key("model") {
                request.insert("model".into(), json!(name));
            }
        }
    }
    if let Some(prompt) = &input.prompt {
        match (service.provider, family) {
            ("chatgpt", Family::Images | Family::Transcription) => body["prompt"] = json!(prompt),
            ("chatgpt", Family::Speech) => body["input"] = json!(prompt),
            ("chatgpt", Family::Tasks) if route.action == Action::Compact => {
                body["input"] = json!([{"role":"user","content":prompt}])
            }
            ("claude", Family::Inference | Family::Tokens) => {
                let messages = body
                    .as_object_mut()
                    .unwrap()
                    .entry("messages")
                    .or_insert_with(|| json!([]));
                messages
                    .as_array_mut()
                    .ok_or_else(|| invalid("parameters.messages must be an array"))?
                    .push(json!({"role":"user","content":prompt}));
            }
            ("gemini", Family::Embeddings) => body["content"] = json!({"parts":[{"text":prompt}]}),
            ("gemini", Family::Tokens) => body["contents"] = json!([{"parts":[{"text":prompt}]}]),
            _ => body["input"] = json!(prompt),
        }
    }
    if service.provider == "gemini"
        && matches!(family, Family::Speech | Family::Video | Family::Music)
    {
        let format = body
            .as_object_mut()
            .unwrap()
            .entry("response_format")
            .or_insert_with(|| json!({}));
        let format = format
            .as_object_mut()
            .ok_or_else(|| invalid("parameters.response_format must be an object"))?;
        format.insert(
            "type".into(),
            json!(if family == Family::Video {
                "video"
            } else {
                "audio"
            }),
        );
    }
    if matches!(
        family,
        Family::Inference | Family::Tasks | Family::Speech | Family::Video | Family::Music
    ) && route.method == reqwest::Method::POST
        && route.action == Action::Create
    {
        body["stream"] = json!(input.stream);
        if service.provider == "claude" {
            body.as_object_mut()
                .unwrap()
                .entry("max_tokens")
                .or_insert(json!(4096));
        }
    }
    let client = preparation
        .authorize(service.host, url.as_str(), &service.connection)
        .await?;
    let mut betas: Vec<_> = input.beta_headers.iter().map(String::as_str).collect();
    match family {
        Family::Files => betas.push(CLAUDE_FILES_BETA),
        Family::Skills => betas.push("skills-2025-10-02"),
        _ => {}
    }
    let mut req = client
        .request(route.method.clone(), url)
        .headers(service.headers(&betas)?);
    if let Some(last_event_id) = &input.last_event_id {
        req = req.header("last-event-id", last_event_id);
    }
    if family == Family::Agents && service.provider == "chatgpt" {
        req = req.header("openai-beta", "agents=v1");
    }
    let mut transfer_budget = None;
    if route.multipart {
        let mut form = reqwest::multipart::Form::new();
        for (key, value) in multipart::fields(body.as_object().unwrap())? {
            form = form.text(key, value);
        }
        let paths: Vec<_> = input.path.iter().chain(&input.paths).collect();
        if paths.is_empty() {
            return Err(invalid("this operation requires path or paths"));
        }
        let voice_recording = family == Family::Platform
            && matches!(
                input.resource.as_deref(),
                Some("audio/voices" | "audio/voice_consents")
            );
        if paths.len() != 1 && (voice_recording || family == Family::Transcription) {
            return Err(invalid("provide exactly one recording for this operation"));
        }
        let upload_limit = if voice_recording {
            10 * 1024 * 1024
        } else {
            MAX_UPLOAD
        };
        let mut remaining = MAX_UPLOAD;
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let local = transfer::UploadInput::authorize(
                service,
                path,
                input.expected_sha256.as_deref(),
                remaining.min(upload_limit),
            )
            .await?;
            remaining -= local.size();
            files.push((path, local));
        }
        // Reserve both directions together for transcription. A paid request
        // can return a body before the HTTP stack releases its upload stream.
        let download_limit = if route.binary || family == Family::Transcription {
            MAX_DOWNLOAD
        } else {
            0
        };
        let budget = transfer::reserve(MAX_UPLOAD - remaining + download_limit).await?;
        for (path, local) in files {
            let local = local.snapshot(budget.clone()).await?;
            let skill_path = std::path::Path::new(path)
                .strip_prefix(service.root)
                .unwrap_or(std::path::Path::new(path));
            let filename = if family == Family::Skills
                && !skill_path.is_absolute()
                && skill_path
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                skill_path.to_string_lossy().replace('\\', "/")
            } else {
                std::path::Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("input")
                    .to_owned()
            };
            let field = if family == Family::Skills {
                "files[]"
            } else if family == Family::Platform && input.resource.as_deref() == Some("uploads") {
                "data"
            } else if family == Family::Platform
                && input.resource.as_deref() == Some("audio/voices")
            {
                "audio_sample"
            } else if family == Family::Platform
                && input.resource.as_deref() == Some("audio/voice_consents")
            {
                "recording"
            } else {
                "file"
            };
            let mime = multipart::file_mime(&filename);
            form = form.part(field, local.part(filename, mime)?);
        }
        req = req.multipart(form);
        transfer_budget = Some(budget);
    } else if route.method != reqwest::Method::GET && route.method != reqwest::Method::DELETE {
        req = req.json(&body);
    }
    let req = req
        .build()
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    let request_started_at = std::time::Instant::now();
    let response = client.execute(req).await.map_err(|error| {
        request_error(
            family,
            &route.method,
            official_service::provider_transport_error(
                service.provider,
                "resource API",
                &error,
                Some(&service.connection),
            ),
        )
    })?;
    if response.status().is_success() {
        let request_id = || {
            official_service::response_request_id(response.headers(), &service.connection.headers)
        };
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|header| header.to_str().ok());
        if mime.is_some_and(|mime| mime.contains("text/event-stream")) {
            if !(1..=50).contains(&input.wait_seconds) {
                return Err(invalid("wait_seconds must be 1..50 for event streams"));
            }
            let request_id = request_id();
            let mut value = read_events(response, input.wait_seconds).await?;
            value["request_id"] = json!(request_id);
            return Ok(ResourceResponse::unmeasured(value));
        }
        let transcript =
            family == Family::Transcription && !mime.is_some_and(|mime| mime.contains("json"));
        if route.binary || route.action == Action::Results || transcript {
            let mime = mime
                .unwrap_or(if route.action == Action::Results {
                    "application/x-ndjson"
                } else if transcript {
                    "text/plain"
                } else {
                    "application/octet-stream"
                })
                .to_owned();
            let options = Download {
                batch_results: route.action == Action::Results && service.provider == "claude",
                transcript,
                mime,
                request_id: request_id(),
            };
            return Ok(options
                .persist(service, target, response, transfer_budget)
                .await);
        }
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            let mut receipt = json!({"request_id": request_id()});
            let fact = if route.method == reqwest::Method::DELETE {
                "deleted"
            } else {
                "acknowledged"
            };
            receipt[fact] = json!(true);
            return Ok(ResourceResponse::unmeasured(receipt));
        }
    }
    let (status, request_id, value) = official_service::read_json_response_bounded(
        response,
        service.provider,
        "resource API",
        &service.connection.headers,
    )
    .await
    .map_err(|error| request_error(family, &route.method, error))?;
    if !status.is_success() {
        let error = official_service::provider_http_error(
            service.provider,
            "resource API",
            status,
            request_id.as_deref(),
            &value,
            &service.connection.headers,
        );
        return Err(request_error(family, &route.method, error));
    }
    Ok(ResourceResponse {
        value: json!({"request_id":request_id,"response":value}),
        request_duration_ms: Some(
            request_started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
        ),
        ..ResourceResponse::default()
    })
}

// A tool invocation cannot keep a live event stream open indefinitely. Retain
// complete events at the deadline; continuation uses the provider resource ID.
async fn read_events(response: reqwest::Response, seconds: u32) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds as u64);
    let mut stream = response.bytes_stream();
    let mut data = Vec::new();
    let mut ended = false;
    loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                if data.len().saturating_add(chunk.len()) > 128 * 1024 {
                    break;
                }
                data.extend(chunk);
            }
            Ok(None) => {
                ended = true;
                break;
            }
            _ => break,
        }
    }
    Ok(decode_events(&data, ended))
}

fn decode_events(data: &[u8], ended: bool) -> Value {
    let text = String::from_utf8_lossy(data).replace("\r\n", "\n");
    let mut events = Vec::new();
    let mut envelopes = Vec::new();
    let mut cursor = None;
    let mut truncated = false;
    for frame in text
        .split_inclusive("\n\n")
        .filter(|frame| frame.ends_with("\n\n") || ended)
    {
        if events.len() == 256 {
            truncated = true;
            break;
        }
        let mut lines = Vec::new();
        let mut metadata = serde_json::Map::new();
        for line in frame.lines() {
            if line.starts_with(':') {
                continue;
            }
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match key {
                "data" => lines.push(value),
                "id" if !value.contains('\0') => {
                    cursor = Some(value.to_owned());
                    metadata.insert("id".into(), json!(value));
                }
                "event" => {
                    metadata.insert("event".into(), json!(value));
                }
                "retry" => {
                    if let Ok(ms) = value.parse::<u64>() {
                        metadata.insert("retry".into(), json!(ms));
                    }
                }
                _ => {}
            }
        }
        if lines.is_empty() {
            continue;
        }
        let data = lines.join("\n");
        if data == "[DONE]" {
            continue;
        }
        let value = serde_json::from_str(&data).unwrap_or_else(|_| json!({"data":data}));
        metadata.insert("event_index".into(), json!(events.len()));
        events.push(value);
        envelopes.push(Value::Object(metadata));
    }
    json!({"response":{"events":events,"sse_events":envelopes,"last_event_id":cursor,
        "stream_ended":ended,"partial":!ended || truncated}})
}

pub(super) async fn authorized_input(
    service: &Service<'_>,
    path: &str,
    expected: Option<&str>,
    limit: u64,
) -> Result<Vec<u8>> {
    let path = official_service::resolve_local_path(service.root, path)?;
    agena_plugin_support::sandbox_operations::read_file(
        service.host.as_ref(),
        &path,
        limit,
        expected,
    )
    .await
}

fn pending(value: &Value) -> bool {
    let value = value.get("response").unwrap_or(value);
    if value.get("error").is_some_and(|e| !e.is_null()) {
        return false;
    }
    if let Some(done) = value.get("done").and_then(Value::as_bool) {
        return !done;
    }
    let state = value
        .get("status")
        .or_else(|| value.get("processing_status"))
        .or_else(|| value.get("state"))
        .or_else(|| value.pointer("/metadata/state"))
        .and_then(Value::as_str);
    if matches!(
        state,
        Some(
            "completed"
                | "succeeded"
                | "failed"
                | "cancelled"
                | "expired"
                | "JOB_STATE_SUCCEEDED"
                | "JOB_STATE_FAILED"
                | "JOB_STATE_CANCELLED"
                | "JOB_STATE_EXPIRED"
                | "BATCH_STATE_SUCCEEDED"
                | "BATCH_STATE_FAILED"
                | "BATCH_STATE_CANCELLED"
                | "BATCH_STATE_EXPIRED"
        )
    ) {
        return false;
    }
    if value.get("done").is_none()
        && value.get("name").and_then(Value::as_str).is_some_and(|n| {
            n.starts_with("operations/") || n.contains("/operations/") || n.starts_with("batches/")
        })
        && value.get("response").is_none()
    {
        return true;
    }
    matches!(
        state,
        Some(
            "uploaded"
                | "queued"
                | "in_progress"
                | "running"
                | "pending"
                | "cancelling"
                | "validating"
                | "validating_files"
                | "finalizing"
                | "pausing"
                | "PROCESSING"
                | "VALIDATING"
                | "JOB_STATE_PENDING"
                | "JOB_STATE_RUNNING"
                | "BATCH_STATE_PENDING"
                | "BATCH_STATE_RUNNING"
        )
    )
}

/// Distinguish a successful synchronous result from a stopped, failed or
/// incomplete job. Some APIs (Claude messages, Gemini content, embeddings)
/// have no status field, while Google operations wrap the result again.
fn performance_response_succeeded(mut value: &Value) -> bool {
    loop {
        if !value.is_object()
            || value.get("error").is_some_and(|error| !error.is_null())
            || value
                .get("incomplete_details")
                .is_some_and(|details| !details.is_null())
            || value.get("done").and_then(Value::as_bool) == Some(false)
        {
            return false;
        }
        let state = value
            .get("status")
            .or_else(|| value.get("processing_status"))
            .or_else(|| value.get("state"))
            .or_else(|| value.pointer("/metadata/state"));
        if let Some(state) = state.filter(|state| !state.is_null())
            && !matches!(
                state.as_str(),
                Some("completed" | "succeeded" | "JOB_STATE_SUCCEEDED" | "BATCH_STATE_SUCCEEDED")
            )
        {
            return false;
        }
        if value
            .get("stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| !matches!(reason, "end_turn" | "stop_sequence"))
            || value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
                .is_some_and(|reason| reason != "BLOCK_REASON_UNSPECIFIED")
            || value
                .get("candidates")
                .and_then(Value::as_array)
                .is_some_and(|candidates| {
                    candidates.iter().any(|candidate| {
                        candidate
                            .get("finishReason")
                            .or_else(|| candidate.get("finish_reason"))
                            .and_then(Value::as_str)
                            .is_some_and(|reason| reason != "STOP")
                    })
                })
            || value
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|choices| {
                    choices.iter().any(|choice| {
                        choice
                            .get("finish_reason")
                            .and_then(Value::as_str)
                            .is_some_and(|reason| {
                                !matches!(reason, "stop" | "tool_calls" | "function_call")
                            })
                    })
                })
        {
            return false;
        }
        match value.get("response") {
            Some(response) => value = response,
            None => return true,
        }
    }
}

/// A status poll or a batch result returns another request's usage. Only the
/// successful terminal response to one synchronous model-operation creation is paired.
fn synchronous_request_duration(
    family: Family,
    input: &ResourceInput,
    response: &Value,
    duration_ms: Option<u64>,
) -> Option<u64> {
    (input
        .action
        .unwrap_or_else(|| routes::default_action(family))
        == Action::Create
        && !input.stream
        && !pending(response)
        && performance_response_succeeded(response)
        && matches!(
            family,
            Family::Inference
                | Family::Tasks
                | Family::Images
                | Family::Transcription
                | Family::Speech
                | Family::Video
                | Family::Music
                | Family::Embeddings
                | Family::Moderation
        ))
    .then_some(duration_ms)
    .flatten()
}

async fn persist_binary_field<T>(
    field: &mut String,
    persist: impl AsyncFnOnce(Vec<u8>) -> Result<T>,
) -> Result<T> {
    let decoded = if field.len() > MAX_INLINE_BINARY.div_ceil(3) * 4 {
        Err(invalid("inline output exceeds 96 MiB"))
    } else {
        STANDARD
            .decode(&*field)
            .map_err(|_| invalid("provider returned invalid base64"))
            .and_then(|bytes| {
                if bytes.len() > MAX_INLINE_BINARY {
                    Err(invalid("inline output exceeds 96 MiB"))
                } else {
                    Ok(bytes)
                }
            })
    };
    let result = match decoded {
        Ok(bytes) => persist(bytes).await,
        Err(error) => Err(error),
    };
    *field = if result.is_ok() {
        "[saved as attachment]".into()
    } else {
        "[binary payload omitted: attachment save failed]".into()
    };
    result
}

// Collect references to inline media fields; URIs remain vendor references.
fn collect_binary<'a>(value: &'a mut Value, output: &mut Vec<(String, &'a mut String)>) {
    match value {
        Value::Object(object) => {
            let mime = object
                .get("mime_type")
                .or_else(|| object.get("mimeType"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    object
                        .get("type")
                        .and_then(Value::as_str)
                        .and_then(|t| match t {
                            "audio" => Some("audio/wav".into()),
                            "video" => Some("video/mp4".into()),
                            "image" => Some("image/png".into()),
                            _ => None,
                        })
                })
                .filter(|m| {
                    m.starts_with("image/") || m.starts_with("audio/") || m.starts_with("video/")
                });
            let image_call =
                object.get("type").and_then(Value::as_str) == Some("image_generation_call");
            // Preserve the preferred attachment order for output_path.
            let [mut image, mut data, mut result] = [None, None, None];
            let mut children = Vec::new();
            for (key, child) in object {
                match child {
                    Value::String(encoded) => match key.as_str() {
                        "b64_json" => image = Some(("image/png".into(), encoded)),
                        "data" => data = mime.clone().map(|mime| (mime, encoded)),
                        "result" => {
                            result = mime
                                .clone()
                                .or_else(|| image_call.then(|| "image/png".into()))
                                .map(|mime| (mime, encoded));
                        }
                        _ => {}
                    },
                    Value::Object(_) | Value::Array(_) => children.push(child),
                    _ => {}
                }
            }
            output.extend([image, data, result].into_iter().flatten());
            for child in children {
                collect_binary(child, output);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_binary(item, output);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod request_error_tests {
    use super::*;
    use agena_failure::{FailureImpact, RetryDirective};

    #[test]
    fn resolved_read_routes_keep_failure_identity_while_mutations_remain_uncertain() {
        let error = official_service::provider_http_error(
            "provider",
            "resource API",
            reqwest::StatusCode::NOT_FOUND,
            Some("req_fixture-49"),
            &json!({"error":{"message":"This endpoint is unavailable"}}),
            &BTreeMap::new(),
        );
        for (provider, family, input) in [
            ("chatgpt", Family::Tokens, json!({"action":"create"})),
            ("claude", Family::Tokens, json!({"action":"create"})),
            ("gemini", Family::Tokens, json!({"action":"create"})),
            ("chatgpt", Family::Files, json!({"action":"list"})),
            (
                "chatgpt",
                Family::Files,
                json!({"action":"get","id":"file_fixture"}),
            ),
        ] {
            let route =
                routes::resolve(provider, family, &serde_json::from_value(input).unwrap()).unwrap();
            let actual = request_error(family, &route.method, error.clone());
            let received: PluginError =
                serde_json::from_value(serde_json::to_value(&actual).unwrap()).unwrap();
            assert_eq!(received, error);
            assert_ne!(received.failure.impact, FailureImpact::PartialSuccess);
        }
        for (family, input) in [
            (Family::Images, json!({"action":"create"})),
            (Family::Files, json!({"action":"upload"})),
            (
                Family::Files,
                json!({"action":"delete","id":"file_fixture"}),
            ),
        ] {
            let route = routes::resolve("chatgpt", family, &serde_json::from_value(input).unwrap())
                .unwrap();
            let actual = request_error(family, &route.method, error.clone());
            assert_eq!(actual.failure.retry, RetryDirective::Never);
            assert_eq!(actual.failure.impact, FailureImpact::PartialSuccess);
            assert!(actual.failure.user.fallback.contains("HTTP 404"));
            assert!(actual.failure.user.fallback.contains("req_fixture-49"));
        }
    }
}
