use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use futures_core::Stream;
use futures_util::StreamExt as _;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use crate::ProviderError;
use crate::provider::credential::{
    MAX_CREDENTIAL_ATTEMPTS, ResolvedAuthMaterial, SignatureObservation,
};
use crate::provider::{CompletionResponse, ManagedCredential, should_retry_credential};
use agena_domain::{ModelId, text::truncate_scalars_prefix};
use agena_provider::CompletionStreamEvent;
use agena_provider::ProviderErrorKind;
pub use agena_provider::{ChatStreamChunk, ResponsesToolEvent, ResponsesToolEventKind};
use agena_provider::{CompletionToolCall, ToolStreamAccumulator};
pub use agena_provider::{
    auth_header_value, ensure_header_case_insensitive, insert_header_case_insensitive,
    merge_json_object_patch_map, merge_provider_metadata, merged_request_headers,
    normalize_base_url, normalize_optional_text, optional_non_empty, prompt_cache_header_entries,
    provider_metadata_value_is_meaningful, request_shape_fingerprint,
};

/// Tracing target used for sanitized adapter HTTP request/response diagnostics.
pub const ADAPTER_LOG_TARGET: &str = "agena::adapter";
const ADAPTER_LOG_STRING_LIMIT: usize = 2_048;
static REQUEST_CODECS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
static RESPONSE_CODECS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
const INLINE_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_PROVIDER_JSON_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum error response body size (1 MiB) read when classifying HTTP failures.
pub const MAX_PROVIDER_ERROR_RESPONSE_BYTES: usize = 1024 * 1024;

/// Credential-bearing redirects may only follow the original HTTP origin.
pub fn same_origin_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many same-origin provider redirects")
        } else if attempt.previous().first().is_some_and(|url| {
            let target = attempt.url();
            same_provider_origin(url, target)
                && target.username().is_empty()
                && target.password().is_none()
        }) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Returns `true` if `left` and `right` share the same HTTP/HTTPS scheme, host, and effective port.
pub fn same_provider_origin(left: &url::Url, right: &url::Url) -> bool {
    matches!(left.scheme(), "http" | "https")
        && left.scheme() == right.scheme()
        && left.host() == right.host()
        && left.port_or_known_default() == right.port_or_known_default()
}

/// Append HTTP path segments while retaining the configured query parameters.
pub fn append_provider_url_path(base: &str, path: &str) -> Result<String, ProviderError> {
    let mut url =
        url::Url::parse(base).map_err(|_| ProviderError::Config("invalid provider URL".into()))?;
    append_url_path_segments(&mut url, path)?;
    Ok(url.into())
}

/// Appends non-empty slash-separated segments from `path` onto `url` and clears any fragment.
pub fn append_url_path_segments(url: &mut url::Url, path: &str) -> Result<(), ProviderError> {
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err(ProviderError::Config(
            "provider URL must have an HTTP origin".into(),
        ));
    }
    url.path_segments_mut()
        .map_err(|_| ProviderError::Config("provider URL has no path segments".into()))?
        .pop_if_empty()
        .extend(path.split('/').filter(|segment| !segment.is_empty()));
    url.set_fragment(None);
    Ok(())
}

fn pretty_adapter_log_json(value: &serde_json::Value, context: &str) -> String {
    match serde_json::to_string_pretty(value) {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(
                target: ADAPTER_LOG_TARGET,
                operation = context,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    context,
                    &error,
                ),
                "sanitized adapter diagnostic JSON could not be serialized"
            );
            "<sanitized JSON serialization failed>".to_owned()
        }
    }
}

tokio::task_local! {
    static REQUEST_CANCELLATION: Option<tokio_util::sync::CancellationToken>;
    static REQUEST_HEADER_HOOK: Arc<dyn ProviderRequestHeaderHook>;
    static PROTECTED_HEADER_NAMES: Vec<String>;
}

