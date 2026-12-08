//! MCP tool tasks for the current extension and the 2025-11-25 wire format.

use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agena_domain::mcp_app_tools::{MCP_APP_TOOL_MESSAGE_LIMIT, McpAppTaskInput};
use agena_domain::mcp_connections::{
    McpPersistedTask, McpPersistedTaskStatus, McpTaskTransportKind,
};
use rmcp::ErrorData;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, CancelTaskParams, CancelTaskRequest,
    ClientRequest, CustomRequest, GetExtensions, GetTaskParams, GetTaskRequest, InputResponses,
    MetaObject, NumberOrString, ProgressToken, ProtocolVersion, ResultType, ServerResult, Task,
    TaskPayload, TaskStatus, UpdateTaskParams, UpdateTaskRequest,
};
use rmcp::service::{
    AssociatedRequestData, InboundStreamOrigin, Peer, RequestContext, RoleClient, ServiceError,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::elicitation::{self, IncomingRoute, McpElicitationHandler, RequestError, WireInput};
use super::{ConnectedServer, McpConnectionManager, ServerEventState};
use crate::{McpError, McpResult, McpStateStore};

const RELATED_TASK: &str = "io.modelcontextprotocol/related-task";
const DEFAULT_POLL_MS: u64 = 250;
const MIN_POLL_MS: u64 = 10;
const CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const MAX_APP_TASK_INPUTS: usize = 128;
const PERSISTED_TASKS_KEY: &str = "mcp.tasks";
const MAX_PERSISTED_TASKS: usize = 200;
const MAX_PENDING_PROGRESS_TOKENS: usize = 64;
const MAX_PENDING_UPDATES_PER_TOKEN: usize = 16;
const PENDING_PROGRESS_TTL: Duration = Duration::from_secs(5);
const MAX_PERSISTED_RESULT_BYTES: usize = 64 * 1024;

/// A real `notifications/progress` update emitted by an MCP server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpProgressUpdate {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

type ProgressCallback = Arc<dyn Fn(McpProgressUpdate) + Send + Sync>;

#[derive(Default)]
struct ProgressRegistryInner {
    subscribers: HashMap<String, ProgressCallback>,
    pending: HashMap<String, (Instant, Vec<McpProgressUpdate>)>,
}

#[derive(Default)]
pub(super) struct ProgressRegistry(Mutex<ProgressRegistryInner>);

pub(super) struct ProgressGuard {
    events: Arc<ServerEventState>,
    key: String,
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        let mut inner = self
            .events
            .progress
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.subscribers.remove(&self.key);
    }
}

fn progress_token_key(token: &ProgressToken) -> String {
    match &token.0 {
        NumberOrString::String(value) => value.to_string(),
        NumberOrString::Number(value) => value.to_string(),
    }
}

impl ProgressRegistry {
    pub(super) fn register(&self, token: &ProgressToken, callback: ProgressCallback) -> String {
        let key = progress_token_key(token);
        let replayed = {
            let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
            inner.subscribers.insert(key.clone(), Arc::clone(&callback));
            inner.pending.remove(&key).map(|(_, updates)| updates)
        };
        if let Some(updates) = replayed {
            for update in updates {
                callback(update);
            }
        }
        key
    }

    pub(super) fn dispatch(&self, token: &ProgressToken, update: McpProgressUpdate) {
        let key = progress_token_key(token);
        let subscriber = {
            let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(callback) = inner.subscribers.get(&key) {
                Some(Arc::clone(callback))
            } else {
                let now = Instant::now();
                inner.pending.retain(|_, (seen, _)| {
                    now.saturating_duration_since(*seen) <= PENDING_PROGRESS_TTL
                });
                if inner.pending.len() >= MAX_PENDING_PROGRESS_TOKENS
                    && !inner.pending.contains_key(&key)
                    && let Some(oldest) = inner
                        .pending
                        .iter()
                        .min_by_key(|(_, (seen, _))| *seen)
                        .map(|(token, _)| token.clone())
                {
                    inner.pending.remove(&oldest);
                }
                let entry = inner
                    .pending
                    .entry(key)
                    .or_insert_with(|| (now, Vec::new()));
                entry.0 = now;
                if entry.1.len() >= MAX_PENDING_UPDATES_PER_TOKEN {
                    entry.1.remove(0);
                }
                entry.1.push(update.clone());
                None
            }
        };
        if let Some(callback) = subscriber {
            callback(update);
        }
    }
}

impl ServerEventState {
    pub(super) fn register_progress(
        self: &Arc<Self>,
        token: &ProgressToken,
        callback: ProgressCallback,
    ) -> ProgressGuard {
        let key = self.progress.register(token, callback);
        ProgressGuard {
            events: Arc::clone(self),
            key,
        }
    }
}

/// Observe an asynchronous server call without moving it off its live peer.
pub struct McpTaskObserver<'a> {
    pub legacy_ttl_ms: Option<u64>,
    pub cancellation: &'a CancellationToken,
    pub progress: &'a (dyn Fn(Task) + Send + Sync),
    pub notification_progress: Option<ProgressCallback>,
    pub view: Option<&'a dyn McpTaskViewInputs>,
}

#[derive(Clone)]
pub(super) struct McpTaskPersistence {
    store: Arc<dyn McpStateStore>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedTasksDocument {
    #[serde(default)]
    tasks: Vec<McpPersistedTask>,
}

impl McpTaskPersistence {
    pub(super) fn new(store: Arc<dyn McpStateStore>, lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        Self { store, lock }
    }

    async fn load_unlocked(&self) -> McpResult<Vec<McpPersistedTask>> {
        let Some(raw) = self.store.get_json(PERSISTED_TASKS_KEY).await? else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let doc: PersistedTasksDocument = serde_json::from_str(&raw).map_err(|error| {
            McpError::Malformed(format!("corrupt persisted MCP task state: {error}"))
        })?;
        Ok(doc.tasks)
    }

