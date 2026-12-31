use super::sessions::{BrowserAccess, BrowserOwner, BrowserSessions, browser_output};
use super::*;
use crate::driver::{Document, DomFormat, MAX_BODY_BYTES, ResponseBody};
use agena_domain::text::truncate_utf8_prefix;
use agena_plugin_host::sdk::{PluginErrorKind, host_api};
use serde_json::{Value, json};
use std::time::Instant;
use std::{collections::VecDeque, fmt::Write as _, io};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const CONTENT_TTL: Duration = Duration::from_secs(15 * 60);
const CONTENT_CACHE_BYTES: usize = 16 * MAX_BODY_BYTES;
const CONTENT_CACHE_ENTRIES: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "frame_id"),
    non_empty("session_id", "expression"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserEvaluateInput {
    session_id: String,
    /// JavaScript to evaluate in the page, including an async expression returning a Promise.
    #[arg(max_chars = 32768)]
    expression: String,
    /// Frame from browser.frames. The default is the main document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    /// Execution deadline in milliseconds. A still-running page may be closed on timeout.
    #[serde(default = "default_script_timeout_ms")]
    #[schemars(range(min = 50, max = 30000))]
    timeout_ms: u64,
    /// Maximum JSON bytes to return inline.
    #[serde(default = "default_script_result_bytes")]
    #[schemars(range(min = 256, max = 64000))]
    max_result_bytes: usize,
}

const fn default_script_timeout_ms() -> u64 {
    5_000
}

const fn default_script_result_bytes() -> usize {
    24_000
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum BrowserContentFormat {
    /// Visible text at capture time.
    #[default]
    Text,
    /// Serialized DOM at capture time, including dynamic changes.
    DomHtml,
    /// Captured HTTP response for the current main document navigation.
    ResponseHtml,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id", "content_id"),
    non_empty("session_id"),
    non_empty_if_present("selector", "frame_id", "content_id")
)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserContentInput {
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format: Option<BrowserContentFormat>,
    /// CSS selector or snapshot @eN for a DOM fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    selector: Option<String>,
    /// Frame ID from browser.frames. Scoped DOM reads default to the main document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    /// Read the same capture again using its content_id, next_offset and the owning session_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 64)]
    content_id: Option<String>,
    #[serde(default)]
    #[schemars(range(max = 1048576))]
    offset: usize,
    /// Maximum Unicode characters to include in this slice.
    #[serde(default = "default_content_slice_chars")]
    #[schemars(range(min = 1, max = 24000))]
    max_chars: usize,
}

const fn default_content_slice_chars() -> usize {
    8_000
}

struct ContentCapture {
    id: String,
    page: String,
    url: String,
    document: Document,
    owner: BrowserOwner,
    format: BrowserContentFormat,
    frame_id: Option<String>,
    captured_at: Instant,
    body: Arc<ResponseBody>,
}

#[derive(Default)]
pub(super) struct ContentCache {
    captures: VecDeque<Arc<ContentCapture>>,
}

impl ContentCache {
    fn get(
        &mut self,
        session_id: &str,
        content_id: &str,
        caller: &BrowserOwner,
    ) -> Option<Arc<ContentCapture>> {
        self.expire();
        self.captures
            .iter()
            .find(|capture| {
                capture.page == session_id && capture.id == content_id && &capture.owner == caller
            })
            .cloned()
    }

    fn insert(&mut self, capture: Arc<ContentCapture>) {
        self.expire();
        let mut bytes = self
            .captures
            .iter()
            .map(|capture| capture.body.text.len())
            .sum::<usize>();
        while self.captures.len() >= CONTENT_CACHE_ENTRIES
            || bytes + capture.body.text.len() > CONTENT_CACHE_BYTES
        {
            let Some(removed) = self.captures.pop_front() else {
                break;
            };
            bytes -= removed.body.text.len();
        }
        self.captures.push_back(capture);
    }

    fn expire(&mut self) {
        self.captures
            .retain(|capture| capture.captured_at.elapsed() < CONTENT_TTL);
    }

    pub(super) fn remove_page(&mut self, session_id: &str) {
        self.captures.retain(|capture| capture.page != session_id);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id"),
    non_empty("session_id", "selector"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserInspectInput {
    session_id: String,
    /// CSS selector or @eN from the latest snapshot.
    #[arg(max_chars = 4096)]
    selector: String,
    /// Frame from browser.frames. Snapshot refs can identify their own frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    /// Attribute names to retrieve, for example href, aria-label or data-state.
    #[serde(default)]
    #[schemars(length(max = 12))]
    attributes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("session_id"), non_empty("session_id"))]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserDiagnosticsInput {
    session_id: String,
    query: DiagnosticsQuery,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DiagnosticsQuery {
    Network {
        /// Continue using next_seq from a previous network query.
        #[serde(default)]
        since_seq: u64,
        #[serde(default = "default_diagnostics_limit")]
        #[schemars(range(min = 1, max = 40))]
        limit: usize,
        /// Substring filter for request URLs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 2048))]
        url_contains: Option<String>,
    },
    Request {
        /// Request ID returned by a network query for this page.
        request_id: u64,
        /// Fetch the captured text response body for this request.
        #[serde(default)]
        include_body: bool,
        #[serde(default = "default_content_slice_chars")]
        #[schemars(range(min = 1, max = 24000))]
        max_chars: usize,
    },
    Logs {
        /// Continue using next_seq from a previous log query.
        #[serde(default)]
        since_seq: u64,
        #[serde(default = "default_diagnostics_limit")]
        #[schemars(range(min = 1, max = 40))]
        limit: usize,
    },
}

const fn default_diagnostics_limit() -> usize {
    20
}

impl BrowserPlugin {
    pub(super) async fn evaluate_in_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserEvaluateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        let before = deadline
            .run(self.authorized_frame(&access.page, input.frame_id.as_deref()))
            .await
            .map_err(|_| sessions::action_timeout())??;
        let host = self.state()?.host.clone();
        let state = self.browser_state.clone();
        let input = input.clone();
        let cancellation = context.cancellation.clone();
        let callback = host_api::current_host_callback_context().unwrap_or_default();
        // Keep the page gate until a cancelled or timed-out execution is retired.
        let (cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(host_api::run_in_isolated_host_callback_context(
            callback,
            async move {
                evaluate(
                    access,
                    input,
                    state,
                    host,
                    before,
                    deadline,
                    (cancelled, cancellation),
                )
                .await
            },
        ));
        let result = worker
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        drop(cancel);
        result
    }

    pub(super) async fn read_browser_content(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserContentInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if input.content_id.is_some()
            && (input.format.is_some() || input.selector.is_some() || input.frame_id.is_some())
        {
            return Err(PluginError::invalid_params(
                "Use content_id, session_id, offset and max_chars to continue a capture",
            ));
        }
        let format = input.format.unwrap_or_default();
        if matches!(format, BrowserContentFormat::ResponseHtml)
            && (input.selector.is_some() || input.frame_id.is_some())
        {
            return Err(PluginError::invalid_params(
                "response_html reads the main document response; omit frame_id and selector",
            ));
        }
        let access = self.browser_access(context, &input.session_id).await?;
        let page = &access.page;
        page.verify_committed_url().await?;
        if let Some(id) = &input.content_id {
            let capture = self.browser_state.content.lock().await.get(&page.id, id, &access.caller)
                .ok_or_else(|| PluginError::invalid_params("Browser content is unavailable in this page. Take a fresh browser.content capture."))?;
            self.require_document_access(page, &capture.document)
                .await?;
            if !same_fetch_url(&capture.url, &capture.document.url)
                && capture.url != capture.document.url
            {
                self.require_source_access(page, &capture.url).await?;
            }
            page.verify_preview_lease().await?;
            return content_slice(&capture, input.offset, input.max_chars);
        }
        let document = self
            .authorized_frame(page, input.frame_id.as_deref())
            .await?;
        let revision = page.driver.document_revision()?;
        let (url, body) = match format {
            BrowserContentFormat::ResponseHtml => {
                match page.driver.document_response_shared().await? {
                    Ok(capture) => capture,
                    Err(status) => {
                        return Ok(browser_output(
                            "Browser content",
                            format!("Main document response HTML is {status}."),
                            json!({"session_id": page.id, "format": format, "status": status}),
                        ));
                    }
                }
            }
            BrowserContentFormat::Text | BrowserContentFormat::DomHtml => {
                let dom_format = if matches!(format, BrowserContentFormat::Text) {
                    DomFormat::Text
                } else {
                    DomFormat::Html
                };
                let (url, body) = page
                    .driver
                    .capture_dom(
                        dom_format,
                        input.selector.as_deref(),
                        input.frame_id.as_deref(),
                        MAX_BODY_BYTES,
                        Duration::from_secs(10),
                    )
                    .await?;
                (url, Arc::new(body))
            }
        };
        page.verify_committed_url().await?;
        if page.driver.document_revision()? != revision
            || page.driver.document(input.frame_id.as_deref()).await? != document
        {
            return Err(PluginError::invalid_params(
                "The page navigated while reading content. Take a fresh browser.content capture.",
            ));
        }
        if url != document.url && !same_fetch_url(&url, &document.url) {
            if !matches!(format, BrowserContentFormat::ResponseHtml) {
                return Err(sessions::document_changed());
            }
            // A history-state change can preserve a loader but change its URL.
            self.require_source_access(page, &url).await?;
        }
        page.verify_preview_lease().await?;
        let capture = Arc::new(ContentCapture {
            id: uuid::Uuid::new_v4().simple().to_string(),
            page: page.id.clone(),
            url,
            document,
            owner: access.caller.clone(),
            format,
            frame_id: input.frame_id.clone(),
            captured_at: Instant::now(),
            body,
        });
        let output = content_slice(&capture, input.offset, input.max_chars)?;
        self.browser_state.content.lock().await.insert(capture);
        Ok(output)
    }

    pub(super) async fn inspect_browser_element(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserInspectInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if input
            .attributes
            .iter()
            .any(|name| name.trim().is_empty() || name.len() > 128)
        {
            return Err(PluginError::invalid_params(
                "Attribute names must be nonempty and at most 128 bytes",
            ));
        }
        let access = self.browser_access(context, &input.session_id).await?;
        let page = &access.page;
        let before = self
            .authorized_frame(page, input.frame_id.as_deref())
            .await?;
        let shared_frames = if page.shared() {
            let frames = page.driver.documents().await?;
            for frame in &frames {
                if frame != &before {
                    self.require_document_access(page, frame).await?;
                }
            }
            Some(frames)
        } else {
            None
        };
        let data = page.driver.action(json!({
            "action": "inspect", "selector": input.selector, "attributes": input.attributes, "frameId": input.frame_id,
        }), Duration::from_secs(10)).await?;
        page.verify_committed_url().await?;
        if page.driver.document(input.frame_id.as_deref()).await? != before {
            return Err(sessions::document_changed());
        }
        if let Some(frames) = shared_frames
            && page.driver.documents().await? != frames
        {
            return Err(sessions::document_changed());
        }
        let count = data["match_count"].as_u64().unwrap_or(0);
        Ok(data_output(
            "Inspect browser element",
            format!("{count} matches"),
            json!({
                "session_id": page.id, "selector": input.selector, "frame_id": input.frame_id,
                "match_count": count, "element": data["element"],
            }),
        ))
    }

    pub(super) async fn read_browser_diagnostics(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserDiagnosticsInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let access = self.browser_access(context, &input.session_id).await?;
        let page = &access.page;
        page.verify_navigation_scope().await?;
        let (summary, mut data) = match &input.query {
            DiagnosticsQuery::Network {
                since_seq,
                limit,
                url_contains,
            } => (
                "Browser network requests",
                page.driver
                    .network_requests(*since_seq, *limit, url_contains.as_deref())?,
            ),
            DiagnosticsQuery::Request {
                request_id,
                include_body,
                max_chars,
            } => (
                "Browser request details",
                page.driver
                    .network_request(*request_id, *include_body, *max_chars)
                    .await?,
            ),
            DiagnosticsQuery::Logs { since_seq, limit } => (
                "Browser console and exceptions",
                page.driver.diagnostics_logs(*since_seq, *limit)?,
            ),
        };
        page.verify_preview_lease().await?;
        data["session_id"] = json!(page.id);
        Ok(data_output("Browser diagnostics", summary, data))
    }

    pub(super) async fn list_browser_frames(
        &self,
        context: &ToolInvokeContext<'_>,
        session_id: &str,
    ) -> SdkResult<ToolInvokeOutput> {
        let access = self.browser_access(context, session_id).await?;
        let page = &access.page;
        let documents = if page.shared() {
            let documents = page.driver.documents().await?;
            for document in &documents {
                self.require_document_access(page, document).await?;
            }
            Some(documents)
        } else {
            None
        };
        let mut data = page.driver.frames().await?;
        page.verify_committed_url().await?;
        if let Some(documents) = documents
            && page.driver.documents().await? != documents
        {
            return Err(sessions::document_changed());
        }
        data["session_id"] = json!(session_id);
        Ok(data_output(
            "Browser frames",
            "Frame IDs for the browser page",
            data,
        ))
    }
}

async fn evaluate(
    access: BrowserAccess,
    input: BrowserEvaluateInput,
    state: Arc<BrowserSessions>,
    host: Arc<dyn HostClient>,
    document: Document,
    deadline: Deadline,
    (mut cancelled, cancellation): (oneshot::Receiver<()>, CancellationToken),
) -> SdkResult<ToolInvokeOutput> {
    let page = &access.page;
    static EVALUATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let slot = deadline
        .run(EVALUATIONS.acquire())
        .await
        .map_err(|_| sessions::action_timeout())?
        .map_err(|error| PluginError::internal_error(&error))?;
    let before = deadline
        .run(page.driver.context_id(input.frame_id.as_deref()))
        .await
        .map_err(|_| sessions::action_timeout())??;
    let result = tokio::select! {
        biased;
        _ = &mut cancelled => None,
        _ = cancellation.cancelled() => None,
        result = deadline.run(page.driver.evaluate_bounded_script(
            &input.expression, input.frame_id.as_deref(), deadline.remaining()
        )) => Some(result.unwrap_or_else(|_| Err(sessions::action_timeout()))),
    };
    let mut payload = json!({"session_id": page.id, "frame_id": input.frame_id});
    let mut result = match result {
        Some(Ok(result)) => result,
        Some(Err(error)) if error.kind == PluginErrorKind::Timeout => {
            let closed = close_evaluation_page(&access, &state, host.as_ref()).await;
            payload["status"] = json!("timeout");
            payload["page_closed"] = json!(closed);
            let summary = if closed {
                "Script exceeded its deadline and Chrome closed the page. Open a page to continue."
            } else {
                "Script exceeded its deadline. Check browser.list before attempting another action."
            };
            return Ok(browser_output(
                "Evaluate JavaScript",
                summary.into(),
                payload,
            ));
        }
        Some(Err(error))
            if error
                .diagnostic_message()
                .contains("Execution was terminated") =>
        {
            payload["status"] = json!("timeout");
            payload["page_closed"] = json!(false);
            return Ok(browser_output(
                "Evaluate JavaScript",
                "Chrome terminated JavaScript at its execution deadline. Inspect the page before retrying.".into(),
                payload,
            ));
        }
        Some(Err(error)) if context_lost(error.diagnostic_message()) => {
            return context_changed(&access, payload).await;
        }
        Some(Err(error)) => return Err(error),
        None => {
            close_evaluation_page(&access, &state, host.as_ref()).await;
            return Err(PluginError::from_kind(
                PluginErrorKind::Cancelled,
                "Browser evaluation cancelled",
            ));
        }
    };
    let observed = deadline
        .run(async {
            page.verify_committed_url().await?;
            let opened = page.driver.settle_popups().await;
            let changed = page.driver.context_id(input.frame_id.as_deref()).await? != before
                || page.driver.document(input.frame_id.as_deref()).await? != document;
            page.verify_preview_lease().await?;
            Ok::<_, PluginError>((changed, opened))
        })
        .await
        .map_err(|_| sessions::action_timeout())??;
    if observed.0 {
        return context_changed(&access, payload).await;
    }
    if !observed.1.is_empty() {
        payload["opened_sessions"] = json!(observed.1);
    }
    if let Some(exception) = result.get("exceptionDetails") {
        let message = exception
            .pointer("/exception/description")
            .and_then(Value::as_str)
            .or_else(|| exception["text"].as_str())
            .unwrap_or("JavaScript execution failed");
        let timed_out = message.contains("Execution was terminated");
        let status = if timed_out { "timeout" } else { "exception" };
        payload["status"] = json!(status);
        payload["exception"] = json!({
            "message": truncate_utf8_prefix(message, 2048).text,
            "line": exception["lineNumber"].as_u64().map(|line| line + 1),
            "column": exception["columnNumber"].as_u64().map(|column| column + 1),
        });
        return Ok(data_output(
            "Evaluate JavaScript",
            "JavaScript evaluation failed",
            payload,
        ));
    }
    let value = &mut result["result"];
    payload["status"] = json!("ok");
    payload["type"] = value["type"].clone();
    if let Some(bytes) = value["oversizedBytes"].as_u64() {
        payload["status"] = json!("result_too_large");
        payload["result_bytes"] = json!(bytes);
        return Ok(data_output(
            "Evaluate JavaScript",
            "Result exceeds the inline budget. Return a smaller value.",
            payload,
        ));
    }
    let special = value["unserializableValue"]
        .as_str()
        .or_else(|| (value["type"] == "undefined").then_some("undefined"));
    if let Some(special) = special {
        payload["unserializable"] = json!(truncate_utf8_prefix(special, 512).text);
    } else if let Some(result) = value
        .as_object_mut()
        .and_then(|value| value.remove("value"))
    {
        let (result, bytes) = deadline
            .run(tokio::task::spawn_blocking(move || {
                let _slot = slot;
                let mut budget = JsonBytes::default();
                serde_json::to_writer(&mut budget, &result)
                    .map_err(|error| PluginError::internal_error(&error))?;
                Ok::<_, PluginError>((result, budget.0))
            }))
            .await
            .map_err(|_| sessions::action_timeout())?
            .map_err(|error| PluginError::internal_error(&error))??;
        if bytes > input.max_result_bytes {
            payload["status"] = json!("result_too_large");
            payload["result_bytes"] = json!(bytes);
            return Ok(data_output(
                "Evaluate JavaScript",
                "Result exceeds the inline budget. Return a smaller value.",
                payload,
            ));
        }
        payload["value"] = result;
    } else {
        payload["status"] = json!("unserializable_result");
        return Ok(data_output(
            "Evaluate JavaScript",
            "Return a JSON-serializable value from the page.",
            payload,
        ));
    }
    Ok(data_output(
        "Evaluate JavaScript",
        "JavaScript evaluation completed",
        payload,
    ))
}

#[derive(Default)]
struct JsonBytes(usize);

impl io::Write for JsonBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn same_fetch_url(left: &str, right: &str) -> bool {
    match (prepare_fetch_url(left), prepare_fetch_url(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn context_lost(message: &str) -> bool {
    message.contains("Execution context was destroyed")
        || message.contains("Cannot find context")
        || message.contains("Cannot find context with specified id")
        || message.contains("Inspected target navigated")
}

async fn context_changed(access: &BrowserAccess, mut data: Value) -> SdkResult<ToolInvokeOutput> {
    access.page.verify_preview_lease().await?;
    data["status"] = json!("context_changed");
    if !access.page.shared()
        && access.page.verify_committed_url().await.is_ok()
        && let Ok(url) = access.page.committed_url().await
    {
        data["url"] = json!(url);
    }
    Ok(data_output(
        "Evaluate JavaScript",
        "The execution context changed. Inspect the page before repeating the operation.",
        data,
    ))
}

async fn close_evaluation_page(
    access: &BrowserAccess,
    state: &BrowserSessions,
    host: &dyn HostClient,
) -> bool {
    access.cancel_requests();
    match state
        .close_locked(
            &access.page,
            BackgroundActivityStatus::Failed,
            "Browser script exceeded its execution lifetime.",
            host,
        )
        .await
    {
        Ok(()) => true,
        Err(error) => {
            log_secondary_plugin_failure("retire page after browser evaluation", &error);
            access.page.driver.disconnect();
            false
        }
    }
}

fn content_slice(
    capture: &ContentCapture,
    offset: usize,
    max_chars: usize,
) -> SdkResult<ToolInvokeOutput> {
    let slice = agena_web::page_slice(&capture.body.text, offset, max_chars)
        .map_err(PluginError::invalid_params)?;
    let summary = format!(
        "{} of {} captured characters",
        slice.returned_chars, slice.total_chars
    );
    let continuation = slice
        .next_offset
        .map(|offset| {
            format!(
                "\n\nContinue with content_id {} and offset {}.",
                capture.id, offset
            )
        })
        .unwrap_or_default();
    Ok(ToolInvokeOutput::from_parts(
        "Browser content",
        summary,
        format!("{}{}", slice.markdown, continuation),
        Some(json!({
            "session_id": capture.page, "content_id": capture.id, "format": capture.format,
            "frame_id": capture.frame_id, "url": capture.url, "status": "captured",
            "content": slice.markdown, "offset": offset, "next_offset": slice.next_offset,
            "total_chars": slice.total_chars, "returned_chars": slice.returned_chars,
            "truncated": capture.body.truncated,
        })),
        Default::default(),
        Vec::new(),
    ))
}

fn data_output(title: &str, summary: impl Into<String>, data: Value) -> ToolInvokeOutput {
    let summary = summary.into();
    let text = match title {
        "Browser diagnostics" | "Browser frames" => observation_text(&data, &summary),
        _ => data.to_string(),
    };
    ToolInvokeOutput::from_parts(
        title,
        summary,
        text,
        Some(data),
        Default::default(),
        Vec::new(),
    )
}

fn observation_text(data: &Value, heading: &str) -> String {
    let mut text = String::new();
    let string = |row: &Value, key| row[key].as_str().unwrap_or_default().to_owned();
    if let Some(frames) = data["frames"].as_array() {
        for row in frames {
            let name = if row["main"] == true {
                "main".into()
            } else {
                string(row, "name")
            };
            let _ = writeln!(
                text,
                "- {} {name}  {}",
                string(row, "frame_id"),
                string(row, "url")
            );
        }
        if data["truncated"] == true || data["detached"].as_u64().unwrap_or_default() != 0 {
            text.push_str(
                "Some frames were detached or omitted.
",
            );
        }
    }
    for row in data["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(data.get("request"))
    {
        let status = row["status"]
            .as_u64()
            .map_or_else(|| string(row, "state"), |code| code.to_string());
        let _ = writeln!(
            text,
            "- #{} {} {} · {status}",
            row["request_id"],
            string(row, "method"),
            string(row, "url")
        );
    }
    for row in data["logs"].as_array().into_iter().flatten() {
        let _ = writeln!(
            text,
            "- {} {}  {} {}",
            string(row, "level"),
            string(row, "kind"),
            string(row, "message"),
            string(row, "url")
        );
    }
    if let Some(body) = data["body"]["text"].as_str() {
        let _ = writeln!(
            text,
            "
{body}"
        );
        if data["body"]["truncated"] == true {
            text.push_str(
                "[Response body clipped]
",
            );
        }
    } else if let Some(status) = data["body"]["status"].as_str() {
        let _ = writeln!(text, "Body status · {status}");
    }
    if data["has_more"] == true {
        let _ = writeln!(text, "Continue with since_seq={}.", data["next_seq"]);
    }
    if text.is_empty() {
        let _ = write!(text, "{heading} · no observations retained");
    }
    text.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_content_entitlement_is_bound_to_its_capturing_conversation() {
        let caller = BrowserOwner {
            workspace: PathBuf::from("/same-workspace"),
            session_id: Some(1),
            acp_scope: false,
        };
        let sibling = BrowserOwner {
            session_id: Some(2),
            ..caller.clone()
        };
        let url = "https://example.test/source";
        let document = Document::from_frame(
            &json!({"id":"frame-1", "loaderId":"loader-1", "url":url}),
            None,
        )
        .unwrap();
        let mut cache = ContentCache::default();
        cache.insert(Arc::new(ContentCapture {
            id: "capture".into(),
            page: "tab".into(),
            url: url.into(),
            document: document.clone(),
            owner: caller.clone(),
            format: BrowserContentFormat::Text,
            frame_id: Some("frame-1".into()),
            captured_at: Instant::now(),
            body: Arc::new(ResponseBody {
                text: "captured text".into(),
                truncated: false,
            }),
        }));
        assert!(cache.get("tab", "capture", &sibling).is_none());
        assert!(cache.get("other-tab", "capture", &caller).is_none());
        assert_eq!(
            cache.get("tab", "capture", &caller).unwrap().document,
            document
        );
    }

    #[test]
    fn evaluation_size_counts_encoded_unicode_and_escape_bytes() {
        let value = json!({"message": "界\n\t"});
        let mut bytes = JsonBytes::default();
        serde_json::to_writer(&mut bytes, &value).unwrap();
        assert_eq!(bytes.0, serde_json::to_vec(&value).unwrap().len());
    }
}