/// Request-scoped provider header policy. A single request captures one plugin
/// generation; concurrent sessions and reloads cannot replace each other's
/// header policy.
pub trait ProviderRequestHeaderHook: Send + Sync {
    /// Resolves effective non-credential headers for an outgoing request to `provider_id`.
    fn resolve(
        &self,
        provider_id: &str,
        headers: BTreeMap<String, String>,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<BTreeMap<String, String>, ProviderError>>
                + Send
                + '_,
        >,
    >;
}

/// Runs `future` with `hook` installed as the task-local provider request header policy.
pub async fn with_request_header_hook<F: std::future::Future>(
    hook: Arc<dyn ProviderRequestHeaderHook>,
    future: F,
) -> F::Output {
    REQUEST_HEADER_HOOK.scope(hook, future).await
}

/// Propagate cancellation to a scoped header policy for one provider call.
pub async fn with_request_cancellation<F>(
    cancellation: Option<tokio_util::sync::CancellationToken>,
    future: F,
) -> F::Output
where
    F: std::future::Future,
{
    REQUEST_CANCELLATION.scope(cancellation, future).await
}

fn current_request_cancellation() -> Option<tokio_util::sync::CancellationToken> {
    REQUEST_CANCELLATION
        .try_with(|cancellation| cancellation.clone())
        .ok()
        .flatten()
}

/// Pure header projection. Async transports resolve the potentially blocking
/// plugin hook separately, after the request has been prepared.
pub fn configured_request_headers(
    extra_headers: &HashMap<String, String>,
) -> BTreeMap<String, String> {
    extra_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Resolves request headers through the active task-local header hook, protecting default credential headers.
pub async fn resolved_request_headers_async(
    provider_id: &str,
    headers: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ProviderError> {
    resolved_request_headers_with_protected_async(provider_id, headers, &[]).await
}

/// Resolves request headers through the active task-local header hook while preserving `protected` headers.
pub async fn resolved_request_headers_with_protected_async(
    provider_id: &str,
    headers: BTreeMap<String, String>,
    protected: &[&str],
) -> Result<BTreeMap<String, String>, ProviderError> {
    let Ok(hook) = REQUEST_HEADER_HOOK.try_with(Arc::clone) else {
        return Ok(headers);
    };
    // Authentication headers belong to the provider, not to presentation
    // plugins. Preserve them independently of the mutable request view.
    let mut credentials = BTreeMap::new();
    let mut visible = BTreeMap::new();
    for (name, value) in headers {
        if is_protected_credential_header(&name, protected) {
            credentials.insert(name, value);
        } else {
            visible.insert(name, value);
        }
    }
    let mut resolved = hook
        .resolve(provider_id, visible, current_request_cancellation())
        .await?;
    if resolved.keys().any(|key| {
        is_protected_credential_header(key, protected)
            || credentials
                .keys()
                .any(|name| name.eq_ignore_ascii_case(key))
    }) {
        return Err(ProviderError::Config(
            "chat.headers hooks cannot set authentication or credential headers".into(),
        ));
    }
    resolved.extend(credentials);
    Ok(resolved)
}

/// Applies the task-local header hook to `builder` and executes the HTTP request.
pub async fn send_request_builder(
    provider_id: &str,
    builder: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ProviderError> {
    send_request_builder_with_protected(provider_id, builder, &[]).await
}

/// Applies the task-local header hook while preserving `protected` headers, then executes the request.
pub async fn send_request_builder_with_protected(
    provider_id: &str,
    builder: reqwest::RequestBuilder,
    protected: &[&str],
) -> Result<reqwest::Response, ProviderError> {
    let (client, request) = builder.build_split();
    let mut request = request?;
    apply_request_header_policy(provider_id, &mut request, protected).await?;
    Ok(client.execute(request).await?)
}

async fn apply_request_header_policy(
    provider_id: &str,
    request: &mut reqwest::Request,
    protected: &[&str],
) -> Result<(), ProviderError> {
    if REQUEST_HEADER_HOOK.try_with(|_| ()).is_err() {
        return Ok(());
    }
    let (mut visible, mut preserved) = (
        reqwest::header::HeaderMap::new(),
        reqwest::header::HeaderMap::new(),
    );
    for (name, value) in request.headers() {
        let target = if is_protected_credential_header(name.as_str(), protected) {
            &mut preserved
        } else {
            &mut visible
        };
        target.append(name, value.clone());
    }
    let headers = resolved_request_headers_with_protected_async(
        provider_id,
        text_headers(&visible)?,
        protected,
    )
    .await?;
    for (name, value) in headers {
        set_request_header(&mut preserved, &name, &value, false)?;
    }
    *request.headers_mut() = preserved;
    Ok(())
}

fn text_headers(
    headers: &reqwest::header::HeaderMap,
) -> Result<BTreeMap<String, String>, ProviderError> {
    let mut text = BTreeMap::<String, String>::new();
    for (name, value) in headers {
        let value = value
            .to_str()
            .map_err(|error| ProviderError::Config(error.to_string()))?;
        text.entry(name.as_str().to_owned())
            .and_modify(|combined| {
                combined.push(',');
                combined.push_str(value);
            })
            .or_insert_with(|| value.to_owned());
    }
    Ok(text)
}

fn set_request_header(
    headers: &mut reqwest::header::HeaderMap,
    name: &str,
    value: &str,
    sensitive: bool,
) -> Result<(), ProviderError> {
    let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
        .map_err(|error| ProviderError::Config(error.to_string()))?;
    let mut value = reqwest::header::HeaderValue::from_str(value)
        .map_err(|error| ProviderError::Config(error.to_string()))?;
    value.set_sensitive(sensitive);
    headers.insert(name, value);
    Ok(())
}

/// Attaches every `(key, value)` entry in `headers` to `req`.
pub fn apply_resolved_request_headers(
    mut req: reqwest::RequestBuilder,
    headers: &BTreeMap<String, String>,
) -> reqwest::RequestBuilder {
    for (key, value) in headers {
        req = req.header(key.as_str(), value.as_str());
    }
    req
}

/// Serializes `body` to JSON and merges `patch`, ignoring protocol-owned top-level fields.
pub fn serialize_request_body_with_patch(
    body: &impl serde::Serialize,
    patch: &BTreeMap<String, serde_json::Value>,
) -> Result<serde_json::Value, ProviderError> {
    let mut value = serde_json::to_value(body).map_err(ProviderError::from)?;
    // These are top-level protocol fields owned by the typed request.
    let patch = patch
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "parallel_tool_calls" | "stream" | "model" | "messages"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    if patch.is_empty() {
        return Ok(value);
    }
    let serde_json::Value::Object(target) = &mut value else {
        return Err(ProviderError::Config(
            "request body patch can only be applied to JSON object bodies".to_owned(),
        ));
    };

    merge_json_object_patch_map(target, &patch);
    Ok(value)
}

/// Owned wire body, encoded once before credential retries. Bytes clones are
/// shared handles; diagnostic preparation also happens on the codec worker.
#[derive(Clone)]
pub struct PreparedJsonBody {
    json: Arc<OnceLock<serde_json::Value>>,
    bytes: bytes::Bytes,
    fingerprint: Option<String>,
    trace_body: Option<String>,
}

impl std::ops::Deref for PreparedJsonBody {
    type Target = serde_json::Value;
    fn deref(&self) -> &Self::Target {
        self.json.get_or_init(|| {
            serde_json::from_slice(&self.bytes).expect("prepared provider body is serialized JSON")
        })
    }
}

impl PreparedJsonBody {
    /// Returns a cheap cloned `Bytes` handle to the pre-encoded JSON payload.
    pub fn bytes(&self) -> bytes::Bytes {
        self.bytes.clone()
    }

    fn prepare(json: serde_json::Value) -> Result<Self, ProviderError> {
        let bytes = bytes::Bytes::from(serde_json::to_vec(&json)?);
        let fingerprint = tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG)
            .then(|| request_shape_fingerprint(&json));
        let trace_body =
            tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE).then(|| {
                pretty_adapter_log_json(
                    &sanitize_json_value(&json),
                    "serialize adapter request body",
                )
            });
        Ok(Self {
            json: Arc::new(OnceLock::from(json)),
            bytes,
            fingerprint,
            trace_body,
        })
    }
}

/// Encodes `body` with `patch` on the blocking request-codec worker pool.
pub async fn prepare_request_body<T: serde::Serialize + Send + 'static>(
    body: T,
    patch: BTreeMap<String, serde_json::Value>,
) -> Result<PreparedJsonBody, ProviderError> {
    REQUEST_CODECS
        .run(move || prepare_request_body_sync(&body, &patch))
        .await
        .map_err(|error| {
            ProviderError::Internal(format!("provider request codec worker failed: {error}"))
        })?
}

/// Use only within an already admitted blocking worker or synchronous code.
/// Async callers should use `prepare_request_body` or `prepare_request_with`.
pub fn prepare_request_body_sync(
    body: &impl serde::Serialize,
    patch: &BTreeMap<String, serde_json::Value>,
) -> Result<PreparedJsonBody, ProviderError> {
    if patch.is_empty() && !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        let bytes = bytes::Bytes::from(serde_json::to_vec(body)?);
        let fingerprint = tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG)
            .then(|| {
                use sha2::{Digest, Sha256};
                hex::encode(Sha256::digest(&bytes))
            });
        return Ok(PreparedJsonBody {
            json: Arc::new(OnceLock::new()),
            bytes,
            fingerprint,
            trace_body: None,
        });
    }
    PreparedJsonBody::prepare(serialize_request_body_with_patch(body, patch)?)
}