    async fn save_unlocked(&self, tasks: &mut Vec<McpPersistedTask>) -> McpResult<()> {
        if tasks.len() > MAX_PERSISTED_TASKS {
            // Prune oldest terminal tasks first, then oldest overall.
            tasks.sort_by_key(|task| (task.status.is_terminal(), task.updated_at_ms));
            let excess = tasks.len() - MAX_PERSISTED_TASKS;
            let mut removed = 0usize;
            tasks.retain(|task| {
                if removed < excess && task.status.is_terminal() {
                    removed += 1;
                    false
                } else {
                    true
                }
            });
            if tasks.len() > MAX_PERSISTED_TASKS {
                let overflow = tasks.len() - MAX_PERSISTED_TASKS;
                tasks.drain(0..overflow);
            }
        }
        tasks.sort_by_key(|task| std::cmp::Reverse(task.updated_at_ms));
        let payload = serde_json::to_string(&PersistedTasksDocument {
            tasks: tasks.clone(),
        })
        .map_err(McpError::from)?;
        self.store.set_json(PERSISTED_TASKS_KEY, payload).await
    }

    pub(super) async fn upsert(&self, record: McpPersistedTask) -> McpResult<()> {
        let _guard = self.lock.lock().await;
        let mut tasks = self.load_unlocked().await.unwrap_or_default();
        if let Some(existing) = tasks
            .iter_mut()
            .find(|item| item.local_id == record.local_id)
        {
            *existing = record;
        } else {
            tasks.push(record);
        }
        self.save_unlocked(&mut tasks).await
    }

    pub(super) async fn update_by_local_id(
        &self,
        local_id: &str,
        mutate: impl FnOnce(&mut McpPersistedTask),
    ) -> McpResult<Option<McpPersistedTask>> {
        let _guard = self.lock.lock().await;
        let mut tasks = self.load_unlocked().await.unwrap_or_default();
        let updated =
            if let Some(existing) = tasks.iter_mut().find(|item| item.local_id == local_id) {
                mutate(existing);
                Some(existing.clone())
            } else {
                None
            };
        if updated.is_some() {
            self.save_unlocked(&mut tasks).await?;
        }
        Ok(updated)
    }

    pub(super) async fn list_raw(&self) -> McpResult<Vec<McpPersistedTask>> {
        let _guard = self.lock.lock().await;
        self.load_unlocked().await
    }

    pub(super) async fn get_raw(&self, local_id: &str) -> McpResult<Option<McpPersistedTask>> {
        let _guard = self.lock.lock().await;
        let tasks = self.load_unlocked().await?;
        Ok(tasks.into_iter().find(|item| item.local_id == local_id))
    }
}

fn task_status_to_persisted(status: TaskStatus) -> McpPersistedTaskStatus {
    match status {
        TaskStatus::Working => McpPersistedTaskStatus::Working,
        TaskStatus::InputRequired => McpPersistedTaskStatus::InputRequired,
        TaskStatus::Completed => McpPersistedTaskStatus::Completed,
        TaskStatus::Failed => McpPersistedTaskStatus::Failed,
        TaskStatus::Cancelled => McpPersistedTaskStatus::Cancelled,
        _ => McpPersistedTaskStatus::Working,
    }
}

fn format_request_error(error: &RequestError) -> String {
    match error {
        RequestError::Wire(error) => error.to_string(),
        RequestError::Client(error) => error.to_string(),
    }
}

fn redacted_message(server: &ConnectedServer, message: Option<String>) -> Option<String> {
    message
        .map(|text| {
            server
                .redactions
                .text(text)
                .chars()
                .take(512)
                .collect::<String>()
        })
        .filter(|text| !text.is_empty())
}

fn bounded_persisted_result(server: &ConnectedServer, result: &CallToolResult) -> Option<Value> {
    let converted = super::convert_call_tool_result(result.clone());
    let redacted = server.redactions.payload(converted).ok()?;
    let value = serde_json::to_value(redacted).ok()?;
    let encoded = serde_json::to_vec(&value).ok()?;
    if encoded.len() <= MAX_PERSISTED_RESULT_BYTES {
        Some(value)
    } else {
        Some(json!({
            "truncated": true,
            "byte_len": encoded.len(),
            "is_error": result.is_error.unwrap_or(false),
        }))
    }
}

#[derive(Clone, Default)]
struct LatestProgress(Arc<Mutex<Option<McpProgressUpdate>>>);

impl LatestProgress {
    fn record(&self, update: &McpProgressUpdate) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(update.clone());
    }

    fn snapshot(&self) -> Option<McpProgressUpdate> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct PersistedTaskTracker {
    persistence: McpTaskPersistence,
    local_id: String,
    latest_progress: LatestProgress,
}

impl PersistedTaskTracker {
    async fn create(
        persistence: &McpTaskPersistence,
        server: &ConnectedServer,
        tool_name: &str,
        protocol: &str,
        task: &Task,
        latest_progress: LatestProgress,
    ) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        let local_id = Uuid::new_v4().to_string();
        let progress = latest_progress.snapshot();
        let record = McpPersistedTask {
            local_id: local_id.clone(),
            server: server.name.clone(),
            server_task_id: Some(task.task_id.clone()),
            tool_name: tool_name.to_owned(),
            transport: server.transport,
            protocol: protocol.to_owned(),
            status: task_status_to_persisted(task.status),
            status_message: redacted_message(server, task.status_message.clone())
                .or_else(|| progress.as_ref().and_then(|p| p.message.clone())),
            progress: progress.as_ref().map(|p| p.progress),
            total: progress.as_ref().and_then(|p| p.total),
            poll_interval_ms: task.poll_interval_ms,
            created_at_ms: now,
            updated_at_ms: now,
            result: None,
            error: None,
        };
        if let Err(error) = persistence.upsert(record).await {
            tracing::warn!(server = %server.name, %error, "failed to persist MCP async task");
        }
        Self {
            persistence: persistence.clone(),
            local_id,
            latest_progress,
        }
    }

    fn for_existing(
        persistence: &McpTaskPersistence,
        local_id: String,
        latest_progress: LatestProgress,
    ) -> Self {
        Self {
            persistence: persistence.clone(),
            local_id,
            latest_progress,
        }
    }

