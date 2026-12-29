#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use agena_domain::{
    ExternalAgent, ExternalAgentAuthStatus, ExternalAgentOption, ExternalAgentOptionKind,
    ResolvedExternalAgent,
    text::{SanitizeMode, sanitize_text, truncate_utf8_prefix, truncate_utf8_suffix},
};
use agena_process::ManagedChild;
use agena_provider::{CompletionUsage, ProviderErrorKind};
use agena_storage::kernel::ExternalAgentNativeCursor;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStderr, ChildStdin, ChildStdout, Command},
    sync::mpsc,
    task::{AbortHandle, JoinError, JoinSet},
    time::Instant,
};
use tokio_util::{
    codec::{FramedRead, LinesCodec},
    sync::CancellationToken,
};

use super::{
    AppError, ExternalAgentState, ExternalTurn, cancellation, client_tools,
    elicitation::elicitation_id,
    input_requests, mcp,
    options::config_options,
    prompt::PromptCapabilities,
    steering,
    transcript::message::{MessageTarget, MessageUpdate, NativeMessages},
};

pub(super) mod antigravity;
pub(crate) mod antigravity_usage;
mod cursors;
mod inactivity;
mod index;
mod isolation;
mod lifecycle;
mod policy;
mod protocol;
mod providers;
mod startup_options;

use inactivity::PromptIdle;
pub(super) use index::MAX_BATCH_IDS;
pub(super) use lifecycle::{SessionContext, bounded_string, bounded_title};
pub(super) use policy::antigravity_app_data_dir;
pub(super) use protocol::Version;
use protocol::{ActivitySnapshot, PromptLifecycle};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const ANTIGRAVITY_AUTH_TIMEOUT: Duration = Duration::from_secs(20);
const CANCELLATION_GRACE: Duration = Duration::from_millis(500);
const ANTIGRAVITY_CANCELLATION_GRACE: Duration = Duration::from_secs(5);
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const MAX_OPENING_SESSIONS: usize = 8;
const MAX_OPENING_MESSAGE_UPDATES: usize = 256;
const MAX_REPLAYED_USERS: usize = 6_000;
const MAX_PEER_REQUESTS: usize = 128;
const MAX_STDERR_TAIL_BYTES: usize = 8 * 1024;
const MAX_STDERR_LINE_BUFFER_BYTES: usize = 16 * 1024;
const MAX_STDERR_DIAGNOSTIC_BYTES: usize = 512;
pub(super) const MAX_CURSOR_BYTES: usize = 4096;

struct StderrCapture {
    tail: Arc<Mutex<VecDeque<u8>>>,
    auth_url: Arc<Mutex<Option<String>>>,
    line_buf: Arc<Mutex<String>>,
    reader: AbortHandle,
}

fn scan_stderr_chunk(line_buf: &mut String, chunk: &[u8]) -> Option<String> {
    let raw = String::from_utf8_lossy(chunk);
    line_buf.push_str(&raw);
    if line_buf.len() > MAX_STDERR_LINE_BUFFER_BYTES {
        let keep_from = line_buf.len() - MAX_STDERR_LINE_BUFFER_BYTES;
        let boundary = line_buf
            .char_indices()
            .map(|(idx, _)| idx)
            .find(|&idx| idx >= keep_from)
            .unwrap_or(line_buf.len());
        line_buf.drain(..boundary);
    }
    let mut found = None;
    while let Some(pos) = line_buf.find(['\n', '\r']) {
        let line = &line_buf[..pos];
        if let Some(url) = extract_oauth_login_url(line) {
            found = Some(url);
        }
        let next = pos + 1;
        line_buf.drain(..next);
    }
    found
}

fn extract_oauth_login_url(raw: &str) -> Option<String> {
    for token in raw.split_whitespace() {
        let trimmed = token.trim_matches(|ch: char| {
            matches!(
                ch,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | '.' | ';'
            )
        });
        let lower = trimmed.to_ascii_lowercase();
        if (lower.starts_with("https://") || lower.starts_with("http://localhost"))
            && (lower.contains("accounts.google.com")
                || lower.contains("/oauth")
                || lower.contains("/authorize")
                || lower.contains("/login")
                || lower.contains("signin")
                || lower.contains("auth"))
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

impl StderrCapture {
    fn spawn(agent: ExternalAgent, mut stderr: ChildStderr) -> Self {
        let tail = Arc::new(Mutex::new(VecDeque::with_capacity(1024)));
        let auth_url = Arc::new(Mutex::new(None));
        let line_buf = Arc::new(Mutex::new(String::new()));
        let captured = Arc::clone(&tail);
        let captured_auth_url = Arc::clone(&auth_url);
        let captured_line_buf = Arc::clone(&line_buf);
        let reader = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        let remaining = captured_line_buf
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        if let Some(url) = extract_oauth_login_url(&remaining) {
                            *captured_auth_url
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(url);
                        }
                        break;
                    }
                    Ok(n) => {
                        let chunk = &buf[..n];
                        {
                            let mut guard = captured.lock().unwrap_or_else(|e| e.into_inner());
                            if chunk.len() >= MAX_STDERR_TAIL_BYTES {
                                guard.clear();
                                guard.extend(&chunk[chunk.len() - MAX_STDERR_TAIL_BYTES..]);
                            } else {
                                let overflow =
                                    (guard.len() + chunk.len()).saturating_sub(MAX_STDERR_TAIL_BYTES);
                                guard.drain(..overflow);
                                guard.extend(chunk);
                            }
                        }
                        let completed_url = {
                            let mut pending = captured_line_buf
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            scan_stderr_chunk(&mut pending, chunk)
                        };
                        if let Some(url) = completed_url {
                            *captured_auth_url
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(url);
                        }
                        let raw = String::from_utf8_lossy(chunk);
                        let cleaned = sanitize_diagnostic(&raw);
                        let text = truncate_utf8_prefix(&cleaned, MAX_STDERR_DIAGNOSTIC_BYTES).text;
                        if !text.is_empty() {
                            tracing::debug!(agent = agent.id(), stderr = %text, "external agent stderr");
                        }
                    }
                }
            }
        })
        .abort_handle();
        Self {
            tail,
            auth_url,
            line_buf,
            reader,
        }
    }

    fn latest_auth_url(&self) -> Option<String> {
        if let Some(url) = self
            .auth_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(url);
        }
        let pending = self.line_buf.lock().unwrap_or_else(|e| e.into_inner());
        extract_oauth_login_url(&pending)
    }

    fn summary(&self) -> String {
        let bytes: Vec<u8> = self
            .tail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        let raw = String::from_utf8_lossy(&bytes);
        let cleaned = sanitize_diagnostic(&raw);
        let newest = truncate_utf8_suffix(&raw, MAX_STDERR_DIAGNOSTIC_BYTES);
        // Check the full capture for secrets before cutting a diagnostic
        // that could start inside a sensitive token.
        if cleaned.is_empty() || !newest.truncated {
            return cleaned.into_owned();
        }
        sanitize_text(newest.text, SanitizeMode::SingleLine).into_owned()
    }
}

impl Drop for StderrCapture {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn sanitize_diagnostic(raw: &str) -> Cow<'_, str> {
    let cleaned = sanitize_text(raw, SanitizeMode::SingleLine);
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("bearer ")
        || lower.contains("sk-")
        || lower.contains("token=")
        || lower.contains("api_key")
    {
        return Cow::Borrowed("");
    }
    cleaned
}

type PeerReplies = JoinSet<Result<(Value, Reply), AppError>>;