/// Owned provider-specific projection, including any prompt/media copies and
/// request encoding. No async driver or network operation belongs in the closure.
pub async fn prepare_request_with<T: Send + 'static>(
    build: impl FnOnce() -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    REQUEST_CODECS.run(build).await.map_err(|error| {
        ProviderError::Internal(format!(
            "provider request preparation worker failed: {error}"
        ))
    })?
}

/// Project an owned, decoded response on the response pool when its payload
/// copies or artifact preparation would otherwise monopolize an async worker.
pub async fn project_response_with<T: Send + 'static>(
    project: impl FnOnce() -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    RESPONSE_CODECS.run(project).await.map_err(|error| {
        ProviderError::Internal(format!(
            "provider response projection worker failed: {error}"
        ))
    })?
}

// ─── HTTP response helpers ────────────────────────────────────────────────────

async fn response_bytes_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
    context: &str,
) -> Result<Vec<u8>, ProviderError> {
    let limit_error = || {
        ProviderError::classified(
            "response",
            ProviderErrorKind::MalformedResponse,
            format!("{context} exceeds the {max_bytes}-byte response limit"),
            false,
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(limit_error());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        tokio::task::consume_budget().await;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(limit_error());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Reads an HTTP response body as UTF-8 text up to `max_bytes`.
pub async fn response_text_bounded(
    response: reqwest::Response,
    max_bytes: usize,
    context: &str,
) -> Result<String, ProviderError> {
    let body = response_bytes_bounded(response, max_bytes, context).await?;
    let inline = body.len() < INLINE_RESPONSE_BYTES;
    let context = context.to_owned();
    let decode = move || {
        String::from_utf8(body).map_err(|_| {
            ProviderError::classified(
                "response",
                ProviderErrorKind::MalformedResponse,
                format!("{context} is not UTF-8 text"),
                true,
            )
        })
    };
    if inline {
        return decode();
    }
    RESPONSE_CODECS.run(decode).await.map_err(|error| {
        ProviderError::Internal(format!("provider UTF-8 worker failed: {error}"))
    })?
}

/// Validates HTTP status and JSON content type, logs diagnostics, and deserializes the response into `T`.
pub async fn parse_json_response_logged<T: DeserializeOwned + Send + 'static>(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    response: reqwest::Response,
) -> Result<T, ProviderError> {
    if !response.status().is_success() {
        return Err(http_status_error_from_response_logged(
            provider_id,
            adapter_kind,
            operation,
            response,
        )
        .await);
    }

    ensure_response_content_type(provider_id, &response, "application/json")?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response_bytes_bounded(
        response,
        MAX_PROVIDER_JSON_RESPONSE_BYTES,
        "provider JSON response",
    )
    .await?;
    let inline = body.len() < INLINE_RESPONSE_BYTES;
    let provider_id = provider_id.to_owned();
    let adapter_kind = adapter_kind.to_owned();
    let operation = operation.to_owned();
    let decode = move || {
        let text = std::str::from_utf8(&body).map_err(|_| {
            ProviderError::classified(
                &provider_id,
                ProviderErrorKind::MalformedResponse,
                "provider returned a non-UTF-8 JSON response",
                true,
            )
        })?;
        adapter_log_http_response_text(
            &provider_id,
            &adapter_kind,
            &operation,
            status,
            &headers,
            text,
        );
        serde_json::from_str(text)
            .map_err(|error| malformed_json(&provider_id, "JSON response", &error))
    };
    if inline {
        return decode();
    }
    RESPONSE_CODECS.run(decode).await.map_err(|error| {
        ProviderError::Internal(format!("provider response codec worker failed: {error}"))
    })?
}

fn malformed_json(provider_id: &str, context: &str, error: &serde_json::Error) -> ProviderError {
    ProviderError::classified(
        provider_id,
        ProviderErrorKind::MalformedResponse,
        format!(
            "invalid {context}: {:?} at line {} column {}",
            error.classify(),
            error.line(),
            error.column()
        ),
        true,
    )
}

/// Verifies that `response` has a `Content-Type` header matching `expected_prefix`.
pub fn ensure_response_content_type(
    provider_id: &str,
    response: &reqwest::Response,
    expected_prefix: &str,
) -> Result<(), ProviderError> {
    let actual = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("<missing>");
    if actual
        .split(';')
        .next()
        .map(str::trim)
        .is_some_and(|value| value.eq_ignore_ascii_case(expected_prefix))
    {
        return Ok(());
    }

    Err(ProviderError::classified(
        provider_id,
        ProviderErrorKind::MalformedResponse,
        format!("provider returned an unexpected content type (expected {expected_prefix})"),
        true,
    ))
}

/// Deserializes a `serde_json::Value` into `T`, mapping errors to `ProviderErrorKind::MalformedResponse`.
pub fn parse_json_value<T: DeserializeOwned>(
    provider_id: &str,
    context: &str,
    value: serde_json::Value,
) -> Result<T, ProviderError> {
    serde_json::from_value(value).map_err(|error| malformed_json(provider_id, context, &error))
}

/// Decode an owned transport frame directly from its bytes.
pub async fn parse_json_frame<T: DeserializeOwned + Send + 'static>(
    provider_id: &str,
    context: &str,
    bytes: bytes::Bytes,
) -> Result<T, ProviderError> {
    if bytes.len() > MAX_PROVIDER_JSON_RESPONSE_BYTES {
        return Err(ProviderError::classified(
            provider_id,
            ProviderErrorKind::MalformedResponse,
            format!("{context} exceeds the {MAX_PROVIDER_JSON_RESPONSE_BYTES}-byte frame limit"),
            false,
        ));
    }
    let inline = bytes.len() < INLINE_RESPONSE_BYTES;
    let provider_id = provider_id.to_owned();
    let context = context.to_owned();
    let decode = move || {
        serde_json::from_slice(&bytes)
            .map_err(|error| malformed_json(&provider_id, &context, &error))
    };
    if inline {
        return decode();
    }
    RESPONSE_CODECS.run(decode).await.map_err(|error| {
        ProviderError::Internal(format!("provider frame codec worker failed: {error}"))
    })?
}

/// Classify a provider JSON stream error (SSE / JSON-lines) into a
/// [`ProviderError`] carrying the real provider id. Transport/body errors map
/// to `ProviderError::Http` (retryable for timeout/connect/body/decode); a
/// malformed payload is treated as transient and retryable
/// (`MalformedResponse`) so the registry's backoff loop resamples the request
/// instead of failing the run immediately.
pub fn json_stream_error(
    provider_id: &str,
    error: crate::ProviderJsonStreamError,
) -> ProviderError {
    match error {
        crate::ProviderJsonStreamError::Http(error) => error.into(),
        crate::ProviderJsonStreamError::Worker(error) => {
            ProviderError::Internal(format!("provider stream decoder worker failed: {error}"))
        }
        crate::ProviderJsonStreamError::InvalidJson { format, source } => {
            malformed_json(provider_id, format, &source)
        }
        error => ProviderError::classified(
            provider_id,
            ProviderErrorKind::MalformedResponse,
            error.to_string(),
            !matches!(
                error,
                crate::ProviderJsonStreamError::FrameLimit { .. }
                    | crate::ProviderJsonStreamError::AccumulatorLimit { .. }
            ),
        ),
    }
}

/// Reads and logs an error HTTP response body and classifies it into a `ProviderError`.
pub async fn http_status_error_from_response_logged(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    response: reqwest::Response,
) -> ProviderError {
    let status = response.status();
    let headers = response.headers().clone();
    let raw_body = response_text_bounded(
        response,
        MAX_PROVIDER_ERROR_RESPONSE_BYTES,
        "provider error response",
    )
    .await
    .unwrap_or_default();
    let provider_id = provider_id.to_owned();
    let adapter_kind = adapter_kind.to_owned();
    let operation = operation.to_owned();
    RESPONSE_CODECS
        .run(move || {
            adapter_log_http_response_text(
                &provider_id,
                &adapter_kind,
                &operation,
                status,
                &headers,
                &raw_body,
            );
            classify_http_response_error(&provider_id, status, &headers, &raw_body)
        })
        .await
        .unwrap_or_else(|error| {
            ProviderError::Internal(format!("provider error codec worker failed: {error}"))
        })
}

fn response_header_value(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Logs a sanitized debug/trace summary of an outgoing HTTP request with a `PreparedJsonBody`.
pub fn adapter_log_http_request_prepared<I, K, V>(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    method: &str,
    url: &str,
    headers: I,
    body: Option<&PreparedJsonBody>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    adapter_log_http_request_prepared_with_protected(
        provider_id,
        adapter_kind,
        operation,
        method,
        url,
        headers,
        body,
        &[],
    );
}

/// Logs a sanitized debug/trace summary of an outgoing HTTP request, redacting `protected` headers.
#[allow(clippy::too_many_arguments)]
pub fn adapter_log_http_request_prepared_with_protected<I, K, V>(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    method: &str,
    url: &str,
    headers: I,
    body: Option<&PreparedJsonBody>,
    protected: &[&str],
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    if !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }
    let sanitized_url = sanitize_url(url);
    let sanitized_headers = sanitize_headers(headers, protected);
    let header_count = sanitized_headers
        .as_object()
        .map(|object| object.len())
        .unwrap_or_default();
    tracing::debug!(target: ADAPTER_LOG_TARGET,
        provider = provider_id, adapter = adapter_kind, operation, method,
        url = sanitized_url.as_str(), header_count, has_body = body.is_some(),
        body_fingerprint = body.and_then(|body| body.fingerprint.as_deref()).unwrap_or(""),
        "adapter http request");
    if tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        let headers_json =
            pretty_adapter_log_json(&sanitized_headers, "serialize adapter request headers");
        tracing::trace!(target: ADAPTER_LOG_TARGET,
            provider = provider_id, adapter = adapter_kind, operation,
            request_headers = headers_json.as_str(),
            request_body = body.and_then(|body| body.trace_body.as_deref()).unwrap_or(""),
            "adapter http request payload");
    }
}