    async fn update_task(&self, server: &ConnectedServer, task: &Task) {
        let now = chrono::Utc::now().timestamp_millis();
        let progress = self.latest_progress.snapshot();
        let message = redacted_message(server, task.status_message.clone())
            .or_else(|| progress.as_ref().and_then(|p| p.message.clone()));
        let status = task_status_to_persisted(task.status);
        let _ = self
            .persistence
            .update_by_local_id(&self.local_id, |record| {
                record.status = status;
                if message.is_some() {
                    record.status_message = message;
                }
                if let Some(progress) = progress {
                    record.progress = Some(progress.progress);
                    if progress.total.is_some() {
                        record.total = progress.total;
                    }
                }
                if task.poll_interval_ms.is_some() {
                    record.poll_interval_ms = task.poll_interval_ms;
                }
                record.updated_at_ms = now;
            })
            .await;
    }

    async fn finish_completed(&self, server: &ConnectedServer, result: &CallToolResult) {
        let now = chrono::Utc::now().timestamp_millis();
        let persisted_result = bounded_persisted_result(server, result);
        let progress = self.latest_progress.snapshot();
        let _ = self
            .persistence
            .update_by_local_id(&self.local_id, |record| {
                record.status = McpPersistedTaskStatus::Completed;
                if let Some(progress) = progress {
                    record.progress = Some(progress.progress);
                    if progress.total.is_some() {
                        record.total = progress.total;
                    }
                }
                record.result = persisted_result;
                record.error = None;
                record.updated_at_ms = now;
            })
            .await;
    }

    async fn finish_failed(&self, server: &ConnectedServer, error_message: String) {
        let now = chrono::Utc::now().timestamp_millis();
        let redacted = server
            .redactions
            .text(error_message)
            .chars()
            .take(512)
            .collect::<String>();
        let _ = self
            .persistence
            .update_by_local_id(&self.local_id, |record| {
                record.status = McpPersistedTaskStatus::Failed;
                record.error = Some(redacted);
                record.updated_at_ms = now;
            })
            .await;
    }

    async fn finish_cancelled(&self, server: &ConnectedServer, reason: Option<String>) {
        let now = chrono::Utc::now().timestamp_millis();
        let message = redacted_message(server, reason);
        let _ = self
            .persistence
            .update_by_local_id(&self.local_id, |record| {
                record.status = McpPersistedTaskStatus::Cancelled;
                if message.is_some() {
                    record.status_message = message;
                }
                record.updated_at_ms = now;
            })
            .await;
    }
}

/// Callback interface supplying interactive inputs from an MCP App view to a running task.
#[async_trait::async_trait]
pub trait McpTaskViewInputs: Send + Sync {
    fn clear_inputs(&self);

    /// Wait for input from the App while it owns the task. Returning no
    /// answers hands the outstanding requests to the host interaction path.
    async fn wait_for_inputs(
        &self,
        requests: BTreeMap<String, McpAppTaskInput>,
        cancellation: &CancellationToken,
    ) -> Option<InputResponses>;
}

fn observe(observer: Option<&McpTaskObserver<'_>>, server: &ConnectedServer, task: &Task) {
    if let Some(observer) = observer {
        let mut task = task.clone();
        // The calling bridge issues its own task ID. Keep the server ID on the
        // original peer and redact credentials from user-visible metadata.
        task.task_id.clear();
        task.created_at = server
            .redactions
            .text(task.created_at)
            .chars()
            .take(64)
            .collect();
        task.last_updated_at = server
            .redactions
            .text(task.last_updated_at)
            .chars()
            .take(64)
            .collect();
        task.status_message = task
            .status_message
            .map(|text| server.redactions.text(text).chars().take(512).collect());
        (observer.progress)(task);
    }
}

#[derive(Default)]
pub(super) struct ToolCall {
    pub(super) continuation_started: bool,
    active_task: Option<ActiveTask>,
    progress_guards: Vec<ProgressGuard>,
    persisted_tracker: Option<PersistedTaskTracker>,
    persisted_server: Option<Arc<ConnectedServer>>,
    persisted_settled: bool,
}

impl ToolCall {
    pub(super) async fn run(
        &mut self,
        server: &Arc<ConnectedServer>,
        params: CallToolRequestParams,
        handler: Option<&dyn McpElicitationHandler>,
        observer: Option<&McpTaskObserver<'_>>,
        persistence: Option<&McpTaskPersistence>,
    ) -> Result<CallToolResult, RequestError> {
        let tool_name = params.name.to_string();
        let latest_progress = LatestProgress::default();
        let observer_cb = observer.and_then(|obs| obs.notification_progress.clone());
        let progress_cb: ProgressCallback = {
            let latest = latest_progress.clone();
            Arc::new(move |update: McpProgressUpdate| {
                latest.record(&update);
                if let Some(cb) = &observer_cb {
                    cb(update);
                }
            })
        };
        let legacy_cancel = legacy_support(server, &params.name).await;
        let request = if legacy_cancel.is_some() {
            let mut wire = serde_json::to_value(params).map_err(McpError::from)?;
            wire["task"] = observer
                .and_then(|observer| observer.legacy_ttl_ms)
                .map_or_else(|| json!({}), |ttl| json!({"ttl": ttl}));
            ClientRequest::CustomRequest(CustomRequest::new("tools/call", Some(wire)))
        } else {
            ClientRequest::CallToolRequest(CallToolRequest::new(params))
        };
        let response = elicitation::request_with_progress(
            server,
            request,
            handler,
            &mut self.continuation_started,
            Some(Arc::clone(&progress_cb)),
            Some(&mut self.progress_guards),
        )
        .await?;
        match response {
            ServerResult::CallToolResult(result) => Ok(result),
            ServerResult::CreateTaskResult(created)
                if server.peer.peer_info().is_some_and(|info| {
                    info.protocol_version >= ProtocolVersion::V_2026_07_28
                        && info.capabilities.supports_tasks()
                }) =>
            {
                self.continuation_started = true;
                let active =
                    self.active_task
                        .insert(ActiveTask::new(server, &created.task, None, true)?);
                let tracker = match persistence {
                    Some(store) => Some(
                        PersistedTaskTracker::create(
                            store,
                            server,
                            &tool_name,
                            "modern",
                            &created.task,
                            latest_progress,
                        )
                        .await,
                    ),
                    None => None,
                };
                self.persisted_server = Some(Arc::clone(server));
                self.persisted_tracker = tracker;
                observe(observer, server, &created.task);
                let outcome = follow_modern(
                    server,
                    created.task,
                    active,
                    handler,
                    observer,
                    self.persisted_tracker.as_ref(),
                    Some(progress_cb),
                )
                .await;
                self.record_terminal_outcome(server, &outcome).await;
                outcome
            }
            ServerResult::CustomResult(result)
                if legacy_cancel.is_some() && result.0.get("task").is_some() =>
            {
                self.continuation_started = true;
                let created: LegacyCreateResult =
                    serde_json::from_value(result.0).map_err(McpError::from)?;
                let (sender, incoming) = mpsc::channel(8);
                let route = LegacyTaskRoute {
                    id: created.task.task_id.clone(),
                    incoming: IncomingRoute::new(server, sender),
                };
                let active = self.active_task.insert(ActiveTask::new(
                    server,
                    &created.task,
                    Some(route.clone()),
                    legacy_cancel == Some(true),
                )?);
                let tracker = match persistence {
                    Some(store) => Some(
                        PersistedTaskTracker::create(
                            store,
                            server,
                            &tool_name,
                            "legacy",
                            &created.task,
                            latest_progress,
                        )
                        .await,
                    ),
                    None => None,
                };
                self.persisted_server = Some(Arc::clone(server));
                self.persisted_tracker = tracker;
                observe(observer, server, &created.task);
                let outcome = elicitation::with_incoming(
                    server,
                    handler,
                    observer.and_then(|observer| observer.view),
                    incoming,
                    follow_legacy(
                        server,
                        created.task,
                        active,
                        route,
                        observer,
                        self.persisted_tracker.as_ref(),
                        Some(progress_cb),
                    ),
                    &mut self.continuation_started,
                )
                .await;
                self.record_terminal_outcome(server, &outcome).await;
                outcome
            }
            _ => Err(ServiceError::UnexpectedResponse.into()),
        }
    }