async fn abandoned_steering(requests: &mut HashMap<u64, steering::Request>) -> u64 {
    std::future::poll_fn(|cx| {
        for (&id, request) in &mut *requests {
            if request.answer.poll_closed(cx).is_ready() {
                return std::task::Poll::Ready(id);
            }
        }
        std::task::Poll::Pending
    })
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleExit {
    Cancelled,
    Ended,
}

pub(super) struct AcpClient {
    agent: ExternalAgent,
    spec: ResolvedExternalAgent,
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    isolation: Option<isolation::Isolation>,
    child: ManagedChild,
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
    stderr: Option<StderrCapture>,
    next_id: u64,
    active_request: Option<ActiveRequest>,
    incomplete_write: bool,
    terminal_auth: bool,
    live_auth: Option<super::auth::LiveStatus>,
    reported_auth: Option<ExternalAgentAuthStatus>,
    air_index: bool,
    plain_delete: bool,
    preferred_version: Option<Version>,
    providers_digest: Option<[u8; 32]>,
    capabilities: Option<Capabilities>,
    initialization: Option<Value>,
    mcp: Option<mcp::AcpEndpoint>,
    mcp_activity: Option<mcp::ToolProgress>,
    persistent_http_mcp: Option<mcp::PersistentHttp>,
    persistent_stdio_mcp: Option<mcp::PersistentStdio>,
    native_work: Option<cancellation::Connection>,
    opening_turn: Weak<ExternalTurn>,
    opening_replies: PeerReplies,
    pending: HashMap<Value, PendingInteraction>,
    url_elicitations: HashMap<String, Instant>,
    antigravity_bridges: HashMap<String, antigravity::AntigravitySubagentBridge>,
    antigravity_update_steps: protocol::AntigravityUpdateStepsTracker,
    antigravity_read_repair: protocol::AntigravityReadRepair,
    antigravity_authenticated: bool,
    stdout_auth_url: Option<String>,
}

struct ActiveRequest {
    id: u64,
    awaiting_reply: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InteractionKind {
    Permission,
    Form,
    Mcp,
    ClientTool(client_tools::Operation),
}

impl InteractionKind {
    fn cancelled(self) -> Reply {
        Reply::Result(match self {
            Self::Permission => json!({"outcome": {"outcome": "cancelled"}}),
            Self::Form => json!({"action": "cancel"}),
            Self::Mcp => return Reply::Error(-32800, "MCP request cancelled"),
            Self::ClientTool(_) => return Reply::Error(-32800, "ACP client request cancelled"),
        })
    }

    async fn request(
        self,
        turn: &ExternalTurn,
        params: &Value,
        withdrawal: &CancellationToken,
        is_antigravity: bool,
        ask_question_form: Option<protocol::AntigravityAskQuestionForm>,
    ) -> Result<Reply, AppError> {
        match self {
            Self::Permission => {
                if is_antigravity
                    && let Some(elicit_params) =
                        protocol::antigravity_user_input_to_elicitation(params)
                {
                    let reply = turn
                        .request_elicitation(&elicit_params, withdrawal)
                        .await?
                        .unwrap_or_else(|| json!({"action": "cancel"}));
                    Ok(Reply::Result(
                        protocol::elicitation_reply_to_permission_outcome(&reply),
                    ))
                } else {
                    Ok(Reply::Result(
                        turn.request_permission(params, withdrawal).await?,
                    ))
                }
            }
            Self::Form => Ok(turn.request_elicitation(params, withdrawal).await?.map_or(
                Reply::Error(-32602, "Invalid or unsupported ACP elicitation request"),
                |mut reply| {
                    if let Some(form) = ask_question_form {
                        form.encode_reply(&mut reply);
                    }
                    Reply::Result(reply)
                },
            )),
            Self::Mcp => unreachable!("MCP requests use the registered endpoint"),
            Self::ClientTool(operation) => {
                Ok(match operation.request(turn, params, withdrawal).await {
                    Ok(result) => Reply::Result(result),
                    Err(AppError::Cancelled) => self.cancelled(),
                    Err(error) => {
                        tracing::debug!(%error, "ACP client operation failed");
                        Reply::Error(
                            -32603,
                            "The requested file or terminal operation could not be completed",
                        )
                    }
                })
            }
        }
    }
}

struct PendingInteraction {
    kind: InteractionKind,
    withdrawal: CancellationToken,
    mcp_request: Option<String>,
    url_elicitation: Option<String>,
    read_file_path: Option<String>,
}

type OpeningStates = HashMap<String, OpeningState>;

#[derive(Default)]
struct OpeningState {
    state: ExternalAgentState,
    activity: ActivitySnapshot,
    observed_model_option: bool,
}

impl OpeningState {
    fn observe(&mut self, root: &str, source: &str, update: &Value) -> bool {
        let current_activity = root == source && self.activity.observe(update);
        if root == source
            && update["sessionUpdate"] == "config_option_update"
            && super::options::has_model_option(&config_options(update))
        {
            self.observed_model_option = true;
        }
        let changed = super::state::apply_native_update(&mut self.state, root, source, update);
        current_activity || changed
    }
}

#[derive(Default)]
pub(super) struct OpeningMessages {
    frames: VecDeque<(Value, usize)>,
    bytes: usize,
    snapshots_only: bool,
    resume_rejection: Option<ResumeRejection>,
    replayed_users: Option<ReplayedUsers>,
}

#[derive(Default)]
pub(super) struct ReplayedUsers {
    ids: VecDeque<[u8; 32]>,
    complete: bool,
}

impl ReplayedUsers {
    fn record(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("replay_complete") => self.complete = true,
            Some("user_message" | "user_message_chunk") if !self.complete => {
                if let Some(id) = update["messageId"]
                    .as_str()
                    .filter(|id| id.len() <= MAX_CURSOR_BYTES)
                {
                    use sha2::{Digest, Sha256};

                    let digest = Sha256::digest(id.as_bytes()).into();
                    if self.ids.back() != Some(&digest) {
                        if self.ids.len() == MAX_REPLAYED_USERS {
                            self.ids.pop_front();
                        }
                        self.ids.push_back(digest);
                    }
                }
            }
            _ => {}
        }
    }

    fn contains(&self, id: &str) -> bool {
        use sha2::{Digest, Sha256};

        self.ids.contains(&Sha256::digest(id.as_bytes()).into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenPurpose {
    Prompt,
    ResumeOnly,
    RetryPrompt,
}

#[derive(Clone, Copy, Debug)]
enum ResumeRejection {
    Missing,
    Unsupported,
    PeerError,
}

impl OpeningMessages {
    fn record(&mut self, update: Value, bytes: usize) {
        if let Some(replay) = &mut self.replayed_users
            && !replay.complete
        {
            replay.record(&update);
            return;
        }
        let Some(message) = MessageUpdate::parse(&update) else {
            return;
        };
        if message.snapshot {
            self.retain(|old| old.id != message.id || old.reasoning != message.reasoning);
        }
        if self.frames.len() >= MAX_OPENING_MESSAGE_UPDATES || self.bytes + bytes > MAX_FRAME_BYTES
        {
            // Keep complete replacements if the catch-up buffer fills. A
            // suffix of chunks could be missing content from the same message.
            self.snapshots_only = true;
            self.retain(|message| message.snapshot);
        }
        if self.snapshots_only && !message.snapshot {
            return;
        }
        while self.frames.len() >= MAX_OPENING_MESSAGE_UPDATES
            || self.bytes + bytes > MAX_FRAME_BYTES
        {
            let Some((_, old)) = self.frames.pop_front() else {
                return;
            };
            self.bytes -= old;
        }
        self.frames.push_back((update, bytes));
        self.bytes += bytes;
    }

    fn retain(&mut self, mut keep: impl FnMut(MessageUpdate<'_>) -> bool) {
        let mut removed = 0;
        self.frames.retain(|(frame, bytes)| {
            let retained = MessageUpdate::parse(frame).is_some_and(&mut keep);
            if !retained {
                removed += bytes;
            }
            retained
        });
        self.bytes -= removed;
    }

    pub(super) fn into_updates(self) -> Vec<Value> {
        self.frames.into_iter().map(|(update, _)| update).collect()
    }

    pub(super) fn take_replayed_users(&mut self) -> Option<ReplayedUsers> {
        self.replayed_users.take()
    }
}

enum SessionUpdates<'a> {
    Ignore,
    RequestInput(&'a input_requests::Host),
    Opening(
        &'a mut OpeningStates,
        Option<(&'a str, &'a mut OpeningMessages)>,
    ),
    Replay(&'a mut lifecycle::Replay, &'a str),
    Turn {
        turn: &'a Arc<ExternalTurn>,
        session: &'a str,
        steering: Option<(&'static str, mpsc::Receiver<steering::Request>)>,
        lifecycle: Option<&'a mut PromptLifecycle>,
    },
}

enum Reply {
    Result(Value),
    Error(i64, &'static str),
}

impl Reply {
    fn message(self, id: &Value) -> Value {
        match self {
            Self::Result(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Self::Error(code, message) => json!({
                "jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}
            }),
        }
    }
}

#[derive(Clone, Copy)]
struct Capabilities {
    version: Version,
    auth_status: bool,
    air_tasks: bool,
    air_rewind: bool,
    http_mcp: bool,
    acp_mcp: bool,
    sse_mcp: bool,
    stdio_mcp: bool,
    image: bool,
    audio: bool,
    embedded_context: bool,
    skill: bool,
    skill_inline: bool,
    load: bool,
    resume: bool,
    close: bool,
    delete: bool,
    options: bool,
    lifecycle: lifecycle::LifecycleCapabilities,
}

pub(super) struct OpenedSession {
    pub(super) id: String,
    pub(super) resumed: bool,
    pub(super) missing_previous: bool,
    pub(super) options: Vec<ExternalAgentOption>,
    pub(super) state: ExternalAgentState,
    pub(super) activity: ActivitySnapshot,
    pub(super) replacements: OpeningMessages,
    pub(super) close_supported: bool,
    delete_supported: bool,
}

pub(super) struct PromptResult {
    pub(super) stop_reason: Option<String>,
    pub(super) usage: Option<CompletionUsage>,
    pub(super) fork_cursor: Option<ExternalAgentNativeCursor>,
}

impl OpenedSession {
    pub(super) fn from_reclaimed(id: String, state: ExternalAgentState) -> Self {
        let options = state.options.clone();
        Self {
            id,
            resumed: true,
            missing_previous: false,
            options,
            state,
            activity: ActivitySnapshot::default(),
            replacements: OpeningMessages::default(),
            close_supported: false,
            delete_supported: false,
        }
    }

    pub(super) fn offers(&self, kind: &ExternalAgentOptionKind, value: &str) -> bool {
        self.options.iter().any(|option| {
            &option.kind == kind && option.choices.iter().any(|choice| choice.value == value)
        })
    }
}

fn explicit_path_override(env: &BTreeMap<String, String>) -> Option<&str> {
    env.iter()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case("PATH")
            } else {
                key.as_str() == "PATH"
            }
        })
        .map(|(_, value)| value.as_str())
}

fn augment_agent_path(inherited: Option<&OsStr>, home: Option<&Path>) -> Option<OsString> {
    let mut entries = Vec::new();
    if let Some(existing) = inherited {
        for entry in std::env::split_paths(existing) {
            if !entry.as_os_str().is_empty() && !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    if let Some(home) = home {
        for extra in [
            home.join(".local").join("bin"),
            home.join(".gemini").join("antigravity-cli").join("bin"),
            home.join(".claude").join("local"),
            home.join(".bun").join("bin"),
            home.join(".cargo").join("bin"),
            home.join(".npm-global").join("bin"),
            home.join(".local").join("share").join("pnpm"),
        ] {
            if extra.is_dir() && !entries.contains(&extra) {
                entries.push(extra);
            }
        }
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        let npm = PathBuf::from(appdata).join("npm");
        if npm.is_dir() && !entries.contains(&npm) {
            entries.push(npm);
        }
    }
    #[cfg(target_os = "macos")]
    for extra in [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/local/sbin"),
    ] {
        if extra.is_dir() && !entries.contains(&extra) {
            entries.push(extra);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let extra = PathBuf::from("/usr/local/bin");
        if extra.is_dir() && !entries.contains(&extra) {
            entries.push(extra);
        }
    }
    if entries.is_empty() {
        return None;
    }
    std::env::join_paths(entries).ok()
}

fn is_bare_program_name(program: &str) -> bool {
    let mut components = Path::new(program).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

fn find_agent_program(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if !is_bare_program_name(program) {
        let candidate = PathBuf::from(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            for ext in windows_pathext() {
                let with_ext = PathBuf::from(format!("{program}{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
        return None;
    }
    let path_env = path_env.filter(|value| !value.is_empty())?;
    #[cfg(windows)]
    let pathext = windows_pathext();
    #[cfg(windows)]
    let has_extension = Path::new(program).extension().is_some();

    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if !has_extension {
            for ext in &pathext {
                let with_ext = dir.join(format!("{program}{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn windows_pathext() -> Vec<String> {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(str::to_owned)
        .collect()
}

fn resolve_agent_program(program: &str, path_env: Option<&OsStr>) -> PathBuf {
    find_agent_program(program, path_env).unwrap_or_else(|| PathBuf::from(program))
}

fn effective_agent_path(spec: &ResolvedExternalAgent) -> Option<OsString> {
    let effective_home = spec
        .env
        .get("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(policy::native_home);
    explicit_path_override(&spec.env)
        .map(OsString::from)
        .or_else(|| {
            augment_agent_path(
                std::env::var_os("PATH").as_deref(),
                effective_home.as_deref(),
            )
        })
}

pub(super) fn is_agent_available(spec: &ResolvedExternalAgent) -> bool {
    let effective_path = effective_agent_path(spec);
    find_agent_program(&spec.command, effective_path.as_deref()).is_some()
}

pub(super) fn resolved_program_path(spec: &ResolvedExternalAgent) -> PathBuf {
    let effective_path = effective_agent_path(spec);
    resolve_agent_program(&spec.command, effective_path.as_deref())
}

pub(super) fn is_isolated(agent: &ExternalAgent) -> bool {
    isolation::is_configured(agent)
}

fn agent_environment(command: &mut Command, effective_path: Option<&OsStr>) {
    // Inherit the user's native environment and strip only Agena's own variables.
    command
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| {
            let upper = key.to_string_lossy().to_ascii_uppercase();
            !upper.starts_with("AGENA_") && upper != "PATH"
        }));
    if let Some(path) = effective_path {
        command.env("PATH", path);
    }
    let no_proxy = match std::env::var("no_proxy").or_else(|_| std::env::var("NO_PROXY")) {
        Ok(existing) if !existing.trim().is_empty() => {
            format!("{existing},127.0.0.1,localhost,::1")
        }
        _ => "127.0.0.1,localhost,::1".into(),
    };
    command
        .env("NO_PROXY", &no_proxy)
        .env("no_proxy", &no_proxy);
}

pub(super) fn configure_command_env(command: &mut Command, spec: &ResolvedExternalAgent) {
    let effective_path = effective_agent_path(spec);
    agent_environment(command, effective_path.as_deref());
    command.envs(&spec.env);
}

impl AcpClient {
    pub(super) fn spawn(spec: ResolvedExternalAgent, cwd: &Path) -> Result<Self, AppError> {
        Self::spawn_with_directories(spec, cwd, &[])
    }

    pub(super) fn spawn_with_directories(
        spec: ResolvedExternalAgent,
        cwd: &Path,
        directories: &[PathBuf],
    ) -> Result<Self, AppError> {
        let effective_path = effective_agent_path(&spec);
        let program = resolve_agent_program(&spec.command, effective_path.as_deref());
        let mut command = Command::new(&program);
        command.args(&spec.args);
        agent_environment(&mut command, effective_path.as_deref());
        command.envs(&spec.env);
        command.current_dir(cwd);
        let isolation = isolation::wrap(&mut command, &spec, cwd, directories)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = agena_process::spawn(command).map_err(|error| {
            let setup = match &spec.id {
                ExternalAgent::Antigravity => format!(
                    "Install the official Antigravity CLI (`{}`) on the server's PATH (or configure an absolute path under `acp.agents.antigravity` in global settings), then sign in with `agy acp --login` or from the ACP session.",
                    spec.command
                ),
                ExternalAgent::Custom(_) => format!(
                    "Check that `{}` is installed on the server's PATH or configured with an absolute path under `acp.agents.{}` in global settings.",
                    spec.command,
                    spec.id.id()
                ),
            };
            AppError::Config(format!("Could not start {}: {error}. {setup}", spec.name))
        })?;
        let input = child
            .stdin()
            .take()
            .ok_or_else(|| AppError::Internal("external agent did not provide stdin".into()))?;
        let output = child
            .stdout()
            .take()
            .ok_or_else(|| AppError::Internal("external agent did not provide stdout".into()))?;
        let stderr = child
            .stderr()
            .take()
            .map(|pipe| StderrCapture::spawn(spec.id.clone(), pipe));
        let agent = spec.id.clone();
        Ok(Self {
            agent,
            spec,
            cwd: cwd.to_owned(),
            additional_directories: directories.to_vec(),
            isolation,
            child,
            input,
            output: FramedRead::new(output, LinesCodec::new_with_max_length(MAX_FRAME_BYTES)),
            stderr,
            next_id: 0,
            active_request: None,
            incomplete_write: false,
            terminal_auth: false,
            live_auth: None,
            reported_auth: None,
            air_index: false,
            plain_delete: false,
            preferred_version: None,
            providers_digest: None,
            capabilities: None,
            initialization: None,
            mcp: None,
            mcp_activity: None,
            persistent_http_mcp: None,
            persistent_stdio_mcp: None,
            native_work: None,
            opening_turn: Weak::new(),
            opening_replies: JoinSet::new(),
            pending: HashMap::new(),
            url_elicitations: HashMap::new(),
            antigravity_bridges: HashMap::new(),
            antigravity_update_steps: protocol::AntigravityUpdateStepsTracker::default(),
            antigravity_read_repair: protocol::AntigravityReadRepair::default(),
            antigravity_authenticated: false,
            stdout_auth_url: None,
        })
    }

    pub(super) fn use_plain_delete(&mut self) {
        self.plain_delete = true;
    }

    pub(super) fn set_preferred_version(&mut self, version: Option<Version>) {
        self.preferred_version = version;
    }

    pub(super) fn negotiated_version(&self) -> Option<Version> {
        self.capabilities.map(|caps| caps.version)
    }

    async fn initialize(&mut self, cancel: &CancellationToken) -> Result<Capabilities, AppError> {
        if let Some(capabilities) = self.capabilities {
            return Ok(capabilities);
        }
        let mut preferred_v1 = !self.air_index && self.preferred_version == Some(Version::V1);
        let mut requested = if self.air_index || preferred_v1 {
            // Claude exposes the AIR session index extension on v1 only;
            // memoized v1 peers also skip the wasted v2 probe process.
            Version::V1
        } else {
            Version::V2
        };
        let (initialized, version) = loop {
            let mut params = requested.initialize_params(
                &self.agent,
                self.spec.client_tools,
                self.terminal_auth,
            );
            if self.air_index {
                protocol::add_air_capability(&mut params, "sessionIndex");
            }
            let response = self
                .request_for(
                    STARTUP_TIMEOUT,
                    "initialize",
                    params,
                    SessionUpdates::Ignore,
                    cancel,
                )
                .await
                .unwrap_or_else(|_| {
                    let stderr = self
                        .stderr
                        .as_ref()
                        .map(StderrCapture::summary)
                        .unwrap_or_default();
                    if !stderr.is_empty() {
                        tracing::warn!(agent = self.agent.id(), %stderr, "ACP initialize timed out");
                    }
                    Err(AppError::Config(format!(
                        "{} did not answer ACP initialization.",
                        self.agent_label(),
                    )))
                });
            if preferred_v1 {
                match &response {
                    Ok(value) if requested.negotiated(value) == Some(Version::V1) => {}
                    Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                    _ => {
                        // A memoized v1 peer may have been upgraded to v2-only.
                        // Fall back cleanly to full v2 negotiation on a fresh process.
                        if cancel.is_cancelled() {
                            return Err(AppError::Cancelled);
                        }
                        let had_isolation = self.isolation.is_some();
                        let mut replacement = Self::spawn_with_directories(
                            self.spec.clone(),
                            &self.cwd,
                            &self.additional_directories,
                        )?;
                        if had_isolation && replacement.isolation.is_none() {
                            replacement.close().await;
                            return Err(AppError::Config(format!(
                                "{} ACP process isolation became unavailable during protocol fallback.",
                                self.agent_label()
                            )));
                        }
                        replacement.terminal_auth = self.terminal_auth;
                        replacement.plain_delete = self.plain_delete;
                        replacement.live_auth = self.live_auth.take();
                        let old = std::mem::replace(self, replacement);
                        if self.agent == ExternalAgent::Antigravity && !had_isolation {
                            tokio::spawn(async move { old.close().await });
                        } else {
                            old.close().await;
                        }
                        preferred_v1 = false;
                        self.preferred_version = None;
                        requested = Version::V2;
                        continue;
                    }
                }
            }
            if requested == Version::V2 {
                match &response {
                    Ok(value) if requested.negotiated(value) == Some(Version::V2) => {}
                    Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                    _ => {
                        // An older agent may select v1 or reject the v2 request.
                        // Open a fresh connection with the v1 client capabilities.
                        if cancel.is_cancelled() {
                            return Err(AppError::Cancelled);
                        }
                        let had_isolation = self.isolation.is_some();
                        let mut replacement = Self::spawn_with_directories(
                            self.spec.clone(),
                            &self.cwd,
                            &self.additional_directories,
                        )?;
                        if had_isolation && replacement.isolation.is_none() {
                            replacement.close().await;
                            return Err(AppError::Config(format!(
                                "{} ACP process isolation became unavailable during protocol fallback.",
                                self.agent_label()
                            )));
                        }
                        replacement.terminal_auth = self.terminal_auth;
                        replacement.plain_delete = self.plain_delete;
                        replacement.live_auth = self.live_auth.take();
                        let old = std::mem::replace(self, replacement);
                        if self.agent == ExternalAgent::Antigravity && !had_isolation {
                            tokio::spawn(async move { old.close().await });
                        } else {
                            old.close().await;
                        }
                        requested = Version::V1;
                        continue;
                    }
                }
            }
            let value = response?;
            let version = requested.negotiated(&value).ok_or_else(|| {
                AppError::Config(format!(
                    "{} selected an unsupported ACP protocol version.",
                    self.agent_label()
                ))
            })?;
            break (value, version);
        };
        let v2 = version == Version::V2;
        let v1 = &initialized["agentCapabilities"];
        let v2_session = &initialized["capabilities"]["session"];
        if v2 && !v2_session.is_object() {
            return Err(AppError::Config(format!(
                "{} does not provide ACP sessions.",
                self.agent_label()
            )));
        }
        let (session, mcp, prompt) = if v2 {
            (v2_session, &v2_session["mcp"], &v2_session["prompt"])
        } else {
            (
                &v1["sessionCapabilities"],
                &v1["mcpCapabilities"],
                &v1["promptCapabilities"],
            )
        };
        let supports = |value: &Value| {
            if v2 {
                value.is_object()
            } else {
                value == &Value::Bool(true) || value.is_object()
            }
        };
        let antigravity_version = initialized["agentInfo"]["version"].as_str();
        let antigravity_prompt_append = !v2
            && self.agent == ExternalAgent::Antigravity
            && v1["_meta"]["antigravity"]["systemPrompt"]["append"] == Value::Bool(true);
        let capabilities = Capabilities {
            version,
            auth_status: initialized
                .pointer(if v2 {
                    "/capabilities/auth/status"
                } else {
                    "/agentCapabilities/auth/status"
                })
                .is_some_and(supports),
            air_tasks: false,
            air_rewind: false,
            http_mcp: supports(&mcp["http"])
                || (!v2
                    && self.agent == ExternalAgent::Antigravity
                    && protocol::antigravity_supports_unadvertised_http_mcp(antigravity_version)),
            acp_mcp: supports(&mcp["acp"]),
            sse_mcp: !v2 && supports(&mcp["sse"]),
            stdio_mcp: !v2 || supports(&mcp["stdio"]),
            image: supports(&prompt["image"]),
            audio: supports(&prompt["audio"]),
            embedded_context: supports(&prompt["embeddedContext"]),
            skill: v2 && supports(&prompt["skill"]),
            skill_inline: v2 && supports(&prompt["skill"]["inline"]),
            load: !v2 && v1["loadSession"] == Value::Bool(true),
            resume: v2 || session["resume"].is_object(),
            close: v2 || session["close"].is_object(),
            delete: session["delete"].is_object(),
            options: session["options"].is_object(),
            lifecycle: lifecycle::LifecycleCapabilities::read(
                session,
                v2,
                antigravity_prompt_append,
            ),
        };
        let antigravity_auth_method = (!v2 && self.agent == ExternalAgent::Antigravity)
            .then(|| initialized["authMethods"].as_array())
            .flatten()
            .and_then(|methods| {
                // agy 1.5.29 dropped `oauth-business`; prefer `oauth-personal`
                // and fall back to `oauth-business` for older releases.
                ["oauth-personal", "oauth-business"]
                    .into_iter()
                    .find(|candidate| {
                        methods.iter().any(|method| {
                            method.as_str() == Some(*candidate)
                                || method["id"].as_str() == Some(*candidate)
                        })
                    })
            });
        if let Some(method_id) = antigravity_auth_method
            && !self.antigravity_authenticated
        {
            match self
                .request_for(
                    ANTIGRAVITY_AUTH_TIMEOUT,
                    "authenticate",
                    json!({"methodId": method_id}),
                    SessionUpdates::Ignore,
                    cancel,
                )
                .await
            {
                Ok(Ok(_)) => {
                    self.antigravity_authenticated = true;
                }
                Ok(Err(AppError::Cancelled)) => return Err(AppError::Cancelled),
                Ok(Err(
                    error @ AppError::ProviderClassified {
                        kind: ProviderErrorKind::Authentication,
                        ..
                    },
                )) => return Err(error),
                Ok(Err(error)) => {
                    if let Some(url) = self.latest_auth_url() {
                        return Err(AppError::ProviderClassified {
                            provider: self.agent_label().into(),
                            message: format!(
                                "{} requires authentication. Sign in at: {url}",
                                self.agent_label()
                            ),
                            kind: ProviderErrorKind::Authentication,
                            retryable: false,
                        });
                    }
                    self.antigravity_authenticated = true;
                    tracing::debug!(%error, "ignoring non-fatal Antigravity proactive authenticate response");
                }
                Err(_) => {
                    if let Some(url) = self.latest_auth_url() {
                        return Err(AppError::ProviderClassified {
                            provider: self.agent_label().into(),
                            message: format!(
                                "{} authentication timed out. Sign in at: {url}",
                                self.agent_label()
                            ),
                            kind: ProviderErrorKind::Authentication,
                            retryable: false,
                        });
                    }
                    tracing::warn!(
                        agent = self.agent_label(),
                        timeout_secs = ANTIGRAVITY_AUTH_TIMEOUT.as_secs(),
                        "Antigravity proactive authenticate timed out; failing initialization so the process is recycled"
                    );
                    return Err(AppError::ProviderClassified {
                        provider: self.agent_label().into(),
                        message: format!(
                            "{} authentication timed out while starting. Please try again.",
                            self.agent_label()
                        ),
                        kind: ProviderErrorKind::Timeout,
                        retryable: true,
                    });
                }
            }
        }
        self.capabilities = Some(capabilities);
        self.initialization = Some(initialized);
        Ok(capabilities)
    }

    fn latest_auth_url(&self) -> Option<String> {
        self.stdout_auth_url.clone().or_else(|| {
            self.stderr
                .as_ref()
                .and_then(StderrCapture::latest_auth_url)
        })
    }

    fn antigravity_version(&self) -> Option<&str> {
        self.initialization
            .as_ref()
            .and_then(|init| init["agentInfo"]["version"].as_str())
    }

    pub(super) async fn initialization(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<&Value, AppError> {
        self.initialize(cancel).await?;
        Ok(self
            .initialization
            .as_ref()
            .expect("successful ACP initialization"))
    }

    pub(super) fn uses_v2(&self) -> bool {
        self.capabilities
            .is_some_and(|caps| caps.version == Version::V2)
    }

    pub(super) fn agent(&self) -> &ExternalAgent {
        &self.agent
    }

    pub(super) fn agent_label(&self) -> &str {
        &self.spec.name
    }

    pub(super) fn enable_terminal_auth(&mut self) {
        self.terminal_auth = true;
    }

    pub(super) fn track_auth_status(&mut self, owner: super::auth::LiveStatus) {
        self.live_auth = Some(owner);
    }

    pub(super) fn supports_auth_status(&self) -> bool {
        self.capabilities.is_some_and(|caps| caps.auth_status)
    }

    pub(super) fn reported_auth_status(&self) -> Option<&ExternalAgentAuthStatus> {
        self.reported_auth.as_ref()
    }

    fn observe_auth_status(&mut self, params: &Value) {
        if self.supports_auth_status()
            && let Some(status) = super::auth::parse_status(params)
        {
            if let Some(owner) = &self.live_auth {
                owner.update(status.clone());
            }
            self.reported_auth = Some(status);
        }
    }

    pub(super) async fn prompt_capabilities(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<PromptCapabilities, AppError> {
        let caps = self.initialize(cancel).await?;
        Ok(PromptCapabilities {
            image: caps.image,
            audio: caps.audio,
            embedded_context: caps.embedded_context,
            skill: caps.skill,
            skill_inline: caps.skill_inline,
        })
    }

    pub(super) async fn call(
        &mut self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.request_for(
            STARTUP_TIMEOUT,
            method,
            params,
            SessionUpdates::Ignore,
            cancel,
        )
        .await
        .map_err(|_| AppError::Config(format!("The external agent did not answer {method}.")))?
    }

    pub(super) async fn call_with_input(
        &mut self,
        method: &str,
        params: Value,
        host: &input_requests::Host,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.request_for(
            input_requests::INPUT_TIMEOUT + STARTUP_TIMEOUT,
            method,
            params,
            SessionUpdates::RequestInput(host),
            cancel,
        )
        .await
        .map_err(|_| AppError::Config(format!("The external agent did not answer {method}.")))?
    }

    pub(super) async fn bridge(
        &mut self,
        turn: Arc<ExternalTurn>,
    ) -> Result<Option<mcp::Bridge>, AppError> {
        let caps = self.initialize(&turn.control.cancel).await?;
        self.opening_turn = Arc::downgrade(&turn);
        let v2 = caps.version == Version::V2;
        if v2 || caps.air_tasks {
            self.native_work = Some(cancellation::Connection::register(&turn, caps.air_tasks));
        }
        let supported = [
            (
                "http",
                caps.http_mcp && self.isolation.is_none(),
                mcp::Kind::Http,
            ),
            ("acp", caps.acp_mcp, mcp::Kind::Acp),
            (
                "sse",
                caps.sse_mcp && self.isolation.is_none(),
                mcp::Kind::Sse,
            ),
            ("stdio", caps.stdio_mcp, mcp::Kind::Stdio { typed: v2 }),
        ];
        let preference = std::env::var("AGENA_ACP_MCP_TRANSPORT").ok();
        let available = supported.into_iter().filter(|(_, supported, _)| *supported);
        let Some((_, _, kind)) = available
            .clone()
            .find(|(name, _, _)| preference.as_deref() == Some(*name))
            .or_else(|| available.into_iter().next())
        else {
            let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
                kind: "external_agent_mcp_unavailable".into(),
                summary: format!(
                    "{} did not advertise an MCP transport compatible with Agena. Agena tools are unavailable for this turn.",
                    self.agent_label(),
                ),
                detail: None,
                title: Some("Agena tools unavailable".into()),
            })?;
            let request = super::RequestId::new();
            super::persist(|| turn.attempt.notice(request, notice.clone()))
                .await
                .map_err(super::kernel_error)?;
            return Ok(None);
        };
        let relay = self
            .isolation
            .as_ref()
            .map(isolation::Isolation::relay_socket);
        let bridge = mcp::Bridge::start(
            turn,
            kind,
            relay,
            &mut self.persistent_http_mcp,
            &mut self.persistent_stdio_mcp,
        )
        .await?;
        self.mcp = bridge.acp_endpoint();
        self.mcp_activity = Some(bridge.tool_progress());
        Ok(Some(bridge))
    }

    pub(super) fn can_reopen_session(&self) -> bool {
        self.capabilities
            .is_some_and(|caps| caps.resume || caps.load)
    }

    fn is_antigravity_catalog_server(&self) -> bool {
        if self.agent != ExternalAgent::Antigravity {
            return false;
        }
        self.initialization.as_ref().is_some_and(|init| {
            init["agentCapabilities"]["_meta"]["antigravity"]["tier"] == Value::Bool(true)
                || init["agentInfo"]["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("Antigravity ACP Server"))
        })
    }

    /// Detects when an ACP peer returned a setup/options response without a
    /// model catalog despite either being a real Antigravity server (which
    /// always advertises models when its backend is healthy) or having
    /// previously advertised models in this session.
    pub(super) fn is_degraded_model_catalog(
        &self,
        response: &Value,
        advertised: &[ExternalAgentOption],
        previous_state: Option<&ExternalAgentState>,
    ) -> bool {
        if super::options::has_model_option(advertised) {
            return false;
        }
        if self.is_antigravity_catalog_server() {
            return true;
        }
        let response_advertises_options = self.uses_v2()
            || response.get("configOptions").is_some()
            || response.get("modes").is_some()
            || response.get("models").is_some();
        response_advertises_options
            && previous_state.is_some_and(|prev| super::options::has_model_option(&prev.options))
    }

    pub(super) fn model_catalog_unavailable_error(&self) -> AppError {
        tracing::warn!(
            agent = self.agent.id(),
            "ACP peer returned no available models during session setup; refusing degraded session"
        );
        AppError::ProviderClassified {
            provider: self.agent_label().into(),
            message: format!(
                "{} could not load its model catalog during session startup. Check network connectivity and retry.",
                self.agent_label()
            ),
            kind: ProviderErrorKind::Connection,
            retryable: true,
        }
    }

    pub(super) async fn start_with_context(
        &mut self,
        cwd: &Path,
        mcp: Option<Value>,
        previous: Option<(&str, &ExternalAgentState)>,
        has_images: bool,
        purpose: OpenPurpose,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<OpenedSession, AppError> {
        self.prepare_provider_routes(cancel).await?;
        let setup = async {
            let capabilities = self.initialize(cancel).await?;
            if has_images && !capabilities.image {
                return Err(AppError::Config(format!(
                    "{} does not support image input over ACP. Send the image as a project file reference.",
                    self.agent_label()
                )));
            }
            let opened = |id: String,
                          resumed,
                          response: &Value,
                          states: &mut OpeningStates,
                          replacements| {
                let OpeningState {
                    mut state,
                    activity,
                    ..
                } = states.remove(&id).unwrap_or_default();
                super::state::apply_setup_response(
                    &mut state,
                    response,
                    capabilities.version == Version::V2,
                );
                OpenedSession {
                    options: state.options.clone(),
                    state,
                    activity,
                    id,
                    resumed,
                    missing_previous: false,
                    replacements,
                    close_supported: capabilities.close,
                    delete_supported: capabilities.delete,
                }
            };
            let mcp_servers = Vec::from_iter(mcp);
            let mut params = json!({"cwd": cwd, "mcpServers": mcp_servers});
            context.apply(&mut params, capabilities.lifecycle)?;
            policy::apply_to_session(&self.agent, self.antigravity_version(), &mut params);
            let mut missing_previous = false;
            if let Some((previous, state)) = previous {
                let mut resume = params.clone();
                resume["sessionId"] = json!(previous);
                if purpose == OpenPurpose::RetryPrompt {
                    resume["replayFrom"] = json!({"type": "start"});
                }
                self.apply_initial_config_options(cwd, &mut resume, context, cancel)
                    .await?;
                let methods = [
                    ("session/resume", capabilities.resume),
                    ("session/load", capabilities.load),
                ];
                for (method, supported) in methods {
                    if !supported {
                        continue;
                    }
                    // A resume without replay can carry live updates before
                    // the response. Stage them until the resume succeeds.
                    let mut states = OpeningStates::from([(
                        previous.to_owned(),
                        OpeningState {
                            state: state.clone(),
                            ..OpeningState::default()
                        },
                    )]);
                    let mut replacements = OpeningMessages {
                        replayed_users: (purpose == OpenPurpose::RetryPrompt)
                            .then(ReplayedUsers::default),
                        ..Default::default()
                    };
                    match self
                        .request(
                            method,
                            resume.clone(),
                            SessionUpdates::Opening(
                                &mut states,
                                Some((previous, &mut replacements)),
                            ),
                            cancel,
                        )
                        .await
                    {
                        Ok(response) => {
                            let advertised = config_options(&response);
                            let observed_model_update = states
                                .get(previous)
                                .is_some_and(|opening| opening.observed_model_option);
                            if !observed_model_update
                                && self.is_degraded_model_catalog(
                                    &response,
                                    &advertised,
                                    Some(state),
                                )
                            {
                                return Err(self.model_catalog_unavailable_error());
                            }
                            if let Some(replay) = &mut replacements.replayed_users
                                && !replay.complete
                            {
                                tracing::debug!(
                                    "ACP v2 resume succeeded without a replay_complete update"
                                );
                                replay.complete = true;
                            }
                            let mut session = opened(
                                previous.to_owned(),
                                true,
                                &response,
                                &mut states,
                                replacements,
                            );
                            self.restore_resumed_native_options(
                                &mut session,
                                &response,
                                state,
                                context,
                                cancel,
                            )
                            .await?;
                            self.drain_initial_commands(&mut session, cancel).await?;
                            return Ok(session);
                        }
                        Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                        Err(
                            error @ AppError::ProviderClassified {
                                kind: ProviderErrorKind::Authentication,
                                ..
                            },
                        ) => {
                            return Err(error);
                        }
                        Err(error) => {
                            tracing::warn!(
                                agent = self.agent.id(),
                                session_id = previous,
                                %method,
                                rejection = ?replacements.resume_rejection,
                                %error,
                                "could not reopen external agent session"
                            );
                            match replacements.resume_rejection {
                                Some(ResumeRejection::Missing) => missing_previous = true,
                                Some(ResumeRejection::Unsupported) => {}
                                Some(ResumeRejection::PeerError)
                                    if method == "session/resume" && capabilities.load => {}
                                Some(ResumeRejection::PeerError) | None => {
                                    return Err(AppError::ExternalAgentResumeUnavailable);
                                }
                            }
                        }
                    }
                }
                if !missing_previous || purpose == OpenPurpose::ResumeOnly {
                    return Err(AppError::ExternalAgentResumeUnavailable);
                }
            }
            if purpose == OpenPurpose::RetryPrompt {
                return Err(AppError::ExternalAgentPromptUncertain);
            }
            let mut states = OpeningStates::new();
            if let Some(work) = &self.native_work {
                work.set_root(None);
            }
            self.apply_initial_config_options(cwd, &mut params, context, cancel)
                .await?;
            let created = self
                .request(
                    "session/new",
                    params,
                    SessionUpdates::Opening(&mut states, None),
                    cancel,
                )
                .await?;
            let id = created
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 4096)
                .ok_or_else(|| {
                    AppError::Internal("external agent did not return a session ID".into())
                })?;
            if let Some(work) = &self.native_work {
                work.set_root(Some(id));
            }
            let advertised = config_options(&created);
            let observed_model_update = states
                .get(id)
                .is_some_and(|opening| opening.observed_model_option);
            let mut session = opened(
                id.to_owned(),
                false,
                &created,
                &mut states,
                OpeningMessages::default(),
            );
            if !observed_model_update && self.is_degraded_model_catalog(&created, &advertised, None)
            {
                self.close_ephemeral(&session, cancel).await;
                return Err(self.model_catalog_unavailable_error());
            }
            session.missing_previous = missing_previous;
            self.apply_native_default_options(&mut session, &created, context, cancel)
                .await?;
            self.drain_initial_commands(&mut session, cancel).await?;
            Ok(session)
        };
        setup.await
    }

    /// ACP v1 peers such as Antigravity emit `available_commands_update` (and
    /// initial `usage_update`) as trailing `session/update` notifications right
    /// after `session/new` / `session/load` / `session/resume` returns. Wait
    /// briefly so the session's slash command catalog is populated immediately
    /// (both for option inspection and before the first turn's command routing).
    async fn drain_initial_commands(
        &mut self,
        session: &mut OpenedSession,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if self.uses_v2() || !session.state.commands.is_empty() {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let frame = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                _ = tokio::time::sleep(remaining) => break,
                frame = self.output.next() => frame,
            };
            let Some(Ok(line)) = frame else {
                break;
            };
            let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("id").is_some() {
                break;
            }
            if message.get("method").and_then(Value::as_str) != Some("session/update") {
                continue;
            }
            let Some(params) = message.get_mut("params") else {
                continue;
            };
            let target = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if target != session.id {
                continue;
            }
            let Some(update) = params.get_mut("update") else {
                continue;
            };
            self.normalize_session_update(update);
            if super::state::apply_update(&mut session.state, update)
                && !session.state.options.is_empty()
            {
                session.options = session.state.options.clone();
            }
            if !session.state.commands.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn set_option(
        &mut self,
        session: &mut OpenedSession,
        kind: &ExternalAgentOptionKind,
        value: &str,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let mut effective_value = value.to_owned();
        let mut allow_unlisted_model = false;
        let mut legacy_family_match: Option<String> = None;
        if self.agent == ExternalAgent::Antigravity {
            if *kind == ExternalAgentOptionKind::Mode {
                let available: Vec<&str> = session
                    .options
                    .iter()
                    .filter(|option| option.kind == ExternalAgentOptionKind::Mode)
                    .flat_map(|option| option.choices.iter().map(|choice| choice.value.as_str()))
                    .collect();
                effective_value = policy::antigravity_session_mode(value, &available).to_owned();
            } else if *kind == ExternalAgentOptionKind::Model {
                let listed: Vec<&str> = session
                    .options
                    .iter()
                    .filter(|option| option.kind == ExternalAgentOptionKind::Model)
                    .flat_map(|option| option.choices.iter().map(|choice| choice.value.as_str()))
                    .collect();
                if !listed.contains(&value)
                    && let Some(family) = policy::legacy_antigravity_family(&listed, value)
                {
                    allow_unlisted_model = true;
                    legacy_family_match = Some(family.to_owned());
                }
            }
        }
        let option = session
            .options
            .iter()
            .find(|option| {
                &option.kind == kind
                    && (allow_unlisted_model
                        || option
                            .choices
                            .iter()
                            .any(|choice| choice.value == effective_value))
            })
            .ok_or_else(|| {
                AppError::Config(format!(
                    "{} no longer offers the selected {}. Open its options and choose an available value.",
                    self.agent_label(),
                    kind.label(),
                ))
            })?;
        if option.current_value == effective_value {
            return Ok(());
        }
        // Preserve the full 1.3 model ID (including its thinking-level suffix)
        // when forwarding to `session/set_config_option` / `session/set_model`.
        let target_value = effective_value.as_str();
        let legacy_mode = option.legacy_mode && !self.uses_v2();
        let legacy_model = option.legacy_model && !self.uses_v2();
        let legacy = legacy_mode || legacy_model;
        let (method, params) = if legacy_mode {
            (
                "session/set_mode",
                json!({"sessionId": session.id, "modeId": target_value}),
            )
        } else if legacy_model {
            (
                "session/set_model",
                json!({"sessionId": session.id, "modelId": target_value}),
            )
        } else {
            use agena_domain::ExternalAgentOptionType;
            let (value, config_type) = match option.value_type {
                ExternalAgentOptionType::Select => (Value::String(target_value.to_owned()), "id"),
                ExternalAgentOptionType::Boolean => {
                    (Value::Bool(target_value == "true"), "boolean")
                }
            };
            let mut params = json!({
                "sessionId": session.id,
                "configId": option.id,
                "value": value
            });
            if self.uses_v2() || config_type == "boolean" {
                params["type"] = Value::String(config_type.into());
            }
            ("session/set_config_option", params)
        };
        session.state.options.clone_from(&session.options);
        let mut states = OpeningStates::from([(
            session.id.clone(),
            OpeningState {
                state: std::mem::take(&mut session.state),
                activity: session.activity,
                observed_model_option: false,
            },
        )]);
        let replacements = session
            .resumed
            .then_some((session.id.as_str(), &mut session.replacements));
        let response = self
            .request(
                method,
                params,
                SessionUpdates::Opening(&mut states, replacements),
                cancel,
            )
            .await;
        let opening = states.remove(&session.id).unwrap_or_default();
        session.state = opening.state;
        session.activity = opening.activity;
        let response = response?;
        if legacy {
            if let Some(mode) = session
                .state
                .options
                .iter_mut()
                .find(|option| &option.kind == kind)
            {
                mode.current_value = target_value.to_owned();
            }
        } else if response["configOptions"].is_array() {
            let parsed = config_options(&response);
            session.state.options =
                super::options::preserve_missing_model_options(&session.state.options, parsed);
        }
        session.options.clone_from(&session.state.options);
        if !session.options.iter().any(|option| {
            &option.kind == kind
                && (option.current_value == target_value
                    || option.current_value == effective_value
                    || legacy_family_match
                        .as_deref()
                        .is_some_and(|family| option.current_value == family))
        }) {
            return Err(AppError::Config(format!(
                "{} did not confirm the selected {}.",
                self.agent_label(),
                kind.label(),
            )));
        }
        Ok(())
    }

    /// Release an unbound session that cannot be kept or reused.
    pub(super) async fn close_ephemeral(
        &mut self,
        session: &OpenedSession,
        cancel: &CancellationToken,
    ) {
        for (method, supported) in [
            ("session/close", session.close_supported),
            ("session/delete", session.delete_supported),
        ] {
            if supported {
                let _ = self
                    .request_for(
                        Duration::from_secs(2),
                        method,
                        json!({"sessionId": session.id}),
                        SessionUpdates::Ignore,
                        cancel,
                    )
                    .await;
            }
        }
    }

    pub(super) async fn prompt(
        &mut self,
        session: &str,
        prompt: Vec<Value>,
        activity: ActivitySnapshot,
        replayed_users: Option<ReplayedUsers>,
        turn: &Arc<ExternalTurn>,
    ) -> Result<PromptResult, AppError> {
        self.prompt_with_idempotency(session, prompt, activity, replayed_users, turn, None)
            .await
    }

    pub(super) async fn prompt_followup(
        &mut self,
        session: &str,
        prompt: Vec<Value>,
        followup_index: usize,
        turn: &Arc<ExternalTurn>,
    ) -> Result<PromptResult, AppError> {
        let key = format!("{}:stop:{followup_index}", turn.control.execution);
        self.prompt_with_idempotency(
            session,
            prompt,
            ActivitySnapshot::default(),
            None,
            turn,
            Some(key),
        )
        .await
    }

    async fn prompt_with_idempotency(
        &mut self,
        session: &str,
        prompt: Vec<Value>,
        activity: ActivitySnapshot,
        replayed_users: Option<ReplayedUsers>,
        turn: &Arc<ExternalTurn>,
        idempotency_key: Option<String>,
    ) -> Result<PromptResult, AppError> {
        if let Some(work) = &self.native_work {
            work.set_root(Some(session));
        }
        let mut params = json!({"sessionId": session});
        params["prompt"] = Value::Array(prompt);
        if self.uses_v2() {
            params["idempotencyKey"] =
                json!(idempotency_key.unwrap_or_else(|| turn.control.execution.to_string()));
        }
        let steering_method = if self.uses_v2()
            || (self.agent == ExternalAgent::Antigravity
                && protocol::antigravity_steers_with_prompt(self.antigravity_version()))
        {
            Some("session/prompt")
        } else if self.initialization.as_ref().is_some_and(|init| {
            init.pointer("/_meta/steering/supported") == Some(&Value::Bool(true))
        }) {
            Some("_session/steering")
        } else {
            None
        };
        if self.agent == ExternalAgent::Antigravity {
            self.antigravity_read_repair.reset();
        }
        let v2 = self.uses_v2();
        let previous_tail = turn.transcript.lock().await.cursor_tail();
        let mut lifecycle = PromptLifecycle::new(
            activity,
            previous_tail.clone(),
            self.capabilities.is_some_and(|caps| caps.air_rewind),
        );
        lifecycle.replayed_users = replayed_users;
        const MAX_TRANSIENT_PROMPT_ATTEMPTS: usize = 2;
        let mut attempt = 0usize;
        let mut prompt_started_at;
        let result = loop {
            attempt += 1;
            prompt_started_at = Instant::now();
            let mut lease = None;
            let steering = steering_method.map(|method| {
                let (registration, receiver) = turn.offer_steering();
                lease = Some(registration);
                (method, receiver)
            });
            let attempt_result = self
                .request(
                    "session/prompt",
                    params.clone(),
                    SessionUpdates::Turn {
                        turn,
                        session,
                        steering,
                        lifecycle: Some(&mut lifecycle),
                    },
                    &turn.control.cancel,
                )
                .await;
            drop(lease);
            let mcp_used = self.mcp_activity.as_ref().is_some_and(|progress| {
                let state = *progress.activity.borrow();
                state.active > 0 || state.finished_at.is_some()
            });
            let has_side_effects = lifecycle.has_side_effects() || mcp_used;
            if should_retry_prompt(
                v2,
                has_side_effects,
                &attempt_result,
                attempt,
                MAX_TRANSIENT_PROMPT_ATTEMPTS,
                turn.control.cancel.is_cancelled(),
            ) {
                tracing::warn!(
                    agent = self.agent.id(),
                    attempt,
                    "retrying transient ACP session/prompt error"
                );
                tokio::select! {
                    biased;
                    _ = turn.control.cancel.cancelled() => break Err(AppError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                let preserved_replayed = lifecycle.replayed_users.take();
                lifecycle = PromptLifecycle::new(
                    activity,
                    previous_tail.clone(),
                    self.capabilities.is_some_and(|caps| caps.air_rewind),
                );
                lifecycle.replayed_users = preserved_replayed;
                if self.agent == ExternalAgent::Antigravity {
                    self.antigravity_read_repair.reset();
                }
                continue;
            }
            break attempt_result;
        };
        if self.agent == ExternalAgent::Antigravity {
            self.antigravity_read_repair.reset();
        }
        if !turn.control.cancel.is_cancelled() {
            let succeeded = result.as_ref().is_ok_and(|value| {
                !matches!(value["stopReason"].as_str(), Some("cancelled" | "error"))
            });
            if result.is_ok() {
                turn.transcript
                    .lock()
                    .await
                    .record_cursor_tail(&turn.round, lifecycle.cursor_tail())
                    .await?;
            }
            turn.finish_transcript(succeeded).await?;
        }
        let result = result?;
        let stop_reason = result["stopReason"].as_str();
        match stop_reason {
            Some("cancelled") => Err(AppError::Cancelled),
            Some("error") => Err(self.peer_error("session/prompt", &result["error"])),
            None if !v2 => Err(AppError::Internal(
                "external agent did not return a turn outcome".into(),
            )),
            _ => {
                if let Some((kind, title, summary)) = match stop_reason {
                    Some("refusal") => Some((
                        "external_agent_refusal",
                        "Response refused",
                        format!("{} refused to complete this request.", self.agent_label()),
                    )),
                    Some("max_tokens") => Some((
                        "external_agent_max_tokens",
                        "Output limit reached",
                        format!(
                            "{} stopped early because it reached the maximum output token limit.",
                            self.agent_label()
                        ),
                    )),
                    _ => None,
                } {
                    let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
                        kind: kind.into(),
                        summary,
                        detail: None,
                        title: Some(title.into()),
                    })?;
                    let request = super::RequestId::new();
                    super::persist(|| turn.attempt.notice(request, notice.clone()))
                        .await
                        .map_err(super::kernel_error)?;
                }
                let duration_ms =
                    u64::try_from(prompt_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                let mut usage = (v2 || self.agent == ExternalAgent::Antigravity)
                    .then(|| {
                        protocol::foreground_usage_for_agent(
                            &result["usage"],
                            self.agent == ExternalAgent::Antigravity,
                        )
                    })
                    .flatten();
                if let Some(ref mut recorded) = usage
                    && recorded.request_performance.is_none()
                    && duration_ms > 0
                {
                    let generated_tokens = recorded
                        .output_tokens
                        .saturating_add(recorded.reasoning_tokens);
                    recorded.request_performance = Some(agena_domain::RequestPerformance {
                        duration_ms,
                        ttft_ms: None,
                        generation_ms: None,
                        generated_tokens: (generated_tokens > 0).then_some(generated_tokens),
                    });
                }
                Ok(PromptResult {
                    stop_reason: stop_reason.map(str::to_owned),
                    // Claude v1 and Antigravity v1 report per-turn usage in
                    // the prompt response; Antigravity's outputTokens already
                    // includes thoughtTokens.
                    usage,
                    fork_cursor: lifecycle.into_fork_cursor_for_agent(&self.agent),
                })
            }
        }
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        updates: SessionUpdates<'_>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.request_with_timeout(None, method, params, updates, cancel)
            .await
            .expect("unbounded ACP request cannot time out")
    }

    async fn request_with_timeout(
        &mut self,
        duration: Option<Duration>,
        method: &str,
        params: Value,
        updates: SessionUpdates<'_>,
        cancel: &CancellationToken,
    ) -> Result<Result<Value, AppError>, tokio::time::error::Elapsed> {
        let session = match &updates {
            SessionUpdates::Turn { session, .. } => Some(*session),
            _ => None,
        };
        let mut steering_requests = HashMap::new();
        let mut replies = std::mem::take(&mut self.opening_replies);
        let exchange = self.request_loop(
            method,
            params,
            updates,
            cancel,
            &mut steering_requests,
            &mut replies,
        );
        let result = match duration {
            Some(duration) => tokio::time::timeout(duration, exchange).await,
            None => Ok(exchange.await),
        };
        if matches!(&result, Ok(Ok(_))) {
            self.active_request = None;
            self.opening_replies = replies;
        } else {
            if (cancel.is_cancelled()
                || matches!(
                    &result,
                    Ok(Err(AppError::ExternalAgentPromptInactive { .. }))
                ))
                && let Some(session) = session
                && let Some(request) = self.active_request.take()
            {
                self.cancel_foreground(session, request, steering_requests.into_keys())
                    .await;
            } else {
                self.abandon_request().await;
            }
            // Client tools and passive inputs settle their local state after
            // withdrawal, even when there is no longer a peer to answer.
            while replies.join_next().await.is_some() {}
        }
        result
    }

    async fn request_for(
        &mut self,
        duration: Duration,
        method: &str,
        params: Value,
        updates: SessionUpdates<'_>,
        cancel: &CancellationToken,
    ) -> Result<Result<Value, AppError>, tokio::time::error::Elapsed> {
        self.request_with_timeout(Some(duration), method, params, updates, cancel)
            .await
    }

    async fn request_loop(
        &mut self,
        method: &str,
        params: Value,
        mut updates: SessionUpdates<'_>,
        cancel: &CancellationToken,
        steering_requests: &mut HashMap<u64, steering::Request>,
        replies: &mut PeerReplies,
    ) -> Result<Value, AppError> {
        if self.air_index && !index::allowed_request(method) {
            return Err(AppError::Internal(
                "Unexpected request on the ACP session index connection.".into(),
            ));
        }
        self.next_id += 1;
        let id = self.next_id;
        let request_input = match &updates {
            SessionUpdates::RequestInput(host) => Some(*host),
            _ => None,
        };
        let startup = matches!(&updates, SessionUpdates::Opening(..));
        let opening_target = params["sessionId"].as_str().map(str::to_owned);
        let opening = if startup {
            self.opening_turn.upgrade()
        } else {
            None
        };
        let opening_session = opening.as_ref().and(opening_target.as_deref());
        let opening_scope = opening.as_ref().zip(opening_session);
        if method == "session/resume"
            && self.uses_v2()
            && let Some(work) = &self.native_work
        {
            work.set_root(opening_session);
        }
        let (turn, mut steering, mut prompt) = match &mut updates {
            SessionUpdates::Turn {
                turn,
                session,
                steering,
                lifecycle,
            } => (Some((*turn, *session)), steering.take(), lifecycle.take()),
            _ => (None, None, None),
        };
        let v2 = self.uses_v2();
        let retain_opening_requests = v2 && opening_scope.is_some();
        let mut v1_result = None;
        {
            let mut request = json!({"jsonrpc":"2.0", "id":id, "method":method});
            request["params"] = params;
            self.write(&request, cancel).await?;
            self.active_request = Some(ActiveRequest {
                id,
                awaiting_reply: true,
            });
        }
        let mut inactivity = if turn.is_some() {
            Some(PromptIdle::after_send(self.mcp_activity.clone()))
        } else if startup {
            Some(PromptIdle::new(STARTUP_TIMEOUT, self.mcp_activity.clone()))
        } else {
            None
        };
        let mut antigravity_bridge = if self.agent == ExternalAgent::Antigravity
            && let Some((turn, root)) = turn
            && let Some(app_data_dir) = policy::antigravity_app_data_dir(&self.spec)
        {
            Some(match self.antigravity_bridges.remove(root) {
                Some(existing) => existing,
                None => {
                    let mut bridge = antigravity::AntigravitySubagentBridge::new(
                        app_data_dir,
                        root.to_owned(),
                        turn.mirrored_subagent_ids().await,
                    );
                    bridge.seed_existing_terminal_children();
                    bridge
                }
            })
        } else {
            None
        };
        let mut antigravity_poll = if antigravity_bridge.is_some() {
            let mut interval = tokio::time::interval(Duration::from_millis(750));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            Some(interval)
        } else {
            None
        };
        let antigravity_refresh_notify = if antigravity_bridge.is_some() {
            turn.map(|(turn, _)| turn.antigravity_refresh_notify())
        } else {
            None
        };
        let mut antigravity_last_real_progress = Instant::now();
        let mut prompt_started_at = std::time::SystemTime::now();
        let mut steer_boundary = protocol::AntigravitySteerBoundary::default();
        // Antigravity >= 1.5.0 steers via a long-running v1 `session/prompt`
        // RPC that does not reply until the steered work completes. Track those
        // in-flight prompt steers separately from immediate-ack steering RPCs so
        // callers are released on dispatch instead of blocking/timing out.
        let mut antigravity_prompt_steers: HashMap<u64, super::RequestId> = HashMap::new();
        let mut pending_antigravity_preempt_steers: VecDeque<(u64, super::RequestId, Value)> =
            VecDeque::new();
        let mut antigravity_preempting = false;
        let mut active_root_tool_calls: HashSet<String> = HashSet::new();
        let mut antigravity_active_subagents = false;
        const MAX_ALIVE_SUBAGENT_SILENCE: Duration = Duration::from_secs(1800);
        // Requests and updates share the transcript mutex. Let request tasks
        // make progress while the stream loop records updates.
        loop {
            let original_prompt_awaiting = self
                .active_request
                .as_ref()
                .is_some_and(|request| request.awaiting_reply);
            if antigravity_preempting
                && !original_prompt_awaiting
                && antigravity_prompt_steers.is_empty()
            {
                antigravity_preempting = false;
                v1_result = None;
                if let Some((turn, _root)) = turn {
                    while let Some((request_id, steer_id, params)) =
                        pending_antigravity_preempt_steers.pop_front()
                    {
                        if let Err(error) = self
                            .write(
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": request_id,
                                    "method": "session/prompt",
                                    "params": params,
                                }),
                                cancel,
                            )
                            .await
                        {
                            record_steer_error_notice(
                                turn,
                                super::RequestId::new(),
                                error.to_string(),
                            )
                            .await?;
                            if self.incomplete_write {
                                return Err(error);
                            }
                            continue;
                        }
                        steer_boundary.on_steer_dispatched();
                        prompt_started_at = std::time::SystemTime::now();
                        antigravity_last_real_progress = Instant::now();
                        if let Some(inactivity) = &mut inactivity {
                            inactivity.record();
                        }
                        antigravity_prompt_steers.insert(request_id, steer_id);
                    }
                }
            }
            let steering_pending = !steering_requests.is_empty()
                || !antigravity_prompt_steers.is_empty()
                || !pending_antigravity_preempt_steers.is_empty();
            if v2
                && let Some(result) = prompt
                    .as_mut()
                    .and_then(|prompt| prompt.take_result(steering_pending))
            {
                self.finish_interactions(replies, cancel).await?;
                return Ok(result);
            }
            if v1_result.is_some()
                && !steering_pending
                && !original_prompt_awaiting
                && let Some((turn, root)) = turn
            {
                if let Some(mut bridge) = antigravity_bridge.take() {
                    let final_poll = bridge.poll();
                    turn.update_antigravity_children(final_poll.active_children);
                    for (source, update) in final_poll.updates {
                        apply_native_session_update(turn, root, &source, &update).await?;
                    }
                    for (source, update) in bridge.settle_alive_as_idle() {
                        apply_native_session_update(turn, root, &source, &update).await?;
                    }
                    turn.update_antigravity_children(Vec::new());
                    self.antigravity_bridges.insert(root.to_owned(), bridge);
                }
                if !turn.has_native_background().await {
                    self.finish_interactions(replies, cancel).await?;
                    return Ok(v1_result.take().expect("checked completed v1 result"));
                }
            }
            let completion_deadline = v2
                .then(|| prompt.as_ref()?.completion_deadline(steering_pending))
                .flatten();
            // A silent background terminal can remain live after the Agent
            // completes its prompt. Inactivity applies to pending input and
            // foreground work, not to a reported independent task.
            let background_only = !steering_pending
                && !original_prompt_awaiting
                && (v1_result.is_some()
                    || (v2 && prompt.as_ref().is_some_and(|p| p.waiting_for_background())));
            self.prune_expired_url_elicitations();
            let authorizing_until = self.url_elicitations.values().copied().max();
            let line = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                id = abandoned_steering(steering_requests), if !steering_requests.is_empty() => {
                    steering_requests.remove(&id);
                    self.abandon_rpc(id).await;
                    continue;
                }
                Some(reply) = replies.join_next(), if !replies.is_empty() => {
                    if let Some((read_session, tool_call_id)) = self.reply_to_interaction(reply, cancel).await?
                        && let Some((turn, root)) = turn
                    {
                        let synthetic = json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": tool_call_id,
                            "status": "completed",
                        });
                        if read_session == root {
                            update_active_root_tool_calls(&mut active_root_tool_calls, &synthetic);
                        }
                        if let Some(inactivity) = &mut inactivity {
                            inactivity.observe_update(read_session == root, &synthetic);
                        }
                        turn.update_native(root, &read_session, &synthetic).await?;
                    }
                    if let Some(inactivity) = &mut inactivity {
                        inactivity.record();
                    }
                    if let Some((turn, _)) = turn
                        && self.pending.is_empty()
                    {
                        turn.control.phase(agena_domain::ExecutionPhase::StreamingModel);
                    }
                    continue;
                }
                Some(request) = async {
                    match steering.as_mut() {
                        Some((_, receiver)) => receiver.recv().await,
                        None => std::future::pending().await,
                    }
                }, if steering_requests.len()
                    + antigravity_prompt_steers.len()
                    + pending_antigravity_preempt_steers.len()
                    < 8
                    && (v1_result.is_none()
                        || !antigravity_prompt_steers.is_empty()
                        || !pending_antigravity_preempt_steers.is_empty()) =>
                {
                    if request.answer.is_closed() {
                        continue;
                    }
                    let Some((turn, root)) = turn else { unreachable!("steering is scoped to a prompt") };
                    let steer_method = steering.as_ref().expect("steering receiver").0;
                    let antigravity_prompt_steer = self.agent == ExternalAgent::Antigravity
                        && steer_method == "session/prompt";
                    if antigravity_prompt_steer
                        && self.pending.values().any(|pending| {
                            matches!(
                                pending.kind,
                                InteractionKind::Permission | InteractionKind::Form
                            )
                        })
                    {
                        let _ = request
                            .answer
                            .send(Ok(steering::SteerAttempt::FallbackToNormalSubmit));
                        continue;
                    }
                    let capabilities = self
                        .capabilities
                        .map(|caps| PromptCapabilities {
                            image: caps.image,
                            audio: caps.audio,
                            embedded_context: caps.embedded_context,
                            skill: caps.skill,
                            skill_inline: caps.skill_inline,
                        })
                        .unwrap_or_default();
                    let (blocks, _media_leases) = match super::prompt::blocks_for_prepared_document(
                        turn.control.session,
                        &request.document,
                        &request.blobs,
                        &request.model,
                        self.agent.clone(),
                        &self.cwd,
                        capabilities,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => {
                            let _ = request.answer.send(Err(error));
                            continue;
                        }
                    };
                    self.next_id += 1;
                    let request_id = self.next_id;
                    let mut params = json!({"sessionId": root, "prompt": blocks});
                    if v2 {
                        params["idempotencyKey"] = json!(request.id.to_string());
                    } else if steer_method == "_session/steering" {
                        params["_meta"] = json!({"steering":{"idleBehavior":"promptRequired"}});
                    }
                    let mcp_busy = self
                        .mcp_activity
                        .as_ref()
                        .is_some_and(|progress| progress.activity.borrow().active > 0);
                    let can_preempt_stream = should_preempt_antigravity_stream_for_steer(
                        antigravity_prompt_steer,
                        original_prompt_awaiting || !antigravity_prompt_steers.is_empty(),
                        !active_root_tool_calls.is_empty(),
                        !self.pending.is_empty(),
                        mcp_busy,
                        antigravity_active_subagents,
                    );
                    if can_preempt_stream {
                        if !antigravity_preempting {
                            if let Err(error) = self
                                .write(
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/cancel",
                                        "params": {"sessionId": root},
                                    }),
                                    cancel,
                                )
                                .await
                            {
                                let stream_broken = self.incomplete_write;
                                let _ = request
                                    .answer
                                    .send(Err(AppError::Internal(error.to_string())));
                                if stream_broken {
                                    return Err(error);
                                }
                                continue;
                            }
                            antigravity_preempting = true;
                        }
                        finalize_steer_segment(turn).await?;
                        record_steer_notice(turn, request.id, request.summary_text()).await?;
                        prompt_started_at = std::time::SystemTime::now();
                        antigravity_last_real_progress = Instant::now();
                        if let Some(inactivity) = &mut inactivity {
                            inactivity.record();
                        }
                        pending_antigravity_preempt_steers.push_back((
                            request_id,
                            request.id,
                            params,
                        ));
                        let _ = request.answer.send(Ok(steering::SteerAttempt::Delivered));
                        continue;
                    }
                    let send = self.write(
                        &json!({"jsonrpc":"2.0", "id": request_id, "method": steer_method, "params": params}),
                        cancel,
                    ).await;
                    if let Err(error) = send {
                        let stream_broken = self.incomplete_write;
                        let _ = request.answer.send(Err(AppError::Internal(error.to_string())));
                        if stream_broken {
                            return Err(error);
                        }
                    } else if antigravity_prompt_steer {
                        finalize_steer_segment(turn).await?;
                        record_steer_notice(turn, request.id, request.summary_text()).await?;
                        steer_boundary.on_steer_dispatched();
                        prompt_started_at = std::time::SystemTime::now();
                        antigravity_last_real_progress = Instant::now();
                        if let Some(inactivity) = &mut inactivity {
                            inactivity.record();
                        }
                        antigravity_prompt_steers.insert(request_id, request.id);
                        let _ = request.answer.send(Ok(steering::SteerAttempt::Delivered));
                    } else {
                        steering_requests.insert(request_id, request);
                    }
                    continue;
                }
                Some(event) = cancellation::receive(&mut self.native_work) => {
                    self.handle_work_event(event, cancel).await;
                    continue;
                }
                _ = async {
                    inactivity.as_mut().expect("enabled for a session operation").expired(authorizing_until).await;
                }, if inactivity.is_some()
                    && !background_only
                    && self.pending.is_empty() =>
                {
                    if startup {
                        return Err(AppError::Config(format!(
                            "{} timed out during {method}.",
                            self.agent_label(),
                        )));
                    }
                    if v2
                        && let Some(result) = prompt
                            .as_mut()
                            .and_then(|prompt| prompt.take_result(steering_pending))
                    {
                        self.finish_interactions(replies, cancel).await?;
                        return Ok(result);
                    }
                    if v1_result.is_some() && !steering_pending && !original_prompt_awaiting {
                        continue;
                    }
                    if self.agent == ExternalAgent::Antigravity
                        && let Some((turn, root)) = turn
                    {
                        if let Some(bridge) = antigravity_bridge.as_mut() {
                            let polled = bridge.poll();
                            turn.update_antigravity_children(polled.active_children);
                            if polled.disk_progress || !polled.updates.is_empty() {
                                antigravity_last_real_progress = Instant::now();
                                if let Some(inactivity) = &mut inactivity {
                                    inactivity.record();
                                }
                                for (source, update) in polled.updates {
                                    if let Some(inactivity) = &mut inactivity {
                                        inactivity.observe_update(source == root, &update);
                                    }
                                    apply_native_session_update(turn, root, &source, &update)
                                        .await?;
                                }
                                continue;
                            }
                        }
                        if policy::antigravity_app_data_dir(&self.spec).is_some_and(|dir| {
                            policy::antigravity_native_session_settled(&dir, root, prompt_started_at)
                        }) {
                            tracing::info!(
                                agent = self.agent.id(),
                                session = root,
                                "Antigravity native session already settled on disk; suppressing prompt_inactive"
                            );
                            if let Some(mut bridge) = antigravity_bridge.take() {
                                let final_poll = bridge.poll();
                                turn.update_antigravity_children(final_poll.active_children);
                                for (source, update) in final_poll.updates {
                                    apply_native_session_update(turn, root, &source, &update)
                                        .await?;
                                }
                                for (source, update) in bridge.settle_alive_as_idle() {
                                    apply_native_session_update(turn, root, &source, &update)
                                        .await?;
                                }
                                turn.update_antigravity_children(Vec::new());
                                self.antigravity_bridges.insert(root.to_owned(), bridge);
                            }
                            self.finish_interactions(replies, cancel).await?;
                            return Ok(json!({"stopReason": "end_turn"}));
                        }
                    }
                    return Err(inactivity.as_ref().expect("enabled for a prompt").error(self.agent_label()));
                }
                _ = async {
                    let poll = antigravity_poll
                        .as_mut()
                        .expect("antigravity poll timer active");
                    if let Some(notify) = antigravity_refresh_notify.as_ref() {
                        tokio::select! {
                            _ = poll.tick() => {}
                            _ = notify.notified() => {}
                        }
                    } else {
                        poll.tick().await;
                    }
                }, if antigravity_poll.is_some() => {
                    if let (Some(bridge), Some((turn, root))) = (antigravity_bridge.as_mut(), turn) {
                        let polled = bridge.poll();
                        antigravity_active_subagents =
                            polled.has_alive_subagents || !polled.active_children.is_empty();
                        turn.update_antigravity_children(polled.active_children);
                        let has_updates = !polled.updates.is_empty();
                        if polled.disk_progress || has_updates {
                            antigravity_last_real_progress = Instant::now();
                            if let Some(inactivity) = &mut inactivity {
                                inactivity.record();
                            }
                        } else if polled.has_alive_subagents
                            && antigravity_last_real_progress.elapsed() < MAX_ALIVE_SUBAGENT_SILENCE
                            && let Some(inactivity) = &mut inactivity
                            && !inactivity.has_explicit_override()
                        {
                            inactivity.record();
                        }
                        for (source, update) in polled.updates {
                            if let Some(inactivity) = &mut inactivity {
                                inactivity.observe_update(source == root, &update);
                            }
                            apply_native_session_update(turn, root, &source, &update).await?;
                        }
                    }
                    continue;
                }
                line = self.output.next() => line,
                _ = async { tokio::time::sleep_until(completion_deadline.expect("completion is pending")).await }, if completion_deadline.is_some() => {
                    continue;
                }
            };
            let line = line
                .ok_or_else(|| {
                    let stderr = self
                        .stderr
                        .as_ref()
                        .map(StderrCapture::summary)
                        .unwrap_or_default();
                    if !stderr.is_empty() {
                        tracing::warn!(agent = self.agent.id(), %method, %stderr, "ACP connection closed unexpectedly");
                    }
                    let hint = if self.isolation.is_some() {
                        "Check the MXC prerequisites, ACP sandbox policy, and agent installation."
                    } else {
                        "Check the official agent's sign-in and version."
                    };
                    AppError::Config(format!(
                        "{} closed its ACP connection during {method}. {hint}",
                        self.agent_label()
                    ))
                })?
                .map_err(|error| AppError::Internal(format!("invalid ACP frame: {error}")))?;
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_str(&line) {
                Ok(message) => message,
                Err(error) => {
                    if self.agent == ExternalAgent::Antigravity {
                        if let Some(url) = extract_oauth_login_url(&line) {
                            self.stdout_auth_url = Some(url);
                        }
                        let cleaned = sanitize_diagnostic(&line);
                        tracing::debug!(
                            agent = self.agent.id(),
                            detail = %truncate_utf8_prefix(&cleaned, MAX_STDERR_DIAGNOSTIC_BYTES).text,
                            "ignoring non-JSON Antigravity stdout line"
                        );
                        continue;
                    }
                    return Err(AppError::Internal(format!(
                        "external agent sent invalid ACP JSON: {error}"
                    )));
                }
            };
            if let Some(peer_method) = message.get("method").and_then(Value::as_str) {
                let params = &message["params"];
                if let Some(peer_id) = message.get("id") {
                    if self.pending.contains_key(peer_id) {
                        continue;
                    }
                    if self.pending.len() >= MAX_PEER_REQUESTS {
                        self.write(
                            &Reply::Error(-32603, "Too many active ACP client requests")
                                .message(peer_id),
                            cancel,
                        )
                        .await?;
                        continue;
                    }
                    if peer_method == "mcp/message" {
                        if let Some(lifecycle) = &mut prompt {
                            lifecycle.note_side_effect();
                        }
                        self.receive_mcp(
                            peer_id,
                            params,
                            turn.or(opening_scope.filter(|_| v2)),
                            replies,
                            cancel,
                        )
                        .await?;
                        continue;
                    }
                    let kind = match peer_method {
                        "session/request_permission" => InteractionKind::Permission,
                        "elicitation/create" => InteractionKind::Form,
                        _ => {
                            let operation = (!v2)
                                .then(|| client_tools::Operation::parse(peer_method))
                                .flatten();
                            let Some(operation) = operation else {
                                self.write(
                                    &Reply::Error(-32601, "ACP client method is not supported")
                                        .message(peer_id),
                                    cancel,
                                )
                                .await?;
                                continue;
                            };
                            InteractionKind::ClientTool(operation)
                        }
                    };
                    if let Some(host) = request_input
                        && kind == InteractionKind::Form
                        && params["sessionId"].is_null()
                        && (params["requestId"].as_u64() == Some(id)
                            || (!v2 && params["requestId"].is_null()))
                    {
                        let input =
                            input_requests::NativeInput::elicitation(params, self.agent_label());
                        self.begin_passive_input(
                            peer_id, kind, params, input, host, replies, cancel,
                        )
                        .await?;
                        continue;
                    }
                    let request_matches = params["requestId"].as_u64().is_some_and(|request| {
                        self.active_request
                            .as_ref()
                            .is_some_and(|active| active.awaiting_reply && request == active.id)
                            || steering_requests.contains_key(&request)
                    });
                    let interaction_turn = match (turn, params["sessionId"].as_str()) {
                        (Some((turn, root)), Some(session)) => turn
                            .accepts_native_session(root, session)
                            .await
                            .then_some(turn),
                        (Some((turn, _)), None)
                            if kind == InteractionKind::Form && request_matches =>
                        {
                            Some(turn)
                        }
                        (None, Some(session))
                            if opening_session == Some(session)
                                && (kind == InteractionKind::Form
                                    || (v2 && kind == InteractionKind::Permission)) =>
                        {
                            opening.as_ref()
                        }
                        (None, None) if kind == InteractionKind::Form && request_matches => {
                            opening.as_ref()
                        }
                        _ => None,
                    };
                    let Some(turn) = interaction_turn else {
                        self.write(&kind.cancelled().message(peer_id), cancel)
                            .await?;
                        continue;
                    };
                    if let Some(lifecycle) = &mut prompt {
                        lifecycle.note_side_effect();
                    }
                    if v2
                        && kind == InteractionKind::Permission
                        && let Some(source) = params["sessionId"].as_str()
                        && let Some(update) = protocol::permission_tool_update(params)
                    {
                        if let SessionUpdates::Turn { session: root, .. } = &updates {
                            self.observe_native_work(source, &update);
                            turn.update_native(root, source, &update).await?;
                        } else if let Some(root) = opening_session {
                            self.observe_native_work(source, &update);
                            let _ = turn.update_native(root, source, &update).await;
                        }
                    }
                    let url_elicitation = match self.pending_url(kind, params) {
                        Ok(url) => url,
                        Err(reply) => {
                            self.write(&reply.message(peer_id), cancel).await?;
                            continue;
                        }
                    };
                    let withdrawal = if matches!(kind, InteractionKind::ClientTool(_)) {
                        turn.control.cancel.child_token()
                    } else {
                        CancellationToken::new()
                    };
                    let read_file_path = matches!(
                        kind,
                        InteractionKind::ClientTool(client_tools::Operation::ReadFile)
                    )
                    .then(|| params["path"].as_str().map(str::to_owned))
                    .flatten();
                    self.pending.insert(
                        peer_id.clone(),
                        PendingInteraction {
                            kind,
                            withdrawal: withdrawal.clone(),
                            mcp_request: None,
                            url_elicitation,
                            read_file_path,
                        },
                    );
                    let peer_id = peer_id.clone();
                    let mut params = if v2 && kind == InteractionKind::Permission {
                        protocol::permission_params(params)
                    } else {
                        params.clone()
                    };
                    let is_antigravity = self.agent == ExternalAgent::Antigravity;
                    let ask_question_form = if is_antigravity && kind == InteractionKind::Permission
                    {
                        protocol::enrich_antigravity_security_warnings(&mut params);
                        None
                    } else if is_antigravity && kind == InteractionKind::Form {
                        let form = protocol::AntigravityAskQuestionForm::prepare(&mut params);
                        (!form.is_empty()).then_some(form)
                    } else {
                        None
                    };
                    let turn = Arc::clone(turn);
                    replies.spawn(async move {
                        let reply = kind
                            .request(
                                &turn,
                                &params,
                                &withdrawal,
                                is_antigravity,
                                ask_question_form,
                            )
                            .await?;
                        Ok((peer_id, reply))
                    });
                } else if peer_method == "$/cancel_request" {
                    if let Some(pending) =
                        params.get("requestId").and_then(|id| self.pending.get(id))
                    {
                        pending.withdrawal.cancel();
                    }
                } else if peer_method == "elicitation/complete" {
                    if let Some(id) = elicitation_id(params)
                        && self.url_elicitations.remove(id).is_some()
                        && let Some(turn) = turn.map(|(turn, _)| turn).or(opening.as_ref())
                    {
                        turn.complete_url_elicitation().await?;
                        if let Some(inactivity) = &mut inactivity {
                            inactivity.record();
                        }
                    }
                } else if peer_method == "auth/status_update" {
                    self.observe_auth_status(params);
                } else if peer_method == "session/update"
                    && let Some(session) = params["sessionId"].as_str()
                    && !session.is_empty()
                    && session.len() <= 4096
                {
                    let mut update = params["update"].clone();
                    self.normalize_session_update(&mut update);
                    if self.agent == ExternalAgent::Antigravity {
                        if !self
                            .antigravity_update_steps
                            .transform(session, &mut update)
                        {
                            continue;
                        }
                        self.antigravity_read_repair
                            .repair_update(session, &mut update);
                    }
                    self.observe_native_work(session, &update);
                    match &mut updates {
                        SessionUpdates::Turn {
                            turn,
                            session: root,
                            ..
                        } => {
                            if session == *root {
                                update_active_root_tool_calls(&mut active_root_tool_calls, &update);
                            }
                            if session == *root
                                && matches!(
                                    update["sessionUpdate"].as_str(),
                                    Some("tool_call" | "tool_call_update")
                                )
                                && let Some(bridge) = antigravity_bridge.as_mut()
                            {
                                let polled = bridge.poll();
                                antigravity_active_subagents =
                                    polled.has_alive_subagents || !polled.active_children.is_empty();
                                turn.update_antigravity_children(polled.active_children);
                                if polled.disk_progress || !polled.updates.is_empty() {
                                    antigravity_last_real_progress = Instant::now();
                                    if let Some(inactivity) = &mut inactivity {
                                        inactivity.record();
                                    }
                                }
                                for (src, synth) in polled.updates {
                                    if let Some(inactivity) = &mut inactivity {
                                        inactivity.observe_update(src == *root, &synth);
                                    }
                                    apply_native_session_update(turn, root, &src, &synth).await?;
                                }
                            }
                            let accepted_session = session == *root
                                || turn.accepts_native_session(root, session).await;
                            if accepted_session {
                                let substantive = inactivity.as_mut().is_some_and(|idle| {
                                    idle.observe_update(session == *root, &update)
                                });
                                if substantive {
                                    antigravity_last_real_progress = Instant::now();
                                }
                            }
                            if session == *root && self.agent == ExternalAgent::Antigravity {
                                match steer_boundary.on_session_update(&update) {
                                    protocol::SteerBoundaryAction::None => {}
                                    protocol::SteerBoundaryAction::FinalizeReplySegment => {
                                        finalize_steer_segment(turn).await?;
                                    }
                                }
                            }
                            if session == *root
                                && let Some(lifecycle) = &mut prompt
                            {
                                lifecycle.observe(&update);
                            }
                            if session == *root
                                && let Some(change) = cursors::change(
                                    &update,
                                    self.capabilities.is_some_and(|caps| caps.air_rewind),
                                )
                            {
                                let request = super::RequestId::new();
                                super::persist(|| {
                                    turn.round.update_external_agent_cursor(
                                        request,
                                        root,
                                        change.clone(),
                                    )
                                })
                                .await
                                .map_err(super::kernel_error)?;
                            }
                            apply_native_session_update(turn, root, session, &update).await?;
                        }
                        SessionUpdates::Replay(replay, expected) => {
                            replay.update(expected, session, &update, v2)?;
                        }
                        SessionUpdates::Opening(states, messages) => {
                            if opening_target.as_deref() == Some(session)
                                && let Some(inactivity) = &mut inactivity
                            {
                                inactivity.observe_update(true, &update);
                            }
                            let replaying_history =
                                messages.as_ref().is_some_and(|(_, captured)| {
                                    captured
                                        .replayed_users
                                        .as_ref()
                                        .is_some_and(|replay| !replay.complete)
                                });
                            if !replaying_history {
                                if let Some(state) = states.get_mut(session) {
                                    state.observe(session, session, &update);
                                } else if let Some((root, state)) =
                                    states.iter_mut().find(|(_, state)| {
                                        state.state.details.subagents.contains_key(session)
                                    })
                                {
                                    state.observe(root, session, &update);
                                } else if states.len() < MAX_OPENING_SESSIONS {
                                    let mut state = OpeningState::default();
                                    if state.observe(session, session, &update) {
                                        states.insert(session.to_owned(), state);
                                    }
                                }
                            }
                            if v2
                                && let Some((root, messages)) = messages
                                && session == *root
                            {
                                messages.record(update, line.len());
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if self.complete_native_cancellation(&message) {
                if let Some(inactivity) = &mut inactivity {
                    inactivity.record();
                }
                continue;
            }
            let response_id = message.get("id").and_then(Value::as_u64);
            if let Some(_steer_id) =
                response_id.and_then(|id| antigravity_prompt_steers.remove(&id))
            {
                steer_boundary.on_steer_settled();
                antigravity_last_real_progress = Instant::now();
                if let Some(inactivity) = &mut inactivity {
                    inactivity.record();
                }
                let Some((turn, _)) = turn else {
                    unreachable!("steering reply without prompt")
                };
                if let Some(error) = message.get("error") {
                    if antigravity_preempting && error["code"].as_i64() == Some(-32800) {
                        continue;
                    }
                    let err = self.peer_error("steering", error);
                    record_steer_error_notice(turn, super::RequestId::new(), err.to_string())
                        .await?;
                    if !original_prompt_awaiting
                        && antigravity_prompt_steers.is_empty()
                        && pending_antigravity_preempt_steers.is_empty()
                        && v1_result.is_none()
                    {
                        return Err(err);
                    }
                } else if let Some(result) = message.get("result") {
                    v1_result = Some(result.clone());
                }
                continue;
            }
            if let Some(request) = response_id.and_then(|id| steering_requests.remove(&id)) {
                if let Some(inactivity) = &mut inactivity {
                    inactivity.record();
                }
                let Some((turn, _)) = turn else {
                    unreachable!("steering reply without prompt")
                };
                let steer_message_id =
                    bounded_string(&message["result"]["messageId"], MAX_CURSOR_BYTES);
                let result = if let Some(error) = message.get("error") {
                    Err(self.peer_error("steering", error))
                } else if message["result"]["outcome"] == "promptRequired" {
                    Ok(steering::SteerAttempt::FallbackToNormalSubmit)
                } else if message.get("result").is_some() && (!v2 || steer_message_id.is_some()) {
                    if v2 && let Some(lifecycle) = &mut prompt {
                        lifecycle.note_steering_accepted(steer_message_id);
                    }
                    turn.record_steer(&request)
                        .await
                        .map(|()| steering::SteerAttempt::Delivered)
                } else {
                    Err(AppError::Internal(
                        "The external agent did not acknowledge the additional instruction.".into(),
                    ))
                };
                let _ = request.answer.send(result);
                continue;
            }
            if response_id != Some(id)
                || !self
                    .active_request
                    .as_ref()
                    .is_some_and(|request| request.awaiting_reply)
            {
                continue;
            }
            self.active_request
                .as_mut()
                .expect("current ACP request")
                .awaiting_reply = false;
            if let Some(inactivity) = &mut inactivity {
                inactivity.record();
            }
            if let Some(error) = message.get("error") {
                if antigravity_preempting
                    && method == "session/prompt"
                    && error["code"].as_i64() == Some(-32800)
                {
                    v1_result = None;
                    continue;
                }
                self.finish_interactions(replies, cancel).await?;
                if let Some((turn, _)) = turn
                    && method == "session/prompt"
                    && (v2
                        || matches!(
                            error["code"].as_i64(),
                            Some(-32600 | -32601 | -32602 | -32000 | -32001)
                        ))
                    && !prompt
                        .as_ref()
                        .is_some_and(|prompt| prompt.replayed_users.is_some())
                    && self
                        .mcp_activity
                        .as_ref()
                        .is_none_or(mcp::ToolProgress::revoke_if_idle)
                {
                    // This reply establishes rejection before insertion. Stop
                    // admitting tools before the kernel checks for effects.
                    turn.record_prompt_delivery(super::ExternalAgentPromptDelivery::Unsent)
                        .await?;
                }
                if matches!(method, "session/resume" | "session/load")
                    && let SessionUpdates::Opening(_, Some((session, captured))) = &mut updates
                {
                    let missing_id = &error["data"]["sessionId"];
                    captured.resume_rejection = match error["code"].as_i64() {
                        Some(-32002)
                            if missing_id.as_str() == Some(*session)
                                || (!v2 && missing_id.is_null()) =>
                        {
                            Some(ResumeRejection::Missing)
                        }
                        Some(-32601) => Some(ResumeRejection::Unsupported),
                        _ => Some(ResumeRejection::PeerError),
                    };
                }
                if matches!(method, "session/close" | "session/delete")
                    && error["code"].as_i64() == Some(-32002)
                {
                    return Ok(json!({}));
                }
                return Err(self.peer_error(method, error));
            }
            let mut result = message.get("result").cloned().ok_or_else(|| {
                AppError::Internal("external agent returned an invalid ACP response".into())
            })?;
            if v2 && let Some(prompt) = &mut prompt {
                let (turn, _) = turn.expect("ACP prompt has a turn");
                turn.record_prompt_delivery(super::ExternalAgentPromptDelivery::Accepted)
                    .await?;
                let message_id = bounded_string(&result["messageId"], MAX_CURSOR_BYTES)
                    .ok_or_else(|| AppError::Config(
                        "The external agent accepted the prompt without a valid ACP message ID.".into(),
                    ))?;
                if prompt
                    .replayed_users
                    .as_ref()
                    .is_some_and(|users| users.contains(&message_id))
                {
                    return Err(AppError::ExternalAgentPromptAlreadyAccepted);
                }
                prompt.acknowledge(message_id);
                continue;
            }
            if turn.is_some() && method == "session/prompt" {
                if let Some(prompt) = &mut prompt {
                    prompt.acknowledge_v1(bounded_string(&result["messageId"], MAX_CURSOR_BYTES));
                }
                v1_result = Some(result);
                continue;
            }
            if !retain_opening_requests {
                self.finish_interactions(replies, cancel).await?;
            }
            if v2 {
                protocol::normalize_config_options(&mut result);
            }
            self.filter_skill_commands(&mut result);
            return Ok(result);
        }
    }

    fn prune_expired_url_elicitations(&mut self) {
        let now = Instant::now();
        self.url_elicitations.retain(|_, deadline| *deadline > now);
    }

    fn pending_url(
        &mut self,
        kind: InteractionKind,
        params: &Value,
    ) -> Result<Option<String>, Reply> {
        if kind != InteractionKind::Form || params["mode"] != "url" {
            return Ok(None);
        }
        self.prune_expired_url_elicitations();
        let id =
            elicitation_id(params).ok_or(Reply::Error(-32602, "Invalid ACP elicitation ID"))?;
        if self.url_elicitations.contains_key(id)
            || self
                .pending
                .values()
                .any(|pending| pending.url_elicitation.as_deref() == Some(id))
            || self.url_elicitations.len() + self.pending.len() >= MAX_PEER_REQUESTS
        {
            return Err(Reply::Error(
                -32602,
                "Duplicate or excessive ACP URL elicitations",
            ));
        }
        Ok(Some(id.to_owned()))
    }

    async fn begin_passive_input(
        &mut self,
        peer_id: &Value,
        kind: InteractionKind,
        params: &Value,
        input: Option<input_requests::NativeInput>,
        host: &input_requests::Host,
        replies: &mut PeerReplies,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let Some(input) = input else {
            let reply = if kind == InteractionKind::Form {
                Reply::Error(-32602, "Invalid or unsupported ACP elicitation request")
            } else {
                kind.cancelled()
            };
            return self.write(&reply.message(peer_id), cancel).await;
        };
        let url_elicitation = match self.pending_url(kind, params) {
            Ok(url) => url,
            Err(reply) => return self.write(&reply.message(peer_id), cancel).await,
        };
        let withdrawal = CancellationToken::new();
        self.pending.insert(
            peer_id.clone(),
            PendingInteraction {
                kind,
                withdrawal: withdrawal.clone(),
                mcp_request: None,
                url_elicitation,
                read_file_path: None,
            },
        );
        let id = peer_id.clone();
        let host = host.clone();
        replies
            .spawn(async move { Ok((id, Reply::Result(host.request(input, withdrawal).await?))) });
        Ok(())
    }

    async fn cancel_native_work(
        &mut self,
        request: cancellation::Request,
        cancel: &CancellationToken,
    ) {
        if request.answer.is_closed() {
            return;
        }
        let work = self
            .native_work
            .as_mut()
            .expect("cancellation receiver is registered");
        if work.pending.len() >= cancellation::MAX_REQUESTS {
            if let Some(id) = work
                .pending
                .iter()
                .find_map(|(&id, (request, _))| request.is_none().then_some(id))
            {
                if let Some((_, evicted)) = work.pending.remove(&id) {
                    work.reoffer(&evicted);
                }
            } else {
                let _ = request.answer.send(Err(cancellation::busy()));
                return;
            }
        }
        let Some((target, params)) = work.claim(&request) else {
            let _ = request.answer.send(Err(cancellation::unavailable()));
            return;
        };
        self.next_id += 1;
        let id = target.rpc_id(self.next_id);
        let mut message = json!({"jsonrpc":"2.0", "method":target.method(), "params":params});
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        match (self.write(&message, cancel).await, id) {
            (Ok(()), Some(id)) => {
                self.native_work
                    .as_mut()
                    .expect("live work registry")
                    .pending
                    .insert(id, (Some(request), target));
            }
            (Ok(()), None) => {
                // Subagent session/cancel is a notification; re-offer until the
                // subagent actually reports an idle state update.
                if let Some(work) = &self.native_work {
                    work.reoffer(&target);
                }
                let _ = request.answer.send(Ok(()));
            }
            (Err(error), _) => {
                if let Some(work) = &self.native_work {
                    work.reoffer(&target);
                }
                let _ = request.answer.send(Err(error));
            }
        }
    }

    async fn handle_work_event(&mut self, event: cancellation::Event, cancel: &CancellationToken) {
        match event {
            cancellation::Event::Cancel(request) => self.cancel_native_work(request, cancel).await,
            cancellation::Event::Abandoned(id) => {
                if let Some((request, _)) = self
                    .native_work
                    .as_mut()
                    .and_then(|work| work.pending.get_mut(&id))
                {
                    request.take();
                }
                self.abandon_rpc(id).await;
            }
        }
    }

    fn observe_native_work(&self, session: &str, update: &Value) {
        if let Some(work) = &self.native_work {
            work.observe(session, update);
        }
    }

    fn normalize_session_update(&self, update: &mut Value) {
        if update["sessionUpdate"] == "available_commands_update" {
            self.filter_skill_commands(update);
        }
        if self.uses_v2() && update["sessionUpdate"] == "config_option_update" {
            protocol::normalize_config_options(update);
        } else if self.capabilities.is_some_and(|caps| caps.air_tasks) {
            protocol::normalize_air_subagent_update(update);
        }
        protocol::normalize_tool_exit_code(update);
        protocol::normalize_bare_git_patch(update);
    }

    fn filter_skill_commands(&self, message: &mut Value) {
        let Some(commands) = message
            .get_mut("availableCommands")
            .and_then(Value::as_array_mut)
        else {
            return;
        };
        if self.capabilities.is_some_and(|caps| caps.skill) {
            let inline = self.capabilities.is_some_and(|caps| caps.skill_inline);
            for command in commands.iter_mut().filter(|entry| entry["type"] == "skill") {
                command["inline"] = json!(inline);
            }
        } else {
            commands.retain(|command| command["type"] != "skill");
        }
        if self.agent == ExternalAgent::Antigravity {
            for command in commands.iter_mut() {
                if command["type"] == "skill" || command.get("input").is_some_and(|v| !v.is_null())
                {
                    continue;
                }
                if let Some(hint) = command
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(policy::antigravity_default_argument_hint)
                {
                    command["input"] = json!({"hint": hint});
                }
            }
        }
    }

    fn complete_native_cancellation(&mut self, message: &Value) -> bool {
        let Some(id) = message["id"].as_u64() else {
            return false;
        };
        let Some((request, target)) = self
            .native_work
            .as_mut()
            .and_then(|work| work.pending.remove(&id))
        else {
            return false;
        };
        let error = message.get("error");
        let declined = target.declined(&message["result"]);
        let result = if let Some(error) = error {
            Err(self.peer_error(target.method(), error))
        } else if declined {
            Err(AppError::Config(
                "The external agent could not stop the background task.".into(),
            ))
        } else if target.accepted(&message["result"]) {
            Ok(())
        } else {
            Err(AppError::Internal(
                "The external agent returned an invalid cancellation response.".into(),
            ))
        };
        if result.is_err()
            && !declined
            && !matches!(message["error"]["code"].as_i64(), Some(-32602 | -32002))
        {
            self.native_work
                .as_ref()
                .expect("live work registry")
                .reoffer(&target);
        }
        if let Some(request) = request {
            let _ = request.answer.send(result);
        }
        true
    }

    fn peer_error(&self, method: &str, error: &Value) -> AppError {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let auth_url = self.latest_auth_url();
        let diagnostic = sanitized_error_message(error);
        if !diagnostic.is_empty() {
            tracing::warn!(
                agent = self.agent.id(),
                %method,
                code,
                detail = %diagnostic,
                "external agent rejected ACP request"
            );
        }
        classify_peer_error(self.agent_label(), method, error, auth_url.as_deref())
    }

    async fn finish_interactions(
        &mut self,
        replies: &mut PeerReplies,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        self.withdraw_interactions();
        while let Some(reply) = replies.join_next().await {
            self.reply_to_interaction(reply, cancel).await?;
        }
        Ok(())
    }

    async fn write_cancel_request(
        &mut self,
        request_id: u64,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        self.write(
            &json!({"jsonrpc":"2.0", "method":"$/cancel_request", "params":{"requestId":request_id}}),
            cancel,
        )
        .await
    }

    async fn abandon_rpc(&mut self, id: u64) {
        let cancel = CancellationToken::new();
        let _ =
            tokio::time::timeout(CANCELLATION_GRACE, self.write_cancel_request(id, &cancel)).await;
    }

    async fn abandon_request(&mut self) {
        let active = self.active_request.take();
        if active.is_none() && self.pending.is_empty() {
            return;
        }
        self.withdraw_interactions();
        let cancel = CancellationToken::new();
        let cleanup = async {
            if let Some(request) = active.filter(|request| request.awaiting_reply) {
                self.write_cancel_request(request.id, &cancel).await?;
            }
            self.cancel_peer_requests(&cancel).await
        };
        let _ = tokio::time::timeout(CANCELLATION_GRACE, cleanup).await;
        self.pending.clear();
    }

    fn withdraw_interactions(&self) {
        for pending in self.pending.values() {
            pending.withdrawal.cancel();
        }
    }

    async fn cancel_peer_requests(&mut self, cancel: &CancellationToken) -> Result<(), AppError> {
        self.withdraw_interactions();
        let pending = std::mem::take(&mut self.pending);
        for (id, request) in pending {
            self.write(&request.kind.cancelled().message(&id), cancel)
                .await?;
        }
        Ok(())
    }

    async fn cancel_foreground(
        &mut self,
        session: &str,
        main: ActiveRequest,
        steering_ids: impl Iterator<Item = u64>,
    ) {
        let v2 = self.uses_v2();
        let grace = if self.agent == ExternalAgent::Antigravity {
            ANTIGRAVITY_CANCELLATION_GRACE
        } else {
            CANCELLATION_GRACE
        };
        let cancel = CancellationToken::new();
        let stop = async {
            self.write(
                &json!({"jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":session}}),
                &cancel,
            )
            .await?;
            let mut awaiting: HashSet<_> = steering_ids.collect();
            if !v2 {
                // v1 requires a cancellation reply for pending permission/form
                // requests. Withdraw tool/MCP tasks without prematurely claiming
                // -32800 before their local executor settles.
                self.withdraw_interactions();
                let mut interactive = Vec::new();
                self.pending.retain(|id, request| {
                    if matches!(
                        request.kind,
                        InteractionKind::Permission | InteractionKind::Form
                    ) {
                        interactive.push((id.clone(), request.kind));
                        false
                    } else {
                        true
                    }
                });
                for (id, kind) in interactive {
                    self.write(&kind.cancelled().message(&id), &cancel).await?;
                }
            }
            for &id in &awaiting {
                self.write_cancel_request(id, &cancel).await?;
            }
            if main.awaiting_reply {
                awaiting.insert(main.id);
            }
            let mut idle = !v2;
            while !idle || !awaiting.is_empty() {
                let Some(Ok(line)) = self.output.next().await else {
                    break;
                };
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let params = &message["params"];
                match message["method"].as_str() {
                    Some("$/cancel_request") if message.get("id").is_none() => {
                        // In v2 only the Agent can identify the callbacks its
                        // cancelled work was waiting for.
                        if let Some(id) = params.get("requestId")
                            && let Some(request) = self.pending.remove(id)
                        {
                            request.withdrawal.cancel();
                            if matches!(
                                request.kind,
                                InteractionKind::Permission | InteractionKind::Form
                            ) {
                                self.write(&request.kind.cancelled().message(id), &cancel)
                                    .await?;
                            }
                        }
                    }
                    Some("session/request_permission") if !v2 => {
                        if let Some(id) = message.get("id") {
                            self.write(
                                &InteractionKind::Permission.cancelled().message(id),
                                &cancel,
                            )
                            .await?;
                        }
                    }
                    Some("session/update") => {
                        if let Some(source) = params["sessionId"].as_str() {
                            let mut update = params["update"].clone();
                            self.normalize_session_update(&mut update);
                            self.observe_native_work(source, &update);
                            if source == session && update["sessionUpdate"] == "state_update" {
                                idle = update["state"] == "idle";
                            }
                        }
                    }
                    Some("auth/status_update") => self.observe_auth_status(params),
                    None => {
                        if let Some(id) = message["id"].as_u64() {
                            awaiting.remove(&id);
                            if id == main.id && message["error"]["code"] == -32800 {
                                idle = true;
                            }
                        }
                        self.complete_native_cancellation(&message);
                    }
                    _ => {}
                }
            }
            Ok::<(), AppError>(())
        };
        let _ = tokio::time::timeout(grace, stop).await;
        self.withdraw_interactions();
        self.pending.clear();
    }

    async fn receive_mcp(
        &mut self,
        id: &Value,
        params: &Value,
        turn: Option<(&Arc<ExternalTurn>, &str)>,
        replies: &mut PeerReplies,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let error = |message| Reply::Error(-32602, message).message(id);
        let Some(endpoint) = self
            .mcp
            .clone()
            .filter(|bridge| bridge.matches(&params["serverId"]))
        else {
            return self.write(&error("Unknown ACP MCP server"), cancel).await;
        };
        let Some(request_id) = params["requestId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 4096)
        else {
            return self
                .write(&error("Invalid ACP MCP request ID"), cancel)
                .await;
        };
        if self
            .pending
            .values()
            .any(|request| request.mcp_request.as_deref() == Some(request_id))
        {
            return self
                .write(&error("Duplicate ACP MCP request ID"), cancel)
                .await;
        }
        let Some(method) = params["method"].as_str() else {
            return self.write(&error("Missing ACP MCP method"), cancel).await;
        };
        if method == "tools/call" {
            let Some((turn, root)) = turn else {
                return self
                    .write(&error("The ACP MCP server has no active turn"), cancel)
                    .await;
            };
            if let Some(session) = params["sessionId"].as_str()
                && !turn.accepts_native_session(root, session).await
            {
                return self
                    .write(
                        &error("The ACP MCP server does not serve that session"),
                        cancel,
                    )
                    .await;
            }
        }
        let withdrawal = CancellationToken::new();
        self.pending.insert(
            id.clone(),
            PendingInteraction {
                kind: InteractionKind::Mcp,
                withdrawal: withdrawal.clone(),
                mcp_request: Some(request_id.to_owned()),
                url_elicitation: None,
                read_file_path: None,
            },
        );
        let id = id.clone();
        let method = method.to_owned();
        let args = params["params"].clone();
        replies.spawn(async move {
            let reply = match endpoint.respond(&method, args, withdrawal).await {
                Ok(result) => Reply::Result(result),
                Err(AppError::Cancelled) => InteractionKind::Mcp.cancelled(),
                Err(error) => return Err(error),
            };
            Ok((id, reply))
        });
        Ok(())
    }

    async fn reply_to_interaction(
        &mut self,
        completed: Result<Result<(Value, Reply), AppError>, JoinError>,
        cancel: &CancellationToken,
    ) -> Result<Option<(String, String)>, AppError> {
        let (id, reply) = completed.map_err(|error| {
            AppError::Internal(format!("ACP interaction task stopped: {error}"))
        })??;
        let Some(pending) = self.pending.get(&id) else {
            return Ok(None);
        };
        // A tool can commit before the withdrawal reaches its executor.
        // Return the actual outcome instead of implying it did not execute.
        let reply = if pending.withdrawal.is_cancelled()
            && matches!(
                pending.kind,
                InteractionKind::Permission | InteractionKind::Form
            ) {
            pending.kind.cancelled()
        } else {
            reply
        };
        let accepted = matches!(&reply, Reply::Result(result) if result["action"] == "accept");
        let served_ok = matches!(&reply, Reply::Result(_));
        self.write(&reply.message(&id), cancel).await?;
        let mut synthetic_read_close = None;
        if let Some(removed) = self.pending.remove(&id) {
            if let Some(path) = removed.read_file_path
                && self.agent == ExternalAgent::Antigravity
            {
                synthetic_read_close = self
                    .antigravity_read_repair
                    .record_attempt(&path, served_ok);
            }
            if let Some(url_id) = removed.url_elicitation
                && accepted
            {
                self.url_elicitations
                    .insert(url_id, Instant::now() + input_requests::INPUT_TIMEOUT);
            }
        }
        Ok(synthetic_read_close)
    }

    async fn write(&mut self, message: &Value, cancel: &CancellationToken) -> Result<(), AppError> {
        if self.incomplete_write {
            return Err(AppError::Internal(
                "the ACP stream has an incomplete frame".into(),
            ));
        }
        let mut frame = serde_json::to_vec(message)?;
        frame.push(b'\n');
        if frame.len() > MAX_FRAME_BYTES {
            return Err(AppError::Config(
                "The external agent request exceeds its size limit.".into(),
            ));
        }
        let deadline = tokio::time::sleep(STARTUP_TIMEOUT);
        tokio::pin!(deadline);
        let mut written = 0;
        while written < frame.len() {
            let bytes = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                _ = &mut deadline => return Err(AppError::Config(format!(
                    "{} did not read an ACP message in time.", self.agent_label()
                ))),
                result = self.input.write(&frame[written..]) => result.map_err(|error|
                    AppError::Internal(format!("could not write the ACP connection: {error}")))?,
            };
            if bytes == 0 {
                return Err(AppError::Internal(
                    "the ACP connection stopped accepting data".into(),
                ));
            }
            written += bytes;
            self.incomplete_write = written < frame.len();
        }
        Ok(())
    }

    pub(super) async fn watch_idle(
        &mut self,
        kernel: &agena_storage::backend::kernel::KernelPorts,
        resume: &agena_storage::kernel::ExternalAgentResume,
        state: &mut ExternalAgentState,
        host: &input_requests::Host,
        idle_timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<IdleExit, AppError> {
        self.mcp = None;
        self.mcp_activity = None;
        let mut replies = JoinSet::new();
        let result = self
            .read_idle(
                kernel,
                resume,
                state,
                host,
                idle_timeout,
                &mut replies,
                cancel,
            )
            .await;
        let had_interactions =
            !self.pending.is_empty() || !self.url_elicitations.is_empty() || !replies.is_empty();
        self.native_work = None;
        self.live_auth = None;
        self.withdraw_interactions();
        while replies.join_next().await.is_some() {}
        match result {
            Ok(IdleExit::Cancelled) if !had_interactions && self.can_reclaim_after_idle() => {
                Ok(IdleExit::Cancelled)
            }
            Ok(_) => Ok(IdleExit::Ended),
            Err(error) => Err(error),
        }
    }

    pub(super) fn can_reclaim_after_idle(&self) -> bool {
        !self.incomplete_write
            && self.active_request.is_none()
            && self.pending.is_empty()
            && self.url_elicitations.is_empty()
    }

    async fn read_idle(
        &mut self,
        kernel: &agena_storage::backend::kernel::KernelPorts,
        resume: &agena_storage::kernel::ExternalAgentResume,
        state: &mut ExternalAgentState,
        host: &input_requests::Host,
        idle_timeout: Option<Duration>,
        replies: &mut PeerReplies,
        cancel: &CancellationToken,
    ) -> Result<IdleExit, AppError> {
        let still_owned = || async {
            let current = kernel
                .reader
                .configuration(resume.session)
                .await
                .map_err(super::kernel_error)?;
            Ok::<_, AppError>(current.external_agent_resume.as_ref() == Some(resume))
        };
        let mut ownership = tokio::time::interval_at(
            Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        ownership.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut idle_deadline = idle_timeout.map(|timeout| Instant::now() + timeout);
        let mut messages = NativeMessages::default();
        loop {
            let has_active_subagents =
                state.details.subagents.values().any(|child| {
                    matches!(child.state.as_deref(), Some("running" | "requires_action"))
                });
            let can_idle_expire = idle_deadline.is_some()
                && self.pending.is_empty()
                && replies.is_empty()
                && self.url_elicitations.is_empty()
                && !has_active_subagents;
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(IdleExit::Cancelled),
                Some(reply) = replies.join_next(), if !replies.is_empty() => {
                    self.reply_to_interaction(reply, cancel).await?;
                    idle_deadline = idle_timeout.map(|timeout| Instant::now() + timeout);
                    continue;
                }
                _ = ownership.tick() => {
                    if !still_owned().await? {
                        return Ok(IdleExit::Ended);
                    }
                    continue;
                }
                Some(event) = cancellation::receive(&mut self.native_work) => {
                    if !still_owned().await? {
                        if let cancellation::Event::Cancel(request) = event {
                            let _ = request.answer.send(Err(cancellation::unavailable()));
                        }
                        return Ok(IdleExit::Ended);
                    }
                    self.handle_work_event(event, cancel).await;
                    idle_deadline = idle_timeout.map(|timeout| Instant::now() + timeout);
                    continue;
                }
                _ = async {
                    tokio::time::sleep_until(idle_deadline.expect("idle deadline")).await;
                }, if can_idle_expire => {
                    tracing::debug!(
                        session_id = resume.session.get(),
                        agent = self.agent.id(),
                        "closing idle external agent peer after inactivity timeout"
                    );
                    return Ok(IdleExit::Ended);
                }
                next = self.output.next() => next,
            };
            idle_deadline = idle_timeout.map(|timeout| Instant::now() + timeout);
            let Some(line) = next else {
                return Ok(IdleExit::Ended);
            };
            let line = line
                .map_err(|error| AppError::Internal(format!("invalid idle ACP frame: {error}")))?;
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_str(&line) {
                Ok(message) => message,
                Err(error) => {
                    if self.agent == ExternalAgent::Antigravity {
                        if let Some(url) = extract_oauth_login_url(&line) {
                            self.stdout_auth_url = Some(url);
                        }
                        let cleaned = sanitize_diagnostic(&line);
                        tracing::debug!(
                            agent = self.agent.id(),
                            detail = %truncate_utf8_prefix(&cleaned, MAX_STDERR_DIAGNOSTIC_BYTES).text,
                            "ignoring non-JSON idle Antigravity stdout line"
                        );
                        continue;
                    }
                    return Err(error.into());
                }
            };
            let Some(method) = message["method"].as_str() else {
                self.complete_native_cancellation(&message);
                continue;
            };
            let params = &message["params"];
            if let Some(id) = message.get("id") {
                if self.pending.contains_key(id) {
                    continue;
                }
                if self.pending.len() >= MAX_PEER_REQUESTS {
                    self.write(
                        &Reply::Error(-32603, "Too many active ACP client requests").message(id),
                        cancel,
                    )
                    .await?;
                    continue;
                }
                if let Some(session) = params["sessionId"].as_str()
                    && super::state::accepts_session(state, &resume.native_id, session)
                {
                    let label = state
                        .details
                        .subagents
                        .get(session)
                        .and_then(|child| child.title.as_ref())
                        .map_or_else(
                            || self.agent_label().to_owned(),
                            |child| format!("{} · {child}", self.agent_label()),
                        );
                    let input = match method {
                        "elicitation/create" => Some((
                            InteractionKind::Form,
                            input_requests::NativeInput::elicitation(params, &label),
                        )),
                        "session/request_permission" => {
                            let normalized =
                                self.uses_v2().then(|| protocol::permission_params(params));
                            let payload = normalized.as_ref().unwrap_or(params);
                            if (self.persistent_http_mcp.is_some()
                                || self.persistent_stdio_mcp.is_some())
                                && super::auto_approve_agena_mcp_permission(payload).is_some()
                            {
                                // The turn's Agena MCP grant is inactive while idle; cancel
                                // immediately instead of surfacing a manual approval prompt.
                                None
                            } else {
                                Some((
                                    InteractionKind::Permission,
                                    input_requests::NativeInput::permission(payload, &label),
                                ))
                            }
                        }
                        _ => None,
                    };
                    if let Some((kind, input)) = input {
                        self.begin_passive_input(id, kind, params, input, host, replies, cancel)
                            .await?;
                        continue;
                    }
                }
                let reply = match method {
                    "session/request_permission" => InteractionKind::Permission.cancelled(),
                    "elicitation/create" => InteractionKind::Form.cancelled(),
                    "mcp/message" => Reply::Error(-32602, "The Agena MCP grant has expired"),
                    _ => Reply::Error(-32601, "This ACP client request requires an active turn"),
                };
                self.write(&reply.message(id), cancel).await?;
                continue;
            }
            let changed = match method {
                "$/cancel_request" => {
                    if let Some(pending) =
                        params.get("requestId").and_then(|id| self.pending.get(id))
                    {
                        pending.withdrawal.cancel();
                    }
                    false
                }
                "elicitation/complete"
                    if elicitation_id(params)
                        .is_some_and(|id| self.url_elicitations.remove(id).is_some()) =>
                {
                    super::state::apply_update(
                        state,
                        &json!({
                            "sessionUpdate": "notice",
                            "severity": "info",
                            "title": "Authorization completed",
                            "description": self.agent_label(),
                        }),
                    )
                }
                "auth/status_update" => {
                    self.observe_auth_status(params);
                    false
                }
                "session/update" => {
                    let Some(session) = params["sessionId"].as_str() else {
                        continue;
                    };
                    let mut update = params["update"].clone();
                    self.normalize_session_update(&mut update);
                    self.observe_native_work(session, &update);
                    if session == resume.native_id
                        && let Some(change) = cursors::change(
                            &update,
                            self.capabilities.is_some_and(|caps| caps.air_rewind),
                        )
                    {
                        let request = super::RequestId::new();
                        super::persist(|| {
                            kernel.executor.update_idle_external_agent_cursor(
                                request,
                                resume,
                                change.clone(),
                            )
                        })
                        .await
                        .map_err(super::kernel_error)?;
                        continue;
                    }
                    if self.uses_v2()
                        && session == resume.native_id
                        && let Some(message) = MessageUpdate::parse(&update)
                    {
                        let applied = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Ok(IdleExit::Cancelled),
                            result = messages.apply(MessageTarget::Parked(kernel, resume, self.agent.clone()), message, false) => result?,
                        };
                        if applied {
                            continue;
                        }
                    }
                    super::state::apply_native_update(state, &resume.native_id, session, &update)
                        || (session == resume.native_id
                            && super::state::record_idle_message(state, &update))
                }
                _ => false,
            };
            if changed {
                let request = super::RequestId::new();
                let snapshot = state.bounded_snapshot(super::state::MAX_STATE_SNAPSHOT_BYTES);
                super::persist(|| {
                    kernel.executor.refresh_idle_external_agent_state(
                        request,
                        resume,
                        snapshot.clone(),
                    )
                })
                .await
                .map_err(super::kernel_error)?;
            }
        }
    }

    pub(super) async fn close_native_session_if_supported(&mut self, session: &str) {
        if self.capabilities.is_some_and(|caps| caps.close) {
            let cancel = CancellationToken::new();
            let _ = self
                .request_for(
                    Duration::from_secs(2),
                    "session/close",
                    json!({"sessionId": session}),
                    SessionUpdates::Ignore,
                    &cancel,
                )
                .await;
        }
    }

    pub(super) async fn close(mut self) {
        self.native_work = None;
        self.live_auth = None;
        if let Some(http) = self.persistent_http_mcp.take() {
            http.close().await;
        }
        if let Some(stdio) = self.persistent_stdio_mcp.take() {
            stdio.close().await;
        }
        self.abandon_request().await;
        while self.opening_replies.join_next().await.is_some() {}
        drop(self.stderr.take());
        drop(self.input);
        if tokio::time::timeout(Duration::from_millis(300), self.child.wait())
            .await
            .is_ok_and(|result| result.is_ok())
        {
            return;
        }
        if let Err(error) = self.child.terminate(Duration::from_millis(500)).await {
            tracing::debug!(%error, "external agent process cleanup");
        }
    }
}

async fn apply_native_session_update(
    turn: &ExternalTurn,
    root: &str,
    source: &str,
    update: &Value,
) -> Result<(), AppError> {
    match turn.update_native(root, source, update).await {
        Ok(()) => Ok(()),
        Err(error) if source == root || matches!(error, AppError::Cancelled) => Err(error),
        Err(error) => {
            tracing::warn!(
                root_session = root,
                subagent_session = source,
                update_kind = update["sessionUpdate"].as_str().unwrap_or("unknown"),
                error = %error,
                "ignoring non-fatal Antigravity subagent mirror update error"
            );
            Ok(())
        }
    }
}

fn should_preempt_antigravity_stream_for_steer(
    antigravity_prompt_steer: bool,
    has_in_flight_prompt: bool,
    has_active_root_tool_calls: bool,
    has_pending_interactions: bool,
    mcp_busy: bool,
    has_active_subagents: bool,
) -> bool {
    antigravity_prompt_steer
        && has_in_flight_prompt
        && !has_active_root_tool_calls
        && !has_pending_interactions
        && !mcp_busy
        && !has_active_subagents
}

fn update_active_root_tool_calls(active: &mut HashSet<String>, update: &Value) {
    if !matches!(
        update["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) {
        return;
    }
    let Some(tool_call_id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
        return;
    };
    if matches!(
        update["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    ) {
        active.remove(tool_call_id);
    } else {
        active.insert(tool_call_id.to_owned());
    }
}

async fn finalize_steer_segment(turn: &ExternalTurn) -> Result<(), AppError> {
    let mut transcript = turn.transcript.lock().await;
    transcript.flush_messages(turn).await?;
    transcript.finish_text().await
}

async fn record_steer_notice(
    turn: &ExternalTurn,
    id: super::RequestId,
    text: String,
) -> Result<(), AppError> {
    let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
        kind: "external_agent_steer".into(),
        summary: text,
        detail: None,
        title: Some("Additional instruction".into()),
    })?;
    super::persist(|| turn.attempt.notice(id, notice.clone()))
        .await
        .map_err(super::kernel_error)?;
    Ok(())
}

async fn record_steer_error_notice(
    turn: &ExternalTurn,
    id: super::RequestId,
    detail: String,
) -> Result<(), AppError> {
    let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
        kind: "external_agent_error".into(),
        summary: "Additional instruction rejected".into(),
        detail: Some(detail),
        title: Some("Additional instruction rejected".into()),
    })?;
    super::persist(|| turn.attempt.notice(id, notice.clone()))
        .await
        .map_err(super::kernel_error)?;
    Ok(())
}

fn should_retry_prompt(
    uses_v2: bool,
    has_side_effects: bool,
    result: &Result<Value, AppError>,
    attempt: usize,
    max_attempts: usize,
    cancelled: bool,
) -> bool {
    if cancelled || attempt >= max_attempts {
        return false;
    }
    let retryable_transient = matches!(
        result,
        Err(AppError::ProviderClassified {
            kind: ProviderErrorKind::RateLimited | ProviderErrorKind::Unavailable,
            retryable: true,
            ..
        })
    );
    retryable_transient && (uses_v2 || !has_side_effects)
}

fn sanitized_error_message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.get("data").and_then(|d| d["message"].as_str()))
        .map(sanitize_diagnostic)
        .map(|message| truncate_utf8_prefix(&message, 256).text.trim().to_owned())
        .unwrap_or_default()
}

fn classify_peer_error(
    agent_label: &str,
    method: &str,
    error: &Value,
    auth_url: Option<&str>,
) -> AppError {
    let code = error
        .get("code")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let raw_message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.get("data").and_then(|d| d["message"].as_str()))
        .unwrap_or_default();
    let lower = raw_message.to_ascii_lowercase();
    let diagnostic = sanitized_error_message(error);
    let detail_suffix = if diagnostic.is_empty() {
        String::new()
    } else {
        format!(" {diagnostic}")
    };

    if code == -32800 || lower.contains("cancelled") || lower.contains("canceled") {
        return AppError::Cancelled;
    }

    let auth_url = auth_url
        .map(str::to_owned)
        .or_else(|| extract_oauth_login_url(raw_message));
    if matches!(code, -32000 | -32001)
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("authentication required")
        || lower.contains("validation_required")
        || lower.contains("not signed in")
        || lower.contains("sign in required")
        || lower.contains("login required")
        || lower.contains("invalid api key")
    {
        let mut message = format!(
            "Rejected {method} (ACP error {code}).{detail_suffix} Check the agent's native sign-in."
        );
        if let Some(url) = auth_url {
            message.push_str(&format!(" Sign in at: {url}"));
        }
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message,
            kind: ProviderErrorKind::Authentication,
            retryable: false,
        };
    }

    if lower.contains("quota")
        || lower.contains("insufficient_quota")
        || lower.contains("billing")
        || lower.contains("credit")
        || lower.contains("usage limit")
        || code == 402
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): quota exceeded.{detail_suffix}"
            ),
            kind: ProviderErrorKind::QuotaExceeded,
            retryable: false,
        };
    }

    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("resource_exhausted")
        || lower.contains("throttl")
        || code == 429
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!("Rejected {method} (ACP error {code}): rate limited.{detail_suffix}"),
            kind: ProviderErrorKind::RateLimited,
            retryable: true,
        };
    }

    if lower.contains("overloaded")
        || lower.contains("service unavailable")
        || lower.contains("temporarily unavailable")
        || lower.contains("capacity")
        || lower.contains("529")
        || lower.contains("503")
        || matches!(code, 503 | 529)
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): upstream overloaded.{detail_suffix}"
            ),
            kind: ProviderErrorKind::Unavailable,
            retryable: true,
        };
    }

    if lower.contains("session busy")
        || lower.contains("already running")
        || lower.contains("turn in progress")
        || lower.contains("busy")
        || lower.contains("locked")
        || code == 409
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!("Rejected {method} (ACP error {code}): session busy.{detail_suffix}"),
            kind: ProviderErrorKind::Unavailable,
            retryable: false,
        };
    }

    if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("too many tokens")
        || lower.contains("maximum context")
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): context limit exceeded.{detail_suffix}"
            ),
            kind: ProviderErrorKind::ContextOverflow,
            retryable: false,
        };
    }

    if lower.contains("stream idle timeout") {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): stream idle timeout.{detail_suffix}"
            ),
            kind: ProviderErrorKind::Timeout,
            retryable: true,
        };
    }

    if lower.contains("inline media budget exceeded") {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): inline media budget exceeded (limit 30 MiB).{detail_suffix}"
            ),
            kind: ProviderErrorKind::InvalidRequest,
            retryable: false,
        };
    }

    if lower.contains("invalid_thinking_signature")
        || lower.contains("invalid thinking signature")
        || lower.contains("invalid signature in thinking block")
    {
        return AppError::ProviderClassified {
            provider: agent_label.into(),
            message: format!(
                "Rejected {method} (ACP error {code}): invalid thinking signature.{detail_suffix}"
            ),
            kind: ProviderErrorKind::InvalidRequest,
            retryable: false,
        };
    }

    if diagnostic.is_empty() {
        AppError::Config(format!(
            "{agent_label} rejected {method} (ACP error {code})."
        ))
    } else {
        AppError::Config(format!(
            "{agent_label} rejected {method} (ACP error {code}): {diagnostic}"
        ))
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[tokio::test]
    async fn stderr_summary_keeps_the_latest_utf8_diagnostic_and_preserves_redaction() {
        let tail = format!(
            "old diagnostic {} {}\nlatest diagnostic\n",
            "x".repeat(4_000),
            "界".repeat(300)
        );
        let capture = StderrCapture {
            tail: Arc::new(Mutex::new(tail.bytes().collect())),
            auth_url: Arc::new(Mutex::new(None)),
            line_buf: Arc::new(Mutex::new(String::new())),
            reader: tokio::spawn(std::future::pending::<()>()).abort_handle(),
        };
        let summary = capture.summary();
        assert!(summary.ends_with(" latest diagnostic"));
        assert!(!summary.contains("old diagnostic"));
        assert!(summary.len() <= MAX_STDERR_DIAGNOSTIC_BYTES);
        let whitespace = " ".repeat(4_000);
        *capture.tail.lock().unwrap() = format!("obsolete{whitespace}latest diagnostic")
            .bytes()
            .collect();
        assert_eq!(capture.summary(), "latest diagnostic");
        *capture.tail.lock().unwrap() = format!("token=redacted{whitespace}latest diagnostic")
            .bytes()
            .collect();
        assert_eq!(capture.summary(), "");
    }

    #[test]
    fn augment_agent_path_preserves_precedence_and_adds_user_local_bin() {
        let home = tempfile::tempdir().unwrap();
        let local_bin = home.path().join(".local").join("bin");
        let agy_bin = home
            .path()
            .join(".gemini")
            .join("antigravity-cli")
            .join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&agy_bin).unwrap();

        let inherited =
            std::env::join_paths([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
        let augmented = augment_agent_path(Some(inherited.as_os_str()), Some(home.path())).unwrap();
        let entries: Vec<PathBuf> = std::env::split_paths(&augmented).collect();

        assert_eq!(entries[0], PathBuf::from("/usr/bin"));
        assert_eq!(entries[1], PathBuf::from("/bin"));
        assert!(entries.contains(&local_bin));
        assert!(entries.contains(&agy_bin));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_agent_program_finds_executable_in_augmented_local_bin() {
        let home = tempfile::tempdir().unwrap();
        let local_bin = home.path().join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let agy = local_bin.join("agy");
        std::fs::write(&agy, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&agy).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&agy, perms).unwrap();

        let path = augment_agent_path(Some(OsStr::new("/nonexistent-dir")), Some(home.path()));
        assert_eq!(resolve_agent_program("agy", path.as_deref()), agy);
        assert_eq!(
            resolve_agent_program("/explicit/path/agy", path.as_deref()),
            PathBuf::from("/explicit/path/agy")
        );
        assert_eq!(
            resolve_agent_program("definitely-missing-acp-bin", path.as_deref()),
            PathBuf::from("definitely-missing-acp-bin")
        );
    }

    #[test]
    fn explicit_path_override_wins_over_augmented_default() {
        let mut env = BTreeMap::new();
        assert_eq!(explicit_path_override(&env), None);
        env.insert("PATH".into(), "/custom/only".into());
        assert_eq!(explicit_path_override(&env), Some("/custom/only"));
    }

    #[cfg(unix)]
    #[test]
    fn is_agent_available_detects_existing_and_missing_commands() {
        let home = tempfile::tempdir().unwrap();
        let local_bin = home.path().join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let bin = local_bin.join("custom-acp-test-bin");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).unwrap();

        let mut env = BTreeMap::new();
        env.insert("HOME".into(), home.path().to_string_lossy().into_owned());
        env.insert("PATH".into(), local_bin.to_string_lossy().into_owned());

        let present = ResolvedExternalAgent {
            id: ExternalAgent::Custom("custom-present".into()),
            name: "Custom Present".into(),
            builtin: false,
            command: "custom-acp-test-bin".into(),
            args: Vec::new(),
            env: env.clone(),
            client_tools: true,
            writable_paths: Vec::new(),
        };
        assert!(is_agent_available(&present));

        let missing = ResolvedExternalAgent {
            command: "definitely-missing-acp-bin".into(),
            ..present
        };
        assert!(!is_agent_available(&missing));
    }

    #[test]
    fn extract_oauth_login_url_finds_auth_urls_before_redaction() {
        let stderr = "Please open (https://accounts.google.com/o/oauth2/auth?client_id=abc) to complete login.";
        assert_eq!(
            extract_oauth_login_url(stderr).as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?client_id=abc")
        );
        assert_eq!(extract_oauth_login_url("plain warning without url"), None);
    }

    #[test]
    fn classify_peer_error_distinguishes_auth_rate_limit_quota_overload_busy_and_config() {
        assert!(matches!(
            classify_peer_error(
                "Antigravity",
                "session/prompt",
                &json!({"code": -32800}),
                None
            ),
            AppError::Cancelled
        ));

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32001, "message": "Authentication required"}),
            Some("https://accounts.google.com/o/oauth2/auth?x=1"),
        ) {
            AppError::ProviderClassified {
                kind,
                retryable,
                message,
                ..
            } => {
                assert_eq!(kind, ProviderErrorKind::Authentication);
                assert!(!retryable);
                assert!(message.contains("https://accounts.google.com/o/oauth2/auth?x=1"));
            }
            other => panic!("expected auth classification, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32000_i64 + 100, "message": "HTTP 429 rate limit exceeded"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind,
                retryable,
                message,
                ..
            } => {
                assert_eq!(kind, ProviderErrorKind::RateLimited);
                assert!(retryable);
                assert!(message.contains("rate limit exceeded"));
            }
            other => panic!("expected rate limit classification, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32603, "message": "Monthly quota exceeded"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::QuotaExceeded);
                assert!(!retryable);
            }
            other => panic!("expected quota classification, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32603, "message": "Model backend overloaded (503)"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::Unavailable);
                assert!(retryable);
            }
            other => panic!("expected overloaded classification, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32603, "message": "Session busy: turn in progress"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::Unavailable);
                assert!(!retryable);
            }
            other => panic!("expected busy classification, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/new",
            &json!({"code": -32602, "message": "Unknown workspace flag"}),
            None,
        ) {
            AppError::Config(message) => {
                assert!(message.contains("Unknown workspace flag"));
            }
            other => panic!("expected config error, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32002, "message": "VALIDATION_REQUIRED: verify your account"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::Authentication);
                assert!(!retryable);
            }
            other => panic!("expected authentication error, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32002, "message": "request failed: stream idle timeout"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::Timeout);
                assert!(retryable);
            }
            other => panic!("expected timeout error, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32602, "message": "mediaresolve: request inline media budget exceeded"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::InvalidRequest);
                assert!(!retryable);
            }
            other => panic!("expected invalid request error, got {other:?}"),
        }

        match classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": -32602, "message": "INVALID_THINKING_SIGNATURE"}),
            None,
        ) {
            AppError::ProviderClassified {
                kind, retryable, ..
            } => {
                assert_eq!(kind, ProviderErrorKind::InvalidRequest);
                assert!(!retryable);
            }
            other => panic!("expected invalid request error, got {other:?}"),
        }
    }

    #[test]
    fn stderr_line_buffering_reassembles_oauth_url_split_across_chunks() {
        let mut line_buf = String::new();
        let part1 = b"Open this URL: https://accounts.google.com/o/oauth2/auth?client_id=abc";
        let part2 = b"&redirect_uri=http://localhost:8080/cb&state=xyz\n";
        assert_eq!(scan_stderr_chunk(&mut line_buf, part1), None);
        assert_eq!(
            scan_stderr_chunk(&mut line_buf, part2).as_deref(),
            Some(
                "https://accounts.google.com/o/oauth2/auth?client_id=abc&redirect_uri=http://localhost:8080/cb&state=xyz"
            )
        );
    }

    #[test]
    fn prompt_retry_blocks_v1_after_side_effects_and_never_retries_busy() {
        let rate_limited: Result<Value, AppError> = Err(AppError::ProviderClassified {
            provider: "Antigravity".into(),
            message: "429".into(),
            kind: ProviderErrorKind::RateLimited,
            retryable: true,
        });
        let busy: Result<Value, AppError> = Err(classify_peer_error(
            "Antigravity",
            "session/prompt",
            &json!({"code": 409, "message": "already running"}),
            None,
        ));

        // v1 without side effects allows retry on genuine transient 429.
        assert!(should_retry_prompt(
            false,
            false,
            &rate_limited,
            1,
            2,
            false
        ));
        // v1 with observed streaming/tool side effects must NOT retry without idempotencyKey.
        assert!(!should_retry_prompt(
            false,
            true,
            &rate_limited,
            1,
            2,
            false
        ));
        // v2 (with idempotencyKey) may retry even if updates were observed.
        assert!(should_retry_prompt(true, true, &rate_limited, 1, 2, false));
        // Busy/409 is never retryable even on v2 or before side effects.
        assert!(!should_retry_prompt(true, false, &busy, 1, 2, false));
        assert!(!should_retry_prompt(false, false, &busy, 1, 2, false));
    }
    #[test]
    fn antigravity_steer_preempts_only_during_idle_tool_model_stream() {
        assert!(should_preempt_antigravity_stream_for_steer(
            true, true, false, false, false, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            false, true, false, false, false, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            true, false, false, false, false, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            true, true, true, false, false, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            true, true, false, true, false, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            true, true, false, false, true, false,
        ));
        assert!(!should_preempt_antigravity_stream_for_steer(
            true, true, false, false, false, true,
        ));
    }

    #[test]
    fn active_root_tool_calls_tracks_lifecycle_updates() {
        let mut active = HashSet::new();
        update_active_root_tool_calls(
            &mut active,
            &json!({"sessionUpdate": "tool_call", "toolCallId": "call_1", "status": "in_progress"}),
        );
        assert!(active.contains("call_1"));
        update_active_root_tool_calls(
            &mut active,
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed"}),
        );
        assert!(active.is_empty());

        update_active_root_tool_calls(
            &mut active,
            &json!({"sessionUpdate": "tool_call", "toolCallId": "call_2"}),
        );
        assert!(active.contains("call_2"));
        update_active_root_tool_calls(
            &mut active,
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "call_2", "status": "failed"}),
        );
        assert!(active.is_empty());
    }
}