/// Logs a sanitized debug/trace summary of an outgoing HTTP request with a JSON `Value` body.
pub fn adapter_log_http_request_json<I, K, V>(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    method: &str,
    url: &str,
    headers: I,
    body: Option<&serde_json::Value>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    adapter_log_http_request_json_with_protected(
        provider_id,
        adapter_kind,
        operation,
        method,
        url,
        headers,
        body,
        &[],
    );
}

/// Logs a sanitized debug/trace summary of an outgoing JSON HTTP request, redacting `protected` headers.
#[allow(clippy::too_many_arguments)]
pub fn adapter_log_http_request_json_with_protected<I, K, V>(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    method: &str,
    url: &str,
    headers: I,
    body: Option<&serde_json::Value>,
    protected: &[&str],
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    if !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }

    let sanitized_url = sanitize_url(url);
    let sanitized_headers = sanitize_headers(headers, protected);
    let body_fingerprint = body.map(request_shape_fingerprint);
    let header_count = sanitized_headers
        .as_object()
        .map(|object| object.len())
        .unwrap_or_default();

    tracing::debug!(
        target: ADAPTER_LOG_TARGET,
        provider = provider_id,
        adapter = adapter_kind,
        operation,
        method,
        url = sanitized_url.as_str(),
        header_count,
        has_body = body.is_some(),
        body_fingerprint = body_fingerprint.as_deref().unwrap_or(""),
        "adapter http request"
    );

    if tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        let headers_json =
            pretty_adapter_log_json(&sanitized_headers, "serialize adapter request headers");
        let body_json = body.map(sanitize_json_value);
        let body_text = body_json
            .as_ref()
            .map(|value| pretty_adapter_log_json(value, "serialize adapter request body"))
            .unwrap_or_default();
        tracing::trace!(
            target: ADAPTER_LOG_TARGET,
            provider = provider_id,
            adapter = adapter_kind,
            operation,
            request_headers = headers_json.as_str(),
            request_body = body_text.as_str(),
            "adapter http request payload"
        );
    }
}

/// Logs a sanitized debug/trace summary when a streaming HTTP response opens.
pub fn adapter_log_http_response_open(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) {
    if !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }

    let sanitized_headers = sanitize_header_map(headers);
    let header_count = sanitized_headers
        .as_object()
        .map(|object| object.len())
        .unwrap_or_default();
    let content_type = response_header_value(headers, reqwest::header::CONTENT_TYPE.as_str())
        .unwrap_or_else(|| "<missing>".to_owned());

    tracing::debug!(
        target: ADAPTER_LOG_TARGET,
        provider = provider_id,
        adapter = adapter_kind,
        operation,
        status = status.as_u16(),
        content_type = content_type.as_str(),
        header_count,
        "adapter http response opened"
    );

    if tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        let headers_json =
            pretty_adapter_log_json(&sanitized_headers, "serialize adapter response headers");
        tracing::trace!(
            target: ADAPTER_LOG_TARGET,
            provider = provider_id,
            adapter = adapter_kind,
            operation,
            response_headers = headers_json.as_str(),
            "adapter http response headers"
        );
    }
}