    async fn record_terminal_outcome(
        &mut self,
        server: &ConnectedServer,
        outcome: &Result<CallToolResult, RequestError>,
    ) {
        let Some(tracker) = &self.persisted_tracker else {
            return;
        };
        self.persisted_settled = true;
        match outcome {
            Ok(result) => tracker.finish_completed(server, result).await,
            Err(RequestError::Wire(ServiceError::Cancelled { reason })) => {
                tracker.finish_cancelled(server, reason.clone()).await;
            }
            Err(error) => {
                tracker
                    .finish_failed(server, format_request_error(error))
                    .await;
            }
        }
    }

    pub(super) async fn settle(mut self) {
        self.progress_guards.clear();
        if let Some(mut task) = self.active_task.take()
            && let Some(request) = task.cancel.take()
        {
            // Keep the originating call's authority alive while delivering
            // cancellation after a local timeout or protocol failure.
            send_cancellation(&task.peer, request).await;
            if !self.persisted_settled
                && let (Some(tracker), Some(server)) = (
                    self.persisted_tracker.as_ref(),
                    self.persisted_server.as_ref(),
                )
            {
                tracker
                    .finish_cancelled(server, Some("MCP task cancelled by host.".into()))
                    .await;
            }
        }
    }
}

// A legacy server must opt in both at initialization and for this tool. The
// return value also records whether it implements the optional cancel RPC.
async fn legacy_support(server: &ConnectedServer, name: &str) -> Option<bool> {
    let info = server.peer.peer_info()?;
    if info.protocol_version != ProtocolVersion::V_2025_11_25 {
        return None;
    }
    let capabilities = info.capabilities.legacy_tasks.as_ref()?;
    if !capabilities.get("requests")?["tools"]["call"].is_object() {
        return None;
    }
    let tools = server.events.tools.read().await;
    let execution = tools
        .iter()
        .find(|tool| tool.name == name)?
        .execution
        .as_ref()?;
    match execution["taskSupport"].as_str()? {
        "optional" | "required" => Some(capabilities.get("cancel").is_some_and(Value::is_object)),
        _ => None,
    }
}

#[derive(Deserialize)]
struct LegacyCreateResult {
    task: Task,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskWithCustomInput {
    #[serde(flatten)]
    task: Task,
    result_type: ResultType,
    input_requests: BTreeMap<String, WireInput>,
}

async fn follow_modern(
    server: &ConnectedServer,
    seed: Task,
    active: &mut ActiveTask,
    handler: Option<&dyn McpElicitationHandler>,
    observer: Option<&McpTaskObserver<'_>>,
    tracker: Option<&PersistedTaskTracker>,
    progress_cb: Option<ProgressCallback>,
) -> Result<CallToolResult, RequestError> {
    let id = seed.task_id;
    let mut interval = seed.poll_interval_ms;
    let mut wait = seed.status == TaskStatus::Working;
    let mut answered = HashSet::new();
    loop {
        if wait {
            wait_to_poll(server, interval).await?;
        }
        let result = elicitation::send_with_progress(
            server,
            GetTaskRequest::new(GetTaskParams::new(&id)).into(),
            progress_cb.clone(),
            None,
        )
        .await?;
        let (task, mut inputs) = match result {
            ServerResult::GetTaskResult(result) if result.result_type.is_complete() => {
                let task = result.task.task;
                require_id(&id, &task)?;
                observe(observer, server, &task);
                if let Some(tracker) = tracker {
                    tracker.update_task(server, &task).await;
                }
                if task.status.is_terminal() {
                    active.cancel = None;
                }
                let inputs = match result.task.payload {
                    TaskPayload::Working => BTreeMap::new(),
                    TaskPayload::InputRequired { input_requests } => input_requests
                        .into_iter()
                        .map(|(key, request)| (key, WireInput::Standard(request)))
                        .collect(),
                    TaskPayload::Completed { result } => {
                        return Ok(serde_json::from_value(Value::Object(result))
                            .map_err(McpError::from)?);
                    }
                    TaskPayload::Failed { error } => {
                        let error: ErrorData =
                            serde_json::from_value(Value::Object(error)).map_err(McpError::from)?;
                        return Err(McpError::from(error).into());
                    }
                    TaskPayload::Cancelled => {
                        return Err(ServiceError::Cancelled {
                            reason: task.status_message,
                        }
                        .into());
                    }
                    _ => return Err(ServiceError::UnexpectedResponse.into()),
                };
                (task, inputs)
            }
            // The standard rmcp union only recognizes core input methods.
            // Use the same custom input decoder as ordinary MCP continuations.
            ServerResult::CustomResult(result) if result.0["status"] == "input_required" => {
                let input: TaskWithCustomInput =
                    serde_json::from_value(result.0).map_err(McpError::from)?;
                if !input.result_type.is_complete() {
                    return Err(ServiceError::UnexpectedResponse.into());
                }
                require_id(&id, &input.task)?;
                observe(observer, server, &input.task);
                if let Some(tracker) = tracker {
                    tracker.update_task(server, &input.task).await;
                }
                (input.task, input.input_requests)
            }
            _ => return Err(ServiceError::UnexpectedResponse.into()),
        };
        interval = task.poll_interval_ms.or(interval);
        wait = true;
        // A poll after an acknowledged update can still return the old input.
        inputs.retain(|key, _| !answered.contains(key));
        if inputs.is_empty()
            && task.status == TaskStatus::InputRequired
            && let Some(view) = observer.and_then(|observer| observer.view)
        {
            view.clear_inputs();
        }
        if !inputs.is_empty() {
            if observer.is_some() && answered.len() + inputs.len() > MAX_APP_TASK_INPUTS {
                return Err(
                    McpError::Malformed("Too many MCP App task input requests".into()).into(),
                );
            }
            let responses = match observer {
                Some(observer) if observer.view.is_some() => {
                    app_task_inputs(server, inputs, handler, observer).await?
                }
                _ => elicitation::respond_to_inputs(server, inputs, handler).await?,
            };
            answered.extend(responses.keys().cloned());
            let ack = elicitation::send(
                &server.peer,
                UpdateTaskRequest::new(UpdateTaskParams::new(&id, responses)).into(),
            )
            .await?;
            if !matches!(
                ack,
                ServerResult::TaskAckResult(_) | ServerResult::EmptyResult(_)
            ) {
                return Err(ServiceError::UnexpectedResponse.into());
            }
        }
    }
}

async fn app_task_inputs(
    server: &ConnectedServer,
    inputs: BTreeMap<String, WireInput>,
    handler: Option<&dyn McpElicitationHandler>,
    observer: &McpTaskObserver<'_>,
) -> Result<InputResponses, RequestError> {
    let mut host = BTreeMap::new();
    let mut app = BTreeMap::new();
    let mut projected = BTreeMap::new();
    // Allow room for the proxy IDs and the task response envelope.
    let mut size = 2048;
    for (id, input) in elicitation::decode_inputs(inputs)? {
        if let Some(visible) = input.for_app(&server.redactions)? {
            size += id.len().max(64)
                + serde_json::to_vec(&visible.request)
                    .map_err(McpError::from)?
                    .len();
            if size > MCP_APP_TOOL_MESSAGE_LIMIT {
                return Err(McpError::Malformed(
                    "MCP App task inputs exceed their size limit".into(),
                )
                .into());
            }
            projected.insert(id.clone(), visible);
            app.insert(id, input);
        } else {
            host.insert(id, input);
        }
    }
    let view = observer.view.expect("App input observer");
    // Roots and declined elicitations can be answered before waiting on the App.
    if !host.is_empty() {
        if projected.is_empty() {
            view.clear_inputs();
        }
        return elicitation::respond_to_decoded_inputs(server, host, handler).await;
    }
    let reply = tokio::select! {
        biased;
        _ = server.events.shutdown.cancelled() => return Err(ServiceError::TransportClosed.into()),
        _ = server.peer.transport_closed() => return Err(ServiceError::TransportClosed.into()),
        result = view.wait_for_inputs(projected, observer.cancellation) => result,
    };
    match reply {
        Some(replies) => Ok(replies),
        None => elicitation::respond_to_decoded_inputs(server, app, handler).await,
    }
}

async fn follow_legacy(
    server: &ConnectedServer,
    mut task: Task,
    active: &mut ActiveTask,
    route: LegacyTaskRoute,
    observer: Option<&McpTaskObserver<'_>>,
    tracker: Option<&PersistedTaskTracker>,
    progress_cb: Option<ProgressCallback>,
) -> Result<CallToolResult, RequestError> {
    let id = task.task_id.clone();
    let mut interval = task.poll_interval_ms;
    while task.status == TaskStatus::Working {
        wait_to_poll(server, interval).await?;
        let result = legacy_request(
            server,
            &route,
            GetTaskRequest::new(GetTaskParams::new(&id)).into(),
            progress_cb.clone(),
        )
        .await?;
        task = match result {
            ServerResult::GetTaskResult(result) => result.task.task,
            ServerResult::CustomResult(result) => {
                serde_json::from_value(result.0).map_err(McpError::from)?
            }
            _ => return Err(ServiceError::UnexpectedResponse.into()),
        };
        require_id(&id, &task)?;
        observe(observer, server, &task);
        if let Some(tracker) = tracker {
            tracker.update_task(server, &task).await;
        }
        interval = task.poll_interval_ms.or(interval);
    }
    if task.status.is_terminal() {
        active.cancel = None;
    }
    // For input_required the server can keep this request open and send
    // elicitation on its POST stream, a standalone GET, or the stdio channel.
    let request = CustomRequest::new("tasks/result", Some(json!({"taskId": id})));
    let result = legacy_request(server, &route, request.into(), progress_cb).await?;
    let ServerResult::CallToolResult(result) = result else {
        return Err(ServiceError::UnexpectedResponse.into());
    };
    if let Some(related) = result.meta.as_ref().and_then(|meta| meta.get(RELATED_TASK))
        && related["taskId"].as_str() != Some(id.as_str())
    {
        return Err(task_id_mismatch().into());
    }
    active.cancel = None;
    Ok(result)
}

async fn legacy_request(
    server: &ConnectedServer,
    route: &LegacyTaskRoute,
    mut request: ClientRequest,
    progress_cb: Option<ProgressCallback>,
) -> Result<ServerResult, ServiceError> {
    request
        .extensions_mut()
        .insert(AssociatedRequestData::new(route.clone()));
    elicitation::send_with_progress(server, request, progress_cb, None).await
}

async fn wait_to_poll(
    server: &ConnectedServer,
    interval_ms: Option<u64>,
) -> Result<(), ServiceError> {
    let interval = Duration::from_millis(interval_ms.unwrap_or(DEFAULT_POLL_MS).max(MIN_POLL_MS));
    tokio::select! {
        biased;
        _ = server.events.shutdown.cancelled() => Err(ServiceError::TransportClosed),
        _ = server.peer.transport_closed() => Err(ServiceError::TransportClosed),
        _ = tokio::time::sleep(interval) => Ok(()),
    }
}

fn require_id(id: &str, task: &Task) -> Result<(), McpError> {
    if task.task_id == id {
        Ok(())
    } else {
        Err(task_id_mismatch())
    }
}

fn task_id_mismatch() -> McpError {
    McpError::Malformed("MCP task response referred to a different task".into())
}

#[derive(Clone)]
pub(super) struct LegacyTaskRoute {
    id: String,
    pub(super) incoming: IncomingRoute,
}

impl LegacyTaskRoute {
    pub(super) fn metadata(&self) -> MetaObject {
        let mut metadata = MetaObject::new();
        metadata.insert(RELATED_TASK.into(), json!({"taskId": self.id}));
        metadata
    }
}

#[derive(Default)]
pub(super) struct TaskRegistry(Mutex<HashMap<String, Option<LegacyTaskRoute>>>);

impl TaskRegistry {
    pub(super) fn legacy_route(
        &self,
        context: &RequestContext<RoleClient>,
    ) -> Result<Option<LegacyTaskRoute>, ErrorData> {
        let bound = context
            .extensions
            .get::<AssociatedRequestData>()
            .and_then(|data| data.get::<LegacyTaskRoute>());
        let origin = context.extensions.get::<InboundStreamOrigin>();
        let Some(related) = context.meta.get(RELATED_TASK) else {
            // Shared transports cannot assign an untagged callback to an
            // ordinary in-flight request while a legacy task can also ask.
            let ambiguous = origin.is_none()
                && self
                    .0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .values()
                    .any(Option::is_some);
            if bound.is_some() || ambiguous {
                return Err(ErrorData::invalid_params(
                    "missing MCP task association",
                    None,
                ));
            }
            return Ok(None);
        };
        let id = related["taskId"]
            .as_str()
            .ok_or_else(|| ErrorData::invalid_params("invalid MCP task association", None))?;
        let tasks = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let route = tasks
            .get(id)
            .and_then(Option::as_ref)
            .ok_or_else(|| ErrorData::invalid_params("unknown MCP task association", None))?;
        // On stdio and standalone SSE, the legacy wire task ID is the only
        // association. A POST stream specifically tied to another request
        // cannot use this task's interaction handler.
        if matches!(origin, Some(InboundStreamOrigin::OutboundRequest(_)))
            && !bound
                .is_some_and(|bound| bound.incoming.sender.same_channel(&route.incoming.sender))
        {
            return Err(ErrorData::invalid_params(
                "MCP task association does not match the stream",
                None,
            ));
        }
        route.incoming.attach_reply_scope(context);
        Ok(Some(route.clone()))
    }
}

struct TaskBinding {
    events: Arc<ServerEventState>,
    id: String,
}

impl Drop for TaskBinding {
    fn drop(&mut self) {
        self.events
            .tasks
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

struct ActiveTask {
    binding: Option<TaskBinding>,
    peer: Peer<RoleClient>,
    cancel: Option<ClientRequest>,
}

impl ActiveTask {
    fn new(
        server: &ConnectedServer,
        task: &Task,
        route: Option<LegacyTaskRoute>,
        cancellable: bool,
    ) -> Result<Self, McpError> {
        let id = &task.task_id;
        if id.is_empty() {
            return Err(McpError::Malformed(
                "MCP server returned an empty task ID".into(),
            ));
        }
        {
            let mut tasks = server
                .events
                .tasks
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let Entry::Vacant(entry) = tasks.entry(id.clone()) else {
                return Err(McpError::Malformed(
                    "MCP server reused an active task ID".into(),
                ));
            };
            entry.insert(route);
        }
        Ok(Self {
            binding: Some(TaskBinding {
                events: Arc::clone(&server.events),
                id: id.clone(),
            }),
            peer: server.peer.clone(),
            cancel: (cancellable && !task.status.is_terminal())
                .then(|| CancelTaskRequest::new(CancelTaskParams::new(id)).into()),
        })
    }
}

impl Drop for ActiveTask {
    fn drop(&mut self) {
        if let Some(request) = self.cancel.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let peer = self.peer.clone();
            let binding = self.binding.take();
            runtime.spawn(async move {
                let _binding = binding;
                send_cancellation(&peer, request).await;
            });
        }
    }
}

async fn send_cancellation(peer: &Peer<RoleClient>, request: ClientRequest) {
    let _ = tokio::time::timeout(CANCEL_TIMEOUT, elicitation::send(peer, request)).await;
}

impl McpConnectionManager {
    pub(super) fn task_persistence(&self) -> McpTaskPersistence {
        McpTaskPersistence::new(Arc::clone(&self.state_store), Arc::clone(&self.state_lock))
    }