/// Logs a sanitized trace entry for a decoded JSON stream event.
pub fn adapter_log_stream_event(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    event: &serde_json::Value,
) {
    if !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        return;
    }

    let sanitized = if let Some(error) = stream_error_from_event(provider_id, event) {
        serde_json::json!({ "error": provider_error_diagnostic(&error) })
    } else {
        sanitize_json_value(event)
    };
    let event_text = pretty_adapter_log_json(&sanitized, "serialize adapter stream event");
    tracing::trace!(
        target: ADAPTER_LOG_TARGET,
        provider = provider_id,
        adapter = adapter_kind,
        operation,
        stream_event = event_text.as_str(),
        "adapter stream event"
    );
}

fn adapter_log_http_response_text(
    provider_id: &str,
    adapter_kind: &str,
    operation: &str,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) {
    if !tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }

    let sanitized_headers = sanitize_header_map(headers);
    let header_count = sanitized_headers
        .as_object()
        .map(|object| object.len())
        .unwrap_or_default();
    let content_type = response_header_value(headers, reqwest::header::CONTENT_TYPE.as_str())
        .unwrap_or_else(|| "<missing>".to_owned());
    let body_chars = body.chars().count();

    tracing::debug!(
        target: ADAPTER_LOG_TARGET,
        provider = provider_id,
        adapter = adapter_kind,
        operation,
        status = status.as_u16(),
        content_type = content_type.as_str(),
        header_count,
        body_chars,
        "adapter http response"
    );

    if tracing::enabled!(target: ADAPTER_LOG_TARGET, tracing::Level::TRACE) {
        let headers_json =
            pretty_adapter_log_json(&sanitized_headers, "serialize adapter response headers");
        let body_text = if status.is_success() {
            sanitize_response_body_text(body)
        } else {
            format!("<upstream error response: {} bytes>", body.len())
        };
        tracing::trace!(
            target: ADAPTER_LOG_TARGET,
            provider = provider_id,
            adapter = adapter_kind,
            operation,
            response_headers = headers_json.as_str(),
            response_body = body_text.as_str(),
            "adapter http response payload"
        );
    }
}

fn sanitize_response_body_text(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        return serde_json::to_string_pretty(&sanitize_json_value(&value))
            .unwrap_or_else(|_| "<invalid response JSON>".to_owned());
    }
    format!("<non-JSON response: {} bytes>", body.len())
}

fn sanitize_header_map(headers: &reqwest::header::HeaderMap) -> serde_json::Value {
    sanitize_headers(
        headers.iter().filter_map(|(key, value)| {
            value
                .to_str()
                .ok()
                .map(|text| (key.as_str().to_owned(), text.to_owned()))
        }),
        &[],
    )
}

fn sanitize_headers<I, K, V>(headers: I, protected: &[&str]) -> serde_json::Value
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut map = serde_json::Map::new();
    for (key, value) in headers {
        let key = key.as_ref().to_owned();
        let value = if is_protected_credential_header(&key, protected) {
            redacted_marker(value.as_ref().len())
        } else {
            truncate_for_log(value.as_ref())
        };
        map.insert(key, serde_json::Value::String(value));
    }
    serde_json::Value::Object(map)
}

fn sanitize_url(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return "<invalid provider URL>".to_owned();
    };

    parsed.set_query(None);
    parsed.set_fragment(None);
    let _ = parsed.set_password(None);
    let _ = parsed.set_username("");

    truncate_for_log(parsed.as_str())
}

fn sanitize_json_value(value: &serde_json::Value) -> serde_json::Value {
    sanitize_json_value_with_key(None, value)
}

fn sanitize_json_value_with_key(
    key_hint: Option<&str>,
    value: &serde_json::Value,
) -> serde_json::Value {
    if key_hint.is_some_and(is_sensitive_key) {
        return serde_json::Value::String(redacted_marker(serialized_len(value)));
    }

    match value {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        sanitize_json_value_with_key(Some(key.as_str()), value),
                    )
                })
                .collect(),
        ),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| sanitize_json_value_with_key(key_hint, item))
                .collect(),
        ),
        serde_json::Value::String(text) => {
            serde_json::Value::String(sanitize_named_string(key_hint, text))
        }
        _ => value.clone(),
    }
}

fn sanitize_named_string(key_hint: Option<&str>, value: &str) -> String {
    if key_hint.is_some_and(is_sensitive_key) {
        return redacted_marker(value.chars().count());
    }
    truncate_for_log(value)
}

fn truncate_for_log(value: &str) -> String {
    let preview = truncate_scalars_prefix(value, ADAPTER_LOG_STRING_LIMIT);
    if !preview.truncated {
        return preview.text.to_owned();
    }

    format!(
        "{}<truncated {} chars>",
        preview.text,
        value[preview.retained_bytes..].chars().count(),
    )
}

fn redacted_marker(original_len: usize) -> String {
    format!("<redacted:{original_len}>")
}

fn serialized_len(value: &serde_json::Value) -> usize {
    match serde_json::to_string(value) {
        Ok(text) => text.chars().count(),
        Err(error) => {
            tracing::error!(
                target: ADAPTER_LOG_TARGET,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "measure sanitized adapter JSON diagnostic",
                    &error,
                ),
                "adapter JSON diagnostic length is using a debug fallback"
            );
            format!("{value:?}").chars().count()
        }
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase();
    key == "authorization"
        || key == "proxy-authorization"
        || key == "x-api-key"
        || key.contains("token")
        || key.contains("secret")
        || key.contains("signature")
        || key.contains("cookie")
        || key.contains("credential")
        || key.contains("password")
        || key.contains("auth")
        || key.ends_with("key")
        || key.contains("api_key")
}

/// Returns `true` if `name` is a credential header or listed in `protected` / task-local protected names.
pub fn is_protected_credential_header(name: &str, protected: &[&str]) -> bool {
    is_sensitive_key(name)
        || protected.iter().any(|key| name.eq_ignore_ascii_case(key))
        || PROTECTED_HEADER_NAMES
            .try_with(|names| names.iter().any(|key| name.eq_ignore_ascii_case(key)))
            .unwrap_or(false)
}

/// Sends an authenticated request with automatic `401` credential refresh and single replay.
pub async fn send_with_credential_refresh<F>(
    provider_id: &str,
    credential: &ManagedCredential,
    build: F,
) -> Result<reqwest::Response, ProviderError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
{
    send_with_auth_replay(provider_id, credential, &[], build).await
}

/// Sends an authenticated request with `protected` headers and automatic `401` credential refresh replay.
pub async fn send_with_credential_refresh_protected<F>(
    provider_id: &str,
    credential: &ManagedCredential,
    protected: &[&str],
    build: F,
) -> Result<reqwest::Response, ProviderError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
{
    send_with_auth_replay(provider_id, credential, protected, build).await
}