    /// Reconcile persisted MCP async tasks after host startup or reconnection:
    /// - Stdio tasks cannot be reattached to a dead child process, so active
    ///   ones transition immediately to `Interrupted`.
    /// - HTTP tasks that have a live connection are polled once via `tasks/get`
    ///   so completed/failed/cancelled results are recovered automatically.
    pub async fn recover_persisted_tasks(&self) -> McpResult<Vec<McpPersistedTask>> {
        let persistence = self.task_persistence();
        let existing = persistence.list_raw().await?;
        let now = chrono::Utc::now().timestamp_millis();
        for task in existing {
            if task.status.is_terminal() {
                continue;
            }
            match task.transport {
                McpTaskTransportKind::Stdio => {
                    let _ = persistence
                        .update_by_local_id(&task.local_id, |entry| {
                            entry.status = McpPersistedTaskStatus::Interrupted;
                            entry.status_message = Some(
                                "Interrupted by host restart (stdio MCP process cannot be reattached)."
                                    .to_owned(),
                            );
                            entry.updated_at_ms = now;
                        })
                        .await;
                }
                McpTaskTransportKind::Http => {
                    let Some(server_task_id) = task.server_task_id.as_deref() else {
                        let _ = persistence
                            .update_by_local_id(&task.local_id, |entry| {
                                entry.status = McpPersistedTaskStatus::Interrupted;
                                entry.status_message = Some(
                                    "Missing MCP server task identifier; task cannot be resumed."
                                        .to_owned(),
                                );
                                entry.updated_at_ms = now;
                            })
                            .await;
                        continue;
                    };
                    let Ok(server) = self.get(&task.server).await else {
                        continue;
                    };
                    if let Err(error) = self
                        .poll_persisted_http_once(
                            &persistence,
                            &server,
                            &task.local_id,
                            server_task_id,
                        )
                        .await
                    {
                        tracing::debug!(
                            server = %task.server,
                            local_id = %task.local_id,
                            %error,
                            "MCP HTTP task recovery poll deferred"
                        );
                    }
                }
            }
        }
        self.list_persisted_tasks().await
    }