/// Build an unsigned request from the method's validated endpoint override, if
/// supplied. The sender applies resolved auth, runs the chat header policy, and
/// signs the final headers, URL and body digest. Only changed auth can replay a 401.
pub async fn send_with_auth_replay<F>(
    provider_id: &str,
    credential: &ManagedCredential,
    protected: &[&str],
    mut build: F,
) -> Result<reqwest::Response, ProviderError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
{
    let auth = credential.resolve_for_request().await?;
    let initial =
        prepare_authenticated_request(provider_id, credential, auth, protected, &mut build, None)
            .await?;
    let response = initial.client.execute(initial.request).await?;
    if !should_retry_credential(response.status()) || !credential.descriptor().supports_refresh {
        return Ok(response);
    }

    let signature = initial.signature.as_ref();
    let next = credential.refresh_rejected_auth(&initial.auth).await?;
    let changed = auth_changed(&initial.auth, &next, signature.is_some());
    if !changed && signature.is_none() {
        return Ok(response);
    }
    let rejected_signature = if changed { None } else { signature };
    let replay = prepare_authenticated_request(
        provider_id,
        credential,
        next,
        protected,
        &mut build,
        rejected_signature,
    )
    .await?;
    let signed_with_new_credential =
        signature
            .zip(replay.signature.as_ref())
            .is_some_and(|(old, new)| {
                old.credential_version != new.credential_version
                    || old.principal_fingerprint != new.principal_fingerprint
            });
    if auth_changed(&initial.auth, &replay.auth, signature.is_some()) || signed_with_new_credential
    {
        drop(response);
        return Ok(replay.client.execute(replay.request).await?);
    }
    Ok(response)
}

fn auth_changed(old: &ResolvedAuthMaterial, new: &ResolvedAuthMaterial, signing: bool) -> bool {
    old.differs_on_wire(new)
        || old.credential_version != new.credential_version
        || (signing
            && new.credential_version.is_none()
            && (old.principal_fingerprint != new.principal_fingerprint
                || old.expires_at_ms != new.expires_at_ms))
}

struct AuthenticatedRequest {
    client: reqwest::Client,
    request: reqwest::Request,
    auth: Arc<ResolvedAuthMaterial>,
    signature: Option<SignatureObservation>,
}

async fn prepare_authenticated_request(
    provider_id: &str,
    credential: &ManagedCredential,
    mut auth: Arc<ResolvedAuthMaterial>,
    protected: &[&str],
    build: &mut impl FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
    mut rejected_signature: Option<&SignatureObservation>,
) -> Result<AuthenticatedRequest, ProviderError> {
    for _ in 0..MAX_CREDENTIAL_ATTEMPTS {
        let protected_names = protected
            .iter()
            .map(|name| (*name).to_owned())
            .chain(auth.headers.keys().cloned())
            .collect();
        let (client, request, signature) = PROTECTED_HEADER_NAMES
            .scope(protected_names, async {
                let (client, request) = build(auth.endpoint_override.as_deref())?.build_split();
                let mut request = request?;
                for (name, value) in &auth.headers {
                    set_request_header(request.headers_mut(), name, value, true)?;
                }
                apply_auth_query_params(request.url_mut(), &auth.query_params);
                apply_request_header_policy(provider_id, &mut request, protected).await?;

                let signature = if credential.supports_request_signing() {
                    request.url_mut().set_fragment(None);
                    let body = match request.body() {
                        Some(body) => body.as_bytes().ok_or_else(|| {
                            ProviderError::Config(
                                "request signing requires a buffered HTTP body".into(),
                            )
                        })?,
                        None => &[],
                    };
                    let digest = hex::encode(Sha256::digest(body));
                    let (signed, observation) = credential
                        .sign_for_request(
                            request.method().as_str(),
                            request.url().as_str(),
                            text_headers(request.headers())?,
                            &digest,
                            rejected_signature.is_some(),
                            rejected_signature,
                        )
                        .await?;
                    for name in signed.remove_headers {
                        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                            .map_err(|error| ProviderError::Config(error.to_string()))?;
                        request.headers_mut().remove(name);
                    }
                    for (name, value) in signed.set_headers {
                        set_request_header(request.headers_mut(), &name, &value, true)?;
                    }
                    Some(observation)
                } else {
                    None
                };
                Ok::<_, ProviderError>((client, request, signature))
            })
            .await?;
        if signature
            .as_ref()
            .is_none_or(|signed| signed.credential_version == auth.credential_version)
        {
            return Ok(AuthenticatedRequest {
                client,
                request,
                auth,
                signature,
            });
        }
        // A signer can rotate the vault credential. Rebuild against the new
        // endpoint, headers and query before signing and sending the request.
        auth = credential.resolve_for_request().await?;
        rejected_signature = None;
    }
    Err(ProviderError::Provider(
        "credential changed repeatedly while signing the HTTP request".into(),
    ))
}

fn apply_auth_query_params(url: &mut url::Url, params: &BTreeMap<String, String>) {
    if params.is_empty() {
        return;
    }
    if url
        .query_pairs()
        .any(|(key, _)| params.contains_key(key.as_ref()))
    {
        let retained = url
            .query_pairs()
            .filter(|(key, _)| !params.contains_key(key.as_ref()))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        url.query_pairs_mut().clear().extend_pairs(retained);
    }
    url.query_pairs_mut().extend_pairs(params);
}

// ─── Stream aggregation ───────────────────────────────────────────────────────