    async fn poll_persisted_http_once(
        &self,
        persistence: &McpTaskPersistence,
        server: &ConnectedServer,
        local_id: &str,
        server_task_id: &str,
    ) -> McpResult<()> {
        let tracker = PersistedTaskTracker::for_existing(
            persistence,
            local_id.to_owned(),
            LatestProgress::default(),
        );
        let response = tokio::time::timeout(
            server.request_timeout,
            elicitation::send(
                &server.peer,
                GetTaskRequest::new(GetTaskParams::new(server_task_id)).into(),
            ),
        )
        .await
        .map_err(|error| McpError::timeout_error("MCP task recovery poll timed out", &error))?
        .map_err(|error| server.redactions.error(McpError::from(error)))?;

        match response {
            ServerResult::GetTaskResult(result) => {
                let task = result.task.task;
                require_id(server_task_id, &task)?;
                tracker.update_task(server, &task).await;
                match result.task.payload {
                    TaskPayload::Completed { result } => {
                        let call_result: CallToolResult =
                            serde_json::from_value(Value::Object(result))
                                .map_err(McpError::from)?;
                        tracker.finish_completed(server, &call_result).await;
                    }
                    TaskPayload::Failed { error } => {
                        let err: ErrorData =
                            serde_json::from_value(Value::Object(error)).map_err(McpError::from)?;
                        tracker
                            .finish_failed(server, McpError::from(err).to_string())
                            .await;
                    }
                    TaskPayload::Cancelled => {
                        tracker.finish_cancelled(server, task.status_message).await;
                    }
                    TaskPayload::Working | TaskPayload::InputRequired { .. } | _ => {}
                }
            }
            ServerResult::CustomResult(result) => {
                if let Ok(task) = serde_json::from_value::<Task>(result.0.clone()) {
                    require_id(server_task_id, &task)?;
                    tracker.update_task(server, &task).await;
                    if task.status == TaskStatus::Cancelled {
                        tracker.finish_cancelled(server, task.status_message).await;
                    } else if task.status == TaskStatus::Failed {
                        tracker
                            .finish_failed(
                                server,
                                task.status_message
                                    .unwrap_or_else(|| "MCP task failed.".into()),
                            )
                            .await;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Lists all persisted async MCP tasks as redacted public views.
    pub async fn list_persisted_tasks(&self) -> McpResult<Vec<McpPersistedTask>> {
        let tasks = self.task_persistence().list_raw().await?;
        Ok(tasks.iter().map(McpPersistedTask::public_view).collect())
    }

    /// Fetches a single persisted async MCP task by `local_id` as a public view.
    pub async fn get_persisted_task(&self, local_id: &str) -> McpResult<Option<McpPersistedTask>> {
        Ok(self
            .task_persistence()
            .get_raw(local_id)
            .await?
            .map(|task| task.public_view()))
    }

    /// Resume polling an HTTP MCP task persisted before a restart or disconnection.
    pub async fn resume_persisted_task(
        &self,
        local_id: &str,
        handler: Option<&dyn McpElicitationHandler>,
    ) -> McpResult<McpPersistedTask> {
        let persistence = self.task_persistence();
        let record = persistence
            .get_raw(local_id)
            .await?
            .ok_or_else(|| McpError::Malformed(format!("Unknown MCP task '{local_id}'.")))?;
        if record.status == McpPersistedTaskStatus::Interrupted
            || record.transport == McpTaskTransportKind::Stdio
        {
            return Err(McpError::Malformed(
                "Stdio MCP tasks cannot be resumed after a host restart.".into(),
            ));
        }
        if record.status.is_terminal() {
            return Ok(record.public_view());
        }
        let server_task_id = record
            .server_task_id
            .clone()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                McpError::Malformed("Persisted MCP task is missing its server task ID.".into())
            })?;
        let server = self.get(&record.server).await?;
        let latest_progress = LatestProgress::default();
        let progress_cb: ProgressCallback = {
            let latest = latest_progress.clone();
            Arc::new(move |update| latest.record(&update))
        };
        let tracker = PersistedTaskTracker::for_existing(
            &persistence,
            record.local_id.clone(),
            latest_progress,
        );
        let mut seed = Task::new(server_task_id.clone(), TaskStatus::Working, "", "");
        if let Some(message) = record.status_message.clone() {
            seed = seed.with_status_message(message);
        }
        if let Some(interval_ms) = record.poll_interval_ms {
            seed = seed.with_poll_interval_ms(interval_ms);
        }
        let outcome = if record.protocol == "legacy" {
            let (sender, incoming) = mpsc::channel(8);
            let route = LegacyTaskRoute {
                id: server_task_id.clone(),
                incoming: IncomingRoute::new(&server, sender),
            };
            let mut active = ActiveTask::new(&server, &seed, Some(route.clone()), true)?;
            let mut continuation_started = true;
            tokio::time::timeout(
                server.tool_timeout,
                elicitation::with_incoming(
                    &server,
                    handler,
                    None,
                    incoming,
                    follow_legacy(
                        &server,
                        seed,
                        &mut active,
                        route,
                        None,
                        Some(&tracker),
                        Some(progress_cb),
                    ),
                    &mut continuation_started,
                ),
            )
            .await
        } else {
            let mut active = ActiveTask::new(&server, &seed, None, true)?;
            tokio::time::timeout(
                server.tool_timeout,
                follow_modern(
                    &server,
                    seed,
                    &mut active,
                    handler,
                    None,
                    Some(&tracker),
                    Some(progress_cb),
                ),
            )
            .await
        };
        match outcome {
            Ok(Ok(result)) => {
                tracker.finish_completed(&server, &result).await;
            }
            Ok(Err(RequestError::Wire(ServiceError::Cancelled { reason }))) => {
                tracker.finish_cancelled(&server, reason).await;
            }
            Ok(Err(error)) => {
                tracker
                    .finish_failed(&server, format_request_error(&error))
                    .await;
            }
            Err(_) => {
                // Still working; leave task non-terminal so callers can poll/resume again.
            }
        }
        persistence
            .get_raw(local_id)
            .await?
            .map(|task| task.public_view())
            .ok_or_else(|| McpError::Malformed(format!("Unknown MCP task '{local_id}'.")))
    }

    /// Cancel a persisted MCP task and send `tasks/cancel` when an HTTP peer is live.
    pub async fn cancel_persisted_task(&self, local_id: &str) -> McpResult<McpPersistedTask> {
        let persistence = self.task_persistence();
        let record = persistence
            .get_raw(local_id)
            .await?
            .ok_or_else(|| McpError::Malformed(format!("Unknown MCP task '{local_id}'.")))?;
        if record.status.is_terminal() {
            return Ok(record.public_view());
        }
        if record.transport == McpTaskTransportKind::Http
            && let Some(server_task_id) = record.server_task_id.as_deref()
            && let Ok(server) = self.get(&record.server).await
        {
            send_cancellation(
                &server.peer,
                CancelTaskRequest::new(CancelTaskParams::new(server_task_id)).into(),
            )
            .await;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let updated = persistence
            .update_by_local_id(local_id, |entry| {
                entry.status = McpPersistedTaskStatus::Cancelled;
                entry.status_message = Some("Cancelled by operator.".into());
                entry.updated_at_ms = now;
            })
            .await?
            .ok_or_else(|| McpError::Malformed(format!("Unknown MCP task '{local_id}'.")))?;
        Ok(updated.public_view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryMcpStateStore;

    #[test]
    fn progress_registry_buffers_early_notifications_and_replays_in_order() {
        let registry = ProgressRegistry::default();
        let token = ProgressToken(NumberOrString::String("tok-1".into()));
        registry.dispatch(
            &token,
            McpProgressUpdate {
                progress: 1.0,
                total: Some(4.0),
                message: Some("indexing".into()),
            },
        );
        registry.dispatch(
            &token,
            McpProgressUpdate {
                progress: 2.0,
                total: Some(4.0),
                message: Some("embedding".into()),
            },
        );

        let received = Arc::new(Mutex::new(Vec::<McpProgressUpdate>::new()));
        let seen = Arc::clone(&received);
        let key = registry.register(
            &token,
            Arc::new(move |update| {
                seen.lock().unwrap().push(update);
            }),
        );
        assert_eq!(key, "tok-1");
        registry.dispatch(
            &token,
            McpProgressUpdate {
                progress: 4.0,
                total: Some(4.0),
                message: Some("done".into()),
            },
        );
        let items = received.lock().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].progress, 1.0);
        assert_eq!(items[1].progress, 2.0);
        assert_eq!(items[2].progress, 4.0);
        assert_eq!(items[2].message.as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn recover_persisted_tasks_marks_stdio_interrupted_and_keeps_http_resumable() {
        let store: Arc<dyn McpStateStore> = Arc::new(InMemoryMcpStateStore::default());
        let mut manager_a = McpConnectionManager::new("agena-test", "0.1.0");
        manager_a.set_state_store(Arc::clone(&store));
        let persistence = manager_a.task_persistence();
        let now = chrono::Utc::now().timestamp_millis();
        persistence
            .upsert(McpPersistedTask {
                local_id: "stdio-1".into(),
                server: "local-stdio".into(),
                server_task_id: Some("raw-stdio-secret".into()),
                tool_name: "build".into(),
                transport: McpTaskTransportKind::Stdio,
                protocol: "modern".into(),
                status: McpPersistedTaskStatus::Working,
                status_message: Some("compiling".into()),
                progress: Some(50.0),
                total: Some(100.0),
                poll_interval_ms: Some(100),
                created_at_ms: now,
                updated_at_ms: now,
                result: None,
                error: None,
            })
            .await
            .unwrap();
        persistence
            .upsert(McpPersistedTask {
                local_id: "http-1".into(),
                server: "remote-http".into(),
                server_task_id: Some("raw-http-secret".into()),
                tool_name: "deploy".into(),
                transport: McpTaskTransportKind::Http,
                protocol: "modern".into(),
                status: McpPersistedTaskStatus::Working,
                status_message: Some("uploading".into()),
                progress: Some(2.0),
                total: Some(5.0),
                poll_interval_ms: Some(100),
                created_at_ms: now,
                updated_at_ms: now,
                result: None,
                error: None,
            })
            .await
            .unwrap();

        // Simulate cross-process restart with a brand new McpConnectionManager sharing the state store.
        let mut manager_b = McpConnectionManager::new("agena-test", "0.1.0");
        manager_b.set_state_store(Arc::clone(&store));
        let recovered = manager_b.recover_persisted_tasks().await.unwrap();

        let stdio = recovered.iter().find(|t| t.local_id == "stdio-1").unwrap();
        assert_eq!(stdio.status, McpPersistedTaskStatus::Interrupted);
        assert!(
            stdio.server_task_id.is_none(),
            "public view must redact server_task_id"
        );

        let http = recovered.iter().find(|t| t.local_id == "http-1").unwrap();
        assert_eq!(http.status, McpPersistedTaskStatus::Working);
        assert!(
            http.server_task_id.is_none(),
            "public view must redact server_task_id"
        );

        // Attempting to resume the interrupted stdio task fails cleanly.
        let err = manager_b
            .resume_persisted_task("stdio-1", None)
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("Stdio MCP tasks cannot be resumed")
        );

        // Cancelling the HTTP task marks it cancelled durably.
        let cancelled = manager_b.cancel_persisted_task("http-1").await.unwrap();
        assert_eq!(cancelled.status, McpPersistedTaskStatus::Cancelled);
    }
}