/// Aggregates a `CompletionStreamEvent` stream into a single `CompletionResponse`.
pub async fn aggregate_stream<S>(
    provider_id: &str,
    _fallback_model: ModelId,
    mut stream: S,
) -> Result<CompletionResponse, ProviderError>
where
    S: Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Unpin,
{
    let mut text = String::new();
    let mut reasoning_text = String::new();
    let mut tool_calls = ToolStreamAccumulator::new();
    let mut budget = crate::StreamAccumulatorBudget::new(64 * 1024 * 1024, 1_048_576);

    while let Some(item) = stream.next().await {
        let event = item?;
        match event {
            CompletionStreamEvent::TextDelta { delta, .. } => {
                budget
                    .charge(delta.len(), 1)
                    .map_err(|error| json_stream_error(provider_id, error))?;
                text.push_str(&delta);
            }
            CompletionStreamEvent::ThinkingDelta { delta, .. } => {
                budget
                    .charge(delta.len(), 1)
                    .map_err(|error| json_stream_error(provider_id, error))?;
                reasoning_text.push_str(&delta);
            }
            CompletionStreamEvent::ToolCallDelta { .. }
            | CompletionStreamEvent::ToolCallSnapshot { .. } => {
                charge_tool_stream_event(&mut budget, provider_id, &event)?;
                tool_calls.ingest_completion_event(provider_id, &event)?;
            }
            CompletionStreamEvent::Completed {
                provider_id: pid,
                model,
                finish_reason,
                usage,
                provider_metadata,
                ..
            } => {
                let calls = tool_calls
                    .calls()
                    .map(|call| {
                        if !call.is_complete() {
                            return Err(ProviderError::classified(
                                provider_id,
                                ProviderErrorKind::MalformedResponse,
                                "stream ended with an incomplete tool call",
                                false,
                            ));
                        }
                        Ok(CompletionToolCall::Function {
                            id: call.id.unwrap_or(call.stream_key).to_owned(),
                            name: call.name.unwrap_or_default().to_owned(),
                            arguments_json: call.arguments_json.to_owned(),
                        })
                    })
                    .collect::<Result<Vec<_>, ProviderError>>()?;
                if text.is_empty()
                    && reasoning_text.is_empty()
                    && calls.is_empty()
                    && finish_reason.is_none()
                {
                    return Err(ProviderError::classified(
                        provider_id,
                        ProviderErrorKind::MalformedResponse,
                        "completed stream contains no content or finish reason",
                        true,
                    ));
                }
                return Ok(CompletionResponse {
                    provider_id: pid,
                    model,
                    text,
                    reasoning_text: (!reasoning_text.is_empty()).then_some(reasoning_text),
                    finish_reason,
                    tool_calls: calls,
                    usage: usage
                        .filter(|usage| usage != &agena_provider::CompletionUsage::default()),
                    provider_metadata,
                });
            }
            _ => {}
        }
    }

    require_terminal_stream_event(provider_id, "completion", false)?;
    unreachable!("missing completion was rejected")
}

pub(crate) fn charge_tool_stream_event(
    budget: &mut crate::StreamAccumulatorBudget,
    provider_id: &str,
    event: &CompletionStreamEvent,
) -> Result<(), ProviderError> {
    let parts = match event {
        CompletionStreamEvent::ToolCallDelta {
            stream_key,
            id,
            name,
            arguments_delta,
            ..
        } => [
            stream_key.as_str(),
            id.as_deref().unwrap_or(""),
            name.as_deref().unwrap_or(""),
            arguments_delta,
        ],
        CompletionStreamEvent::ToolCallSnapshot {
            stream_key,
            id,
            name,
            arguments_json,
            ..
        } => [
            stream_key.as_str(),
            id.as_deref().unwrap_or(""),
            name.as_deref().unwrap_or(""),
            arguments_json,
        ],
        _ => return Ok(()),
    };
    let bytes = parts
        .into_iter()
        .map(str::len)
        .fold(0, usize::saturating_add);
    budget
        .charge(bytes, 1)
        .map_err(|error| json_stream_error(provider_id, error))
}

/// Wraps a non-empty `response_id` into a JSON metadata object (`{"response_id": ...}`).
pub fn response_id_metadata(response_id: Option<String>) -> Option<serde_json::Value> {
    normalize_optional_text(response_id).map(|id| serde_json::json!({ "response_id": id }))
}

/// Attaches chat reasoning replay fields to an optional provider metadata JSON object.
pub fn provider_metadata_with_chat_reasoning_state(
    provider_metadata: Option<serde_json::Value>,
    assistant_reasoning_field: Option<&str>,
    reasoning_details: Option<serde_json::Value>,
    copilot_reasoning_opaque: Option<String>,
) -> Option<serde_json::Value> {
    let assistant_reasoning_field = assistant_reasoning_field
        .map(str::trim)
        .filter(|value| matches!(*value, "reasoning_content" | "reasoning_details"));
    let mut metadata = match provider_metadata {
        Some(serde_json::Value::Object(metadata)) => metadata,
        Some(metadata) => serde_json::Map::from_iter([("provider_metadata".to_owned(), metadata)]),
        None => serde_json::Map::new(),
    };
    if let Some(field) = assistant_reasoning_field {
        metadata.insert(
            "assistant_reasoning_field".to_owned(),
            serde_json::Value::String(field.to_owned()),
        );
    }
    if let Some(details) = reasoning_details.filter(provider_metadata_value_is_meaningful) {
        metadata.insert("openai_chat_reasoning_details".to_owned(), details);
    }
    if let Some(opaque) = copilot_reasoning_opaque.filter(|value| !value.trim().is_empty()) {
        metadata.insert(
            "copilot_reasoning_opaque".to_owned(),
            serde_json::Value::String(opaque),
        );
    }
    (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata))
}

/// Returns an error if a stream ended before emitting its terminal completion event.
pub fn require_terminal_stream_event(
    provider_id: &str,
    protocol: &str,
    terminal_seen: bool,
) -> Result<(), ProviderError> {
    if terminal_seen {
        Ok(())
    } else {
        Err(ProviderError::ProviderClassified {
            provider: provider_id.to_owned(),
            message: format!("{protocol} stream closed before a terminal response event"),
            kind: ProviderErrorKind::MalformedResponse,
            // A truncated transport is safe to retry before output. After
            // output, the registry only retries providers that explicitly
            // opt into replay-safe prefix verification.
            retryable: true,
            retry_after: None,
            should_retry: None,
        })
    }
}

// ─── OpenAI Responses API event helpers ──────────────────────────────────────

/// Extracts a classified `ProviderError` from a Chat Completions stream error event, if present.
pub fn chat_stream_error(provider_id: &str, event: &serde_json::Value) -> Option<ProviderError> {
    stream_error_from_event(provider_id, event)
}

/// Returns `true` if an OpenAI Responses SSE event is a terminal response event.
pub fn responses_is_completed(event: &serde_json::Value) -> bool {
    matches!(
        responses_event_type(event),
        Some("response.completed" | "response.incomplete" | "response.done")
    )
}

/// Extracts an incremental output text delta from an OpenAI Responses SSE event.
pub fn responses_text_delta(event: &serde_json::Value) -> Option<String> {
    let event_type = responses_event_type(event);
    if matches!(event_type, Some("response.function_call_arguments.delta")) {
        return None;
    }
    if matches!(
        event_type,
        Some("response.output_text.delta" | "response.text.delta")
    ) {
        return event
            .get("delta")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .filter(|s| !s.is_empty());
    }
    event
        .get("output_text")
        .and_then(|v| v.as_str())
        .or_else(|| {
            event
                .get("delta")
                .and_then(|v| v.as_str())
                .filter(|_| event_type.is_none())
        })
        .map(ToOwned::to_owned)
        .filter(|s| !s.is_empty())
}

/// Parses a function-call delta, completion, or output-item event from an OpenAI Responses SSE event.
pub fn responses_tool_event(
    provider_id: &str,
    event: &serde_json::Value,
) -> Result<Option<ResponsesToolEvent>, ProviderError> {
    let Some(event_type) = responses_event_type(event) else {
        return Ok(None);
    };

    if event_type == "response.function_call_arguments.delta" {
        let parsed: ResponsesFunctionArgumentsDeltaPayload = parse_json_value(
            provider_id,
            "responses function_call_arguments.delta",
            event.clone(),
        )?;
        let item_id = normalize_optional_text(parsed.item_id);
        let call_id = normalize_optional_text(parsed.call_id);
        return Ok(Some(ResponsesToolEvent {
            kind: ResponsesToolEventKind::Delta,
            output_index: parsed.output_index,
            item_id: item_id.clone(),
            call_id: call_id.clone(),
            namespace: optional_non_empty(parsed.namespace),
            name: optional_non_empty(parsed.name),
            arguments: optional_non_empty(Some(parsed.delta)),
        }));
    }

    if event_type == "response.function_call_arguments.done" {
        let parsed: ResponsesFunctionArgumentsDonePayload = parse_json_value(
            provider_id,
            "responses function_call_arguments.done",
            event.clone(),
        )?;
        let item_id = normalize_optional_text(parsed.item_id);
        let call_id = normalize_optional_text(parsed.call_id);
        return Ok(Some(ResponsesToolEvent {
            kind: ResponsesToolEventKind::Done,
            output_index: parsed.output_index,
            item_id: item_id.clone(),
            call_id: call_id.clone(),
            namespace: optional_non_empty(parsed.namespace),
            name: optional_non_empty(parsed.name),
            arguments: optional_non_empty(Some(parsed.arguments)),
        }));
    }

    if event_type == "response.output_item.added" || event_type == "response.output_item.done" {
        let parsed: ResponsesOutputItemPayload =
            parse_json_value(provider_id, "responses output_item payload", event.clone())?;
        if parsed.item.kind != "function_call" {
            return Ok(None);
        }
        let item_id = normalize_optional_text(parsed.item.id);
        let call_id = normalize_optional_text(parsed.item.call_id);
        return Ok(Some(ResponsesToolEvent {
            kind: if event_type == "response.output_item.added" {
                ResponsesToolEventKind::Added
            } else {
                ResponsesToolEventKind::Done
            },
            output_index: parsed.output_index,
            item_id: item_id.clone(),
            call_id: call_id.clone(),
            namespace: optional_non_empty(parsed.item.namespace),
            name: optional_non_empty(parsed.item.name),
            arguments: optional_non_empty(parsed.item.arguments),
        }));
    }

    Ok(None)
}

/// OpenAI Responses `response.completed` may carry an optional `end_turn`
/// boolean on the response envelope. When the model explicitly signals the
/// turn is not complete (`end_turn=false`), the session layer can continue
/// driving the model without waiting for a tool call. A missing field, a
/// non-boolean value, or a gateway that omits the field all yield `None`.
pub fn responses_end_turn(event: &serde_json::Value) -> Option<bool> {
    event
        .get("response")
        .and_then(|r| r.get("end_turn"))
        .and_then(|v| v.as_bool())
}

/// Extracts the terminal finish or incomplete reason from an OpenAI Responses SSE event.
pub fn responses_finish_reason(event: &serde_json::Value) -> Option<String> {
    normalize_optional_text(
        event
            .get("response")
            .and_then(|r| r.get("stop_reason"))
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    )
    .or_else(|| {
        normalize_optional_text(
            event
                .get("response")
                .and_then(|r| r.get("incomplete_details"))
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        )
    })
    .or_else(|| {
        normalize_optional_text(
            event
                .get("response")
                .and_then(|r| r.get("status_details"))
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        )
    })
    .or_else(|| {
        // Only treat `response.status` as a finish reason when it is
        // terminal — early events can carry `status: "in_progress"`
        // and would otherwise be latched as the final finish reason
        // even though the response continues.
        normalize_optional_text(
            event
                .get("response")
                .and_then(|r| r.get("status"))
                .and_then(|v| v.as_str())
                .filter(|status| {
                    !matches!(
                        *status,
                        "in_progress" | "queued" | "pending" | "created" | "started"
                    )
                })
                .map(ToOwned::to_owned),
        )
    })
    .or_else(|| {
        normalize_optional_text(
            event
                .get("stop_reason")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        )
    })
}

/// Extracts the raw JSON `usage` object from an OpenAI Responses SSE event.
pub fn responses_usage_value(event: &serde_json::Value) -> Option<serde_json::Value> {
    event
        .get("response")
        .and_then(|r| r.get("usage"))
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| event.get("usage").filter(|v| !v.is_null()).cloned())
}

/// Extracts the response identifier from an OpenAI Responses SSE event.
pub fn responses_response_id(event: &serde_json::Value) -> Option<String> {
    normalize_optional_text(
        event
            .get("response")
            .and_then(|r| r.get("id"))
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    )
    .or_else(|| {
        normalize_optional_text(
            event
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        )
    })
}

/// Extracts a classified `ProviderError` from an OpenAI Responses SSE error event, if present.
pub fn responses_stream_error(
    provider_id: &str,
    event: &serde_json::Value,
) -> Result<Option<ProviderError>, ProviderError> {
    Ok(stream_error_from_event(provider_id, event))
}

fn responses_event_type(event: &serde_json::Value) -> Option<&str> {
    event.get("type").and_then(|v| v.as_str())
}

mod error_classification;
pub(crate) use error_classification::provider_error_diagnostic;
use error_classification::stream_error_from_event;
pub use error_classification::{
    BILLING_REQUIRED_SUMMARY, CONTENT_FILTERED_SUMMARY, FIELD_TOO_LONG_SUMMARY,
    MEDIA_REJECTED_SUMMARY, MODEL_NOT_AVAILABLE_SUMMARY, PAYLOAD_TOO_LARGE_SUMMARY,
    REASONING_CONTENT_TOO_LONG_SUMMARY, ReqwestErrorClassification, TOOLS_UNSUPPORTED_SUMMARY,
    UNSUPPORTED_OPERATION_SUMMARY, classify_http_response_error, classify_reqwest_error,
    retry_after_from_headers, strip_request_id_tags, user_presentation_key_for_provider_summary,
};

// ─── Wire deserialization helpers ─────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ResponsesFunctionArgumentsDeltaPayload {
    delta: String,
    #[serde(default)]
    output_index: Option<usize>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsesFunctionArgumentsDonePayload {
    arguments: String,
    #[serde(default)]
    output_index: Option<usize>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsesOutputItemPayload {
    #[serde(default)]
    output_index: Option<usize>,
    item: ResponsesOutputItem,
}

#[derive(Debug, Deserialize)]
struct ResponsesOutputItem {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[cfg(test)]
mod header_hook_tests;
#[cfg(test)]
mod stream_error_tests;
