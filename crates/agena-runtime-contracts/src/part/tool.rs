//! Built-in tool input/output schemas and durable [`OperationPart`] records.

use std::collections::BTreeMap;

use agena_macros::ToolInput;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use agena_domain::{
    ExecutionStatus, FilesystemEffects, InteractionNotificationLevel, OperationAuthorization,
    OperationError, OperationUserInput, ProcessShell, RawOutput, ToolInvocation, ToolResultState,
    UserInputQuestion,
};
use agena_tool::ReadMode;

use agena_domain::TimeRange;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim(
        "command",
        "description",
        "workdir",
        "reads[]",
        "writes[]",
        "network[]"
    ),
    non_empty("command"),
    minimum("timeout_ms", 1),
    maximum("timeout_ms", 86400000),
    minimum("max_output_bytes", 1024),
    maximum("max_output_bytes", 16384)
)]
#[serde(deny_unknown_fields)]
/// Input of a shell command execution.
pub struct ShellCommandInput {
    /// Command text for the selected shell.
    pub command: String,
    /// Short label shown with the command in the transcript.
    #[serde(default)]
    pub description: String,
    /// Command timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Model output budget, including JSON escaping. Default/max 16384 bytes;
    /// minimum 1024. Capture and process lifetime are independent of this budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u32>,
    /// Working directory. Relative paths use the session's effective base folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub workdir: Option<String>,
    /// Base folder for this command when no `workdir` is given. Only global
    /// (Bot) sessions use it; a project session keeps its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Optional fallback declaration of files/directories read by this command.
    /// Omit when MXC is enabled: the sandbox uses configured path permissions.
    /// Checked only when the sandbox is off and resource_guard is enabled.
    /// Declare actual data paths, not executable installations.
    #[serde(default)]
    #[schemars(example = example_reads())]
    pub reads: Vec<String>,
    /// Optional fallback declaration of files/directories created, modified or
    /// deleted. Omit when MXC is enabled: configured path permissions apply.
    /// Checked only when the sandbox is off and resource_guard is enabled.
    #[serde(default)]
    #[schemars(example = example_writes())]
    pub writes: Vec<String>,
    /// Optional fallback declaration of outbound targets (IP/host, host:port,
    /// or URL). Omit when MXC is enabled: the sandbox uses the full configured
    /// network policy, including independent ceilings and persisted denials.
    /// Checked only when the sandbox is off and resource_guard is enabled;
    /// an empty declaration does not isolate a directly executed process.
    #[serde(default)]
    #[schemars(example = example_network())]
    pub network: Vec<String>,
}

/// A non-interactive command. The selected tool determines whether it waits
/// for completion (`shell.exec`) or returns a background receipt (`shell.spawn`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub struct ShellLaunchInput {
    #[serde(default)]
    pub shell: ProcessShell,
    #[serde(flatten)]
    #[input(flatten_shape)]
    pub command: ShellCommandInput,
}

/// Either start a command with an atomic watch, or replace/remove the watch on
/// an existing noninteractive process. A process target never starts a command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(untagged, deny_unknown_fields)]
pub enum ShellWatchInput {
    Launch {
        #[serde(default)]
        shell: ProcessShell,
        #[serde(flatten)]
        #[input(flatten_shape)]
        command: ShellCommandInput,
        #[serde(default)]
        #[input(nested_shape)]
        policy: ShellWatchPolicy,
    },
    Process {
        #[arg(trim, non_empty)]
        process_id: String,
        /// Replace the entire watch policy. Omit or pass null to remove it;
        /// removing a watch leaves the process and completion notification intact.
        #[serde(default)]
        #[input(nested_shape)]
        policy: Option<ShellWatchPolicy>,
        /// Optionally inspect retained output after this sequence on attachment.
        /// Omit for future output only; unavailable older output is not replayed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seq: Option<u64>,
    },
}

impl ShellWatchInput {
    /// Return the shell and command input when this watch launches a new process.
    pub fn launch_command(&self) -> Option<(ProcessShell, &ShellCommandInput)> {
        match self {
            Self::Launch { shell, command, .. } => Some((*shell, command)),
            Self::Process { .. } => None,
        }
    }
}

/// Notification cadence for matched output lines in a shell watch policy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShellWatchNotifications {
    /// Notify on the first include_pattern match per configuration.
    #[default]
    Once,
    /// Notify on changed matches, deduplicated and rate limited.
    OnChange,
}

/// Select output notifications and optional completion conditions. The
/// command's timeout_ms is the only lifetime deadline; omitting it permits
/// running until exit, stop or a completion condition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput, Default)]
#[input(
    min_chars("ready_pattern", 1),
    min_chars("include_pattern", 1),
    min_chars("success_pattern", 1),
    min_chars("failure_pattern", 1),
    max_chars("ready_pattern", 16384),
    max_chars("include_pattern", 16384),
    max_chars("success_pattern", 16384),
    max_chars("failure_pattern", 16384),
    minimum("quiet_period_ms", 1),
    maximum("quiet_period_ms", 3600000),
    minimum("notification_interval_ms", 1000),
    maximum("notification_interval_ms", 3600000)
)]
#[serde(deny_unknown_fields)]
pub struct ShellWatchPolicy {
    /// Notify once when the service is ready, without stopping it. This is
    /// independent of include notifications and final process completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_pattern: Option<String>,
    /// Select which lines notify the AI. Omission disables ordinary output
    /// notifications. All output remains available through shell.read/archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_pattern: Option<String>,
    /// Stop the process tree successfully when an output line matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_pattern: Option<String>,
    /// Stop the process tree with failure when an output line matches. Failure
    /// takes precedence if both completion patterns match the same line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_pattern: Option<String>,
    /// Default once; on_change explicitly enables recurring changed matches.
    #[serde(default)]
    pub notifications: ShellWatchNotifications,
    /// Recurring notifications have at least this interval (default 30000 ms).
    /// Readiness and completion are never delayed by this throttle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_interval_ms: Option<u64>,
    /// Applies consistently to all four patterns; regex is the default.
    #[serde(default)]
    pub pattern_kind: ShellMonitorPatternKind,
    /// Stop successfully after this period with no stdout/stderr activity.
    /// Excluded output also resets this timer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_period_ms: Option<u64>,
}

/// Open a persistent interactive shell/PTY. Waiting for initial output never
/// ends the terminal's lifetime and never creates a completion-notified job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    maximum("yield_time_ms", 30000),
    minimum("rows", 1),
    maximum("rows", 200),
    minimum("cols", 1),
    maximum("cols", 400)
)]
#[serde(deny_unknown_fields)]
pub struct ShellOpenInput {
    #[serde(default)]
    pub shell: ProcessShell,
    #[serde(flatten)]
    #[input(flatten_shape)]
    pub command: ShellCommandInput,
    /// Maximum initial output wait, in milliseconds. This is not a timeout.
    #[serde(default = "default_terminal_yield_ms")]
    pub yield_time_ms: u64,
    /// Initial terminal height in character rows.
    #[serde(default = "default_terminal_rows")]
    pub rows: u16,
    /// Initial terminal width in character columns.
    #[serde(default = "default_terminal_cols")]
    pub cols: u16,
    /// Return the current rendered screen in addition to incremental output.
    /// Enable for full-screen interfaces; ordinary prompts need only output.
    #[serde(default)]
    pub include_screen: bool,
}

/// Read a background job or terminal without input. Explicit cursors replay output;
/// omitting the cursor consumes only previously unread output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("process_id"),
    non_empty("process_id"),
    maximum("wait_ms", 30000),
    minimum("limit", 1),
    maximum("limit", 2000),
    minimum("max_output_bytes", 1024),
    maximum("max_output_bytes", 16384)
)]
#[serde(deny_unknown_fields)]
pub struct ShellReadInput {
    /// Agena process ID from the shell tool that started the process.
    pub process_id: String,
    /// Replay output from the previous result's last_seq. Omit for unread output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    /// Resume within the next event using the previous next_event_offset.
    /// A nonzero value requires since_seq; omit both for automatic consumption.
    #[serde(default)]
    pub event_offset: u32,
    /// Byte budget for the returned output preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u32>,
    /// Maximum time in milliseconds to wait for new output.
    #[serde(default = "default_terminal_write_wait_ms")]
    pub wait_ms: u64,
    /// Maximum number of output events in this read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Include the rendered screen of a terminal started with shell.open.
    #[serde(default)]
    pub include_screen: bool,
}

/// Default initial wait (in milliseconds) before returning from `shell.open`.
pub fn default_terminal_yield_ms() -> u64 {
    1000
}
/// Default initial terminal height in character rows.
pub fn default_terminal_rows() -> u16 {
    24
}
/// Default initial terminal width in character columns.
pub fn default_terminal_cols() -> u16 {
    80
}
/// Default wait duration (in milliseconds) for `shell.read` and `shell.write`.
pub fn default_terminal_write_wait_ms() -> u64 {
    250
}
/// Default timeout (in milliseconds) for `shell.wait`.
pub fn default_shell_wait_timeout_ms() -> u64 {
    60_000
}

/// Wait for an owned background shell job or interactive terminal to reach a
/// terminal state or elapse a bounded timeout window without stopping it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("process_id"),
    non_empty("process_id"),
    minimum("timeout_ms", 1),
    maximum("timeout_ms", 600_000),
    minimum("max_output_bytes", 1024),
    maximum("max_output_bytes", 16384)
)]
#[serde(deny_unknown_fields)]
pub struct ShellWaitInput {
    /// Agena process ID from shell.spawn, shell.watch or shell.open.
    pub process_id: String,
    /// Maximum time in milliseconds to wait before returning a progress snapshot
    /// (default 60000, max 600000). Timeout never stops the process.
    #[serde(default = "default_shell_wait_timeout_ms")]
    pub timeout_ms: u64,
    /// Byte budget for the returned unread/tail output preview (1024–16384, default 16384).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u32>,
    /// Include the rendered screen of a terminal started with shell.open.
    #[serde(default)]
    pub include_screen: bool,
}

/// Input is terminal data, not a new shell command. Never trim it or append a newline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("process_id", "reads[]", "writes[]", "network[]"),
    non_empty("process_id"),
    min_chars("chars", 1),
    max_chars("chars", 65536),
    maximum("wait_ms", 30000),
    minimum("max_output_bytes", 1024),
    maximum("max_output_bytes", 16384)
)]
#[serde(deny_unknown_fields)]
pub struct ShellWriteInput {
    /// Agena process ID of the terminal returned by shell.open.
    pub process_id: String,
    /// Nonempty exact UTF-8 text/control characters. Use shell.read to read. Use
    /// \r for Enter, \u0003 for Ctrl-C, \u0004 for Ctrl-D; at most 65536 bytes.
    pub chars: String,
    /// Output cursor from a previous result. Omit to consume the session's
    /// unread output; explicit cursors permit replay without changing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    /// Resume a partial output event at the previous result's next_event_offset.
    #[serde(default)]
    pub event_offset: u32,
    /// Byte budget for the output preview after writing input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u32>,
    /// Maximum time in milliseconds to wait for output after writing input.
    #[serde(default = "default_terminal_write_wait_ms")]
    pub wait_ms: u64,
    /// Include the currently rendered terminal screen.
    #[serde(default)]
    pub include_screen: bool,
    /// Optional fallback read paths, relative to the Agena workspace. Checked
    /// only when the sandbox is off and resource_guard is enabled; omit for MXC.
    #[serde(default)]
    pub reads: Vec<String>,
    /// Optional fallback write paths, relative to the Agena workspace. Checked
    /// only when the sandbox is off and resource_guard is enabled; omit for MXC.
    #[serde(default)]
    pub writes: Vec<String>,
    /// Optional fallback outbound targets for this input. Checked only when the
    /// sandbox is off and resource_guard is enabled; omit for MXC. A sandboxed
    /// terminal keeps the configured network policy captured when it started.
    #[serde(default)]
    pub network: Vec<String>,
}

/// Out-of-band process control. On Unix, interrupt signals the foreground
/// process group even in raw mode. Windows uses ConPTY Ctrl-C semantics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShellSignal {
    /// Send an interrupt signal (SIGINT / Ctrl-C).
    Interrupt,
    /// Request graceful termination (SIGTERM).
    Terminate,
    /// Forcefully terminate the process (SIGKILL).
    Kill,
}

impl ShellCommandInput {
    /// Project the flattened `reads`/`writes` declarations back into the
    /// internal grouped `FilesystemEffects` shape consumed by permission checks.
    pub fn filesystem_effects(&self) -> FilesystemEffects {
        FilesystemEffects {
            read: self.reads.clone(),
            write: self.writes.clone(),
        }
    }
}

fn example_reads() -> Vec<String> {
    vec!["src/lib.rs".to_string()]
}

fn example_writes() -> Vec<String> {
    vec!["target/out.txt".to_string()]
}

fn example_network() -> Vec<String> {
    vec!["192.0.2.10:443".to_string()]
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
/// How a shell monitor pattern is matched.
pub enum ShellMonitorPatternKind {
    Literal,
    #[default]
    Regex,
}

/// Historical command-monitor policy retained for transcript decoding. New
/// command listeners use shell.watch and ShellWatchPolicy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("success_pattern", "failure_pattern", "include_pattern"),
    non_empty_if_present("success_pattern"),
    non_empty_if_present("failure_pattern"),
    non_empty_if_present("include_pattern"),
    minimum("timeout_ms", 1),
    maximum("timeout_ms", 3600000),
    minimum("quiet_period_ms", 1),
    maximum("quiet_period_ms", 3600000),
    minimum("max_buffered_lines", 1),
    maximum("max_buffered_lines", 10000)
)]
#[serde(deny_unknown_fields)]
/// Patterns that determine shell command success or failure.
pub struct ShellMonitorInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_pattern: Option<String>,
    #[serde(default)]
    pub pattern_kind: ShellMonitorPatternKind,
    /// Optional regex selecting which output lines are retained in the buffer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_pattern: Option<String>,
    /// Complete successfully after this many milliseconds without output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_period_ms: Option<u64>,
    /// Overall monitor timeout. Defaults to the command timeout, then five minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Keep running until explicit stop or natural exit, ignoring timeout and
    /// quiet-period completion. Pattern matches still terminate the monitor.
    #[serde(default)]
    pub persistent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_buffered_lines: Option<u32>,
    #[serde(default = "default_true")]
    pub capture_stderr: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(minimum("byte_limit", 4), maximum("byte_limit", 16384))]
/// Input of the file read tool.
pub struct ReadToolInput {
    /// File or directory path to read. Relative paths are resolved from the
    /// workspace root.
    #[arg(trim, non_empty)]
    pub file_path: String,
    /// Base folder for a relative `file_path`. Only global (Bot) sessions,
    /// which have no project folder of their own, use it; a project session
    /// always resolves against its project root and ignores this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// 1-based offset for file lines or directory entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Maximum number of lines or directory entries to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Zero-based byte position for a text byte-range read. Cannot be combined
    /// with line/entry offset or limit. Useful for very long single lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<u64>,
    /// Byte-range page size (4–16384; default 8192). May start at byte 0 when
    /// byte_offset is omitted. UTF-8 boundaries are preserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_limit: Option<u32>,
    /// How to render the target: `text`, `attachment`, or `auto`.
    #[serde(default)]
    pub mode: ReadMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
/// Read immutable media bytes into the current conversation model's context.
pub struct ReadMediaInput {
    /// Local image, PDF, audio, video or UTF-8 file. Relative paths resolve
    /// against the active workspace, like the other filesystem tools.
    #[arg(trim, non_empty)]
    pub path: String,
    /// Base folder for a relative `path`. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Optional revision guard from fs.stat or a previous read_media result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    max_items("exclude", 32),
    min_chars("exclude[]", 1),
    max_chars("exclude[]", 1024)
)]
#[serde(deny_unknown_fields)]
/// Input of the glob tool.
pub struct GlobToolInput {
    /// Glob pattern to match.
    #[arg(trim, non_empty)]
    pub pattern: String,
    /// Optional base path. Defaults to the workspace root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub path: Option<String>,
    /// Base folder for a relative `path`. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Number of matching paths to skip before returning results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Maximum paths to return. Defaults to 200 and cannot exceed 1000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Include dependency, VCS, and build-output directories that are skipped
    /// by default (`.git`, `node_modules`, `target`, `dist`, and caches).
    #[serde(default)]
    pub include_ignored: bool,
    /// Filter by path kind; defaults to both files and directories.
    #[serde(default)]
    pub kind: GlobKind,
    /// Exclude matching base-path-relative globs. Exclusions win.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

/// Path-type filter for [`GlobToolInput`].
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GlobKind {
    /// Match both files and directories.
    #[default]
    All,
    /// Match files only.
    File,
    /// Match directories only.
    Directory,
}

/// Case-sensitivity mode for [`GrepToolInput`].
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrepCase {
    /// Match case-sensitively.
    #[default]
    Sensitive,
    /// Match case-insensitively.
    Insensitive,
    /// Ignore case unless the pattern contains an uppercase character.
    Smart,
}

/// Output mode for [`GrepToolInput`].
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrepMode {
    /// Return matching lines with optional surrounding context.
    #[default]
    Content,
    /// Return each matching file once, stopping at its first matching line.
    Files,
    /// Count matching lines per file, omitting files without matches.
    Count,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    max_items("includes", 32),
    max_items("exclude", 32),
    min_chars("includes[]", 1),
    min_chars("exclude[]", 1),
    max_chars("includes[]", 1024),
    max_chars("exclude[]", 1024),
    max_chars("include", 1024),
    max_chars("pattern", 16384),
    min_chars("pattern", 1),
    maximum("before_context", 20),
    maximum("after_context", 20),
    minimum("max_results", 1),
    maximum("max_results", 500)
)]
#[serde(deny_unknown_fields)]
/// Input of the grep tool.
pub struct GrepToolInput {
    /// Regex or fixed string to search for. Whitespace is significant.
    pub pattern: String,
    /// Optional target: a directory to search recursively, or a single file.
    /// Defaults to the workspace root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub path: Option<String>,
    /// Base folder for a relative `path`. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Optional glob filter applied before matching lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub include: Option<String>,
    /// Include hidden and ignored files that are skipped by default according
    /// to ripgrep-compatible ignore rules.
    #[serde(default)]
    pub include_ignored: bool,
    /// Treat pattern literally instead of as a regex.
    #[serde(default)]
    pub fixed_strings: bool,
    /// Sensitive by default; smart ignores case for patterns without uppercase.
    #[serde(default)]
    pub case: GrepCase,
    /// Content, matching file paths, or matching-line counts per file.
    #[serde(default)]
    pub mode: GrepMode,
    /// Additional include globs, ORed with `include`. An empty set includes all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<String>,
    /// Exclude relative-path globs; exclusions override all includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Context lines before each match (0–20); content mode only.
    #[serde(default)]
    pub before_context: u32,
    /// Context lines after each match (0–20); content mode only.
    #[serde(default)]
    pub after_context: u32,
    /// Global matching-line limit in content mode, matching-file limit otherwise.
    /// Defaults to 500; 1–500. Context lines do not consume this limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("query"), non_empty("query"))]
#[serde(deny_unknown_fields)]
/// Input of the tool search tool.
pub struct ToolSearchToolInput {
    /// Search text used to rank matching tool names and descriptions.
    #[serde(default)]
    pub query: String,
    /// Maximum number of search results to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Action discriminator for the internal shell-process tool payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim(
    "command",
    "description",
    "workdir",
    "reads[]",
    "writes[]",
    "network[]",
    "process_id"
))]
#[serde(tag = "action", rename_all = "snake_case")]
/// Input of the shell tool.
pub enum ShellToolInput {
    /// Execute a non-interactive command and wait for its terminal result.
    #[input(non_empty("command"))]
    Exec {
        #[serde(default)]
        shell: ProcessShell,
        #[serde(flatten)]
        command: Box<ShellCommandInput>,
    },
    /// Launch a managed, non-interactive background job and return immediately.
    #[input(non_empty("command"))]
    Spawn {
        #[serde(default)]
        shell: ProcessShell,
        #[serde(flatten)]
        command: Box<ShellCommandInput>,
    },
    /// Launch a background command with selected output-event notifications.
    Watch {
        #[serde(flatten)]
        input: Box<ShellWatchInput>,
    },
    /// Open a persistent interactive terminal.
    Open {
        #[serde(flatten)]
        input: Box<ShellOpenInput>,
    },
    /// List every active or recently-finished background process in this session.
    #[input(default_when_empty = true)]
    List {},
    /// Terminate a running background process.
    #[input(non_empty("process_id"))]
    Stop { process_id: String },
    /// Collect terminal output without sending any input.
    Read {
        #[serde(flatten)]
        input: ShellReadInput,
    },
    /// Wait for an owned background job or interactive terminal to finish or reach a timeout window.
    Wait {
        #[serde(flatten)]
        input: ShellWaitInput,
    },
    /// Write to a running PTY and collect incremental output.
    Write {
        #[serde(flatten)]
        input: ShellWriteInput,
    },
    /// Change the terminal dimensions and deliver a window-size notification.
    #[input(
        non_empty("process_id"),
        minimum("rows", 1),
        maximum("rows", 200),
        minimum("cols", 1),
        maximum("cols", 400)
    )]
    Resize {
        process_id: String,
        rows: u16,
        cols: u16,
    },
    /// Interrupt or terminate a terminal process.
    #[input(non_empty("process_id"))]
    Signal {
        process_id: String,
        signal: ShellSignal,
    },
}

impl ShellToolInput {
    /// Shared launch preparation and authorization; execution mode remains
    /// encoded by the variant, never by flags inside command arguments.
    pub fn launch_command(&self) -> Option<(ProcessShell, &ShellCommandInput)> {
        match self {
            Self::Exec { shell, command } | Self::Spawn { shell, command } => {
                Some((*shell, command))
            }
            Self::Open { input } => Some((input.shell, &input.command)),
            Self::Watch { input } => input.launch_command(),
            _ => None,
        }
    }

    /// Return the snake-case action name for this shell tool variant.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Exec { .. } => "exec",
            Self::Spawn { .. } => "spawn",
            Self::Watch { .. } => "watch",
            Self::Open { .. } => "open",
            Self::List {} => "list",
            Self::Stop { .. } => "stop",
            Self::Read { .. } => "read",
            Self::Wait { .. } => "wait",
            Self::Write { .. } => "write",
            Self::Resize { .. } => "resize",
            Self::Signal { .. } => "signal",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    validate = validate_ask_user_questions,
    trim(
        "title",
        "kind",
        "body_markdown",
        "questions[].header",
        "questions[].question",
        "questions[].options[].label",
        "questions[].options[].description"
    ),
    min_items("questions", 1),
    max_items("questions", 3),
    max_items("questions[].options", 8),
    max_chars("questions[].header", 12),
    max_chars("body_markdown", 16000),
    minimum("auto_resolution_ms", 60000),
    maximum("auto_resolution_ms", 600000),
    non_empty("questions[].question"),
    non_empty_if_present("questions[].options[].label"),
    distinct_trimmed_within("questions[].options[].label", "questions[]")
)]
/// Input of the ask-user tool.
pub struct AskUserToolInput {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// Optional Markdown body shown above the questions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body_markdown: String,
    /// Automatically continue without an answer after this many milliseconds.
    /// Values are limited to 60 seconds through 10 minutes.
    /// A timeout is not approval; only independent, already-authorized work may continue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resolution_ms: Option<u64>,
    /// One to three questions. Each option is a normal choice unless `custom: true`,
    /// which lets the user select it and write an answer. A custom option may be
    /// the only option; do not invent a fixed choice for free-text questions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<UserInputQuestion>,
}

fn validate_ask_user_questions(input: &AskUserToolInput) -> agena_plugin_sdk::Result<()> {
    for (index, question) in input.questions.iter().enumerate() {
        if question.options.is_empty() && !question.allow_custom {
            return Err(agena_plugin_sdk::PluginError::invalid_params(format!(
                "questions[{index}].options must include a choice or an option with custom: true"
            )));
        }
        if question
            .options
            .iter()
            .filter(|option| option.custom)
            .count()
            > 1
        {
            return Err(agena_plugin_sdk::PluginError::invalid_params(format!(
                "questions[{index}].options supports at most one custom option"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("title", "body_markdown"),
    non_empty("body_markdown"),
    max_chars("title", 80),
    max_chars("body_markdown", 16000)
)]
/// Input of the interaction notify tool.
pub struct InteractionNotifyToolInput {
    /// Short heading displayed in the transcript notification card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Markdown notification body. This tool never waits for a reply.
    pub body_markdown: String,
    /// Visual severity used by the TUI notification card.
    #[serde(default)]
    pub level: InteractionNotificationLevel,
}

/// Textual patch payload in the agena patch format. Must start with the exact
/// marker line `*** Begin Patch` and end with the exact marker line
/// `*** End Patch`; use `*** Update File:` / `*** Add File:` / `*** Delete File:`
/// directives with `@@` or `@@ exact context line` hunks. Context lines start
/// with a space, removed lines with `-`, and added lines with `+`. Matching is
/// exact and line-oriented; ambiguous targets are rejected. `*** End of File`
/// restricts the last hunk to EOF. `\ No newline at end of file` after a content
/// line specifies a missing final newline. Existing line endings are preserved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(max_chars("patch", 16777216))]
pub struct ApplyPatchToolInput {
    /// Unified patch text to apply to the workspace.
    pub patch: String,
    /// Base folder for relative patch paths. Only global (Bot) sessions use
    /// it; a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
}

/// Input for the built-in `web_fetch` tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("url", "prompt"), non_empty("url"))]
pub struct WebFetchToolInput {
    /// Absolute URL to fetch. HTTP is upgraded to HTTPS.
    pub url: String,
    /// Optional follow-up instruction used to prioritize the most relevant
    /// excerpts from the fetched page in the returned text output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// Input for the built-in `web_search` tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("query", "allowed_domains[]", "blocked_domains[]"),
    non_empty("query")
)]
/// Input of the web search tool.
pub struct WebSearchToolInput {
    /// Search query text.
    pub query: String,
    /// Restrict results to these domains; empty means no restriction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_domains: Vec<String>,
    /// Drop results from these domains.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
/// Policy applied when a scheduled job misses its fire time.
pub enum CronMisfirePolicyInput {
    Skip,
    #[default]
    RunOnceNow,
    Reschedule,
}

/// Bounded exponential retry settings for a cron delivery. `max_attempts`
/// includes the initial attempt, so the default permits two retries after the
/// normal delivery attempt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CronRetryPolicyInput {
    #[schemars(range(min = 1, max = 20))]
    pub max_attempts: u32,
    #[schemars(range(min = 1, max = 3600))]
    pub initial_delay_seconds: u32,
    #[schemars(range(min = 1, max = 86400))]
    pub max_delay_seconds: u32,
    #[schemars(range(min = 1, max = 10))]
    pub multiplier: u32,
}

impl Default for CronRetryPolicyInput {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay_seconds: 15,
            max_delay_seconds: 300,
            multiplier: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("expression", "prompt", "timezone"),
    non_empty("expression", "prompt", "timezone")
)]
/// Input of the cron create tool.
pub struct CronCreateToolInput {
    /// 6-field cron expression: `<sec> <min> <hour> <day-of-month> <month> <day-of-week>`.
    pub expression: String,
    /// Prompt to enqueue when the job fires.
    pub prompt: String,
    /// IANA timezone in which the cron expression is evaluated (for example
    /// `Asia/Shanghai`). This is required so local wall-clock requests cannot
    /// be silently interpreted as UTC.
    pub timezone: String,
    #[serde(default = "default_cron_max_age")]
    pub max_age_days: u32,
    /// What to do after a restart when this fire is materially overdue.
    #[serde(default)]
    pub misfire_policy: CronMisfirePolicyInput,
    #[serde(default)]
    pub retry_policy: CronRetryPolicyInput,
}

fn default_cron_max_age() -> u32 {
    7
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, Default, ToolInput)]
/// Input of the cron list tool.
#[serde(deny_unknown_fields)]
pub struct CronListToolInput {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("id"), non_empty("id"))]
/// Input of the cron delete tool.
pub struct CronDeleteToolInput {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("id", "prompt", "expression"), non_empty("id"))]
/// Input of the cron update tool.
pub struct CronUpdateToolInput {
    pub id: String,
    /// Optional replacement prompt. At least one update field is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional replacement cron expression. Valid only for cron jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    /// Optional replacement retention period. Valid only for cron jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u32>,
    /// Optional replacement recovery policy. Valid only for cron jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfire_policy: Option<CronMisfirePolicyInput>,
    /// Optional replacement bounded retry policy. Valid only for cron jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<CronRetryPolicyInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("id"), non_empty("id"))]
/// Input of the cron job control tool.
pub struct CronJobControlToolInput {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(default, deny_unknown_fields)]
/// Input of the cron history tool.
pub struct CronHistoryToolInput {
    /// Restrict history to one job. Omitting it returns newest records across
    /// all retained jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default = "default_cron_history_limit")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: u32,
}

const fn default_cron_history_limit() -> u32 {
    50
}

impl Default for CronHistoryToolInput {
    fn default() -> Self {
        Self {
            id: None,
            limit: default_cron_history_limit(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("file_path"), non_empty("file_path"))]
/// Input of an LSP position query.
pub struct LspPositionToolInput {
    #[arg(trim, non_empty)]
    pub file_path: String,
    /// Base folder for a relative `file_path`. Only global (Bot) sessions use
    /// it; a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// A specific configured server when multiple servers handle the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub server: Option<String>,
    /// Expected SHA-256 from an earlier LSP result for this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub expected_revision: Option<String>,
    /// Zero-based source line.
    pub line: u32,
    /// Zero-based UTF-16 code-unit offset within the line (LSP default encoding).
    pub character: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("file_path"), non_empty("file_path"))]
/// Input of the LSP definition tool.
pub struct LspDefinitionToolInput {
    #[input(flatten_shape)]
    #[serde(flatten)]
    pub position: LspPositionToolInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("file_path"), non_empty("file_path"))]
/// Input of the LSP references tool.
pub struct LspReferencesToolInput {
    #[input(flatten_shape)]
    #[serde(flatten)]
    pub position: LspPositionToolInput,
    #[serde(default = "default_true")]
    pub include_declaration: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("file_path"), non_empty("file_path"))]
/// Input of the LSP hover tool.
pub struct LspHoverToolInput {
    #[input(flatten_shape)]
    #[serde(flatten)]
    pub position: LspPositionToolInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("file_path"), non_empty("file_path"))]
/// Input of the LSP diagnostics tool.
pub struct LspDiagnosticsToolInput {
    #[arg(trim, non_empty)]
    pub file_path: String,
    /// Base folder for a relative `file_path`. Only global (Bot) sessions use
    /// it; a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// A specific configured server when multiple servers handle the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub server: Option<String>,
    /// Expected SHA-256 from an earlier LSP result for this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub expected_revision: Option<String>,
}

/// List document symbols, or search the selected server's workspace by name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
pub struct LspSymbolsToolInput {
    #[input(flatten_shape)]
    #[serde(flatten)]
    pub file: LspDiagnosticsToolInput,
    /// With a query, search the workspace of the server selected by file_path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub query: Option<String>,
}

/// Read diagnostics for up to 16 files with a shared deadline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("file_paths[]"),
    non_empty("file_paths[]"),
    min_items("file_paths", 1),
    max_items("file_paths", 16)
)]
pub struct LspDiagnosticsManyToolInput {
    /// One to sixteen source files. Use workspace-relative paths in project sessions.
    pub file_paths: Vec<String>,
    /// Absolute base folder for relative paths in a global (Bot) session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Select a specific server for the given files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub server: Option<String>,
}

/// Start the language server selected by a source file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub struct LspStartToolInput {
    /// An existing source file used to select the server and resolve its project root.
    #[arg(trim, non_empty)]
    pub file_path: String,
    /// Absolute base folder for relative paths in a global (Bot) session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub folder: Option<String>,
    /// Select a specific server when several routes match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub server: Option<String>,
}

/// Stop language servers owned by the current session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub struct LspStopToolInput {
    /// Only stop this named server. Omit it to stop all servers in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(trim, non_empty_if_present)]
    pub server: Option<String>,
}

/// The language server instance made available to the calling session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct LspStartToolOutput {
    /// The route name shown by the server inventory.
    pub server: String,
    /// The project root, workspace-relative in project sessions when possible.
    pub root: String,
}

/// Result of stopping cached language server instances.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct LspStopToolOutput {
    /// The selected server, if the caller limited the operation to one route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The number of running instances stopped in the calling session.
    pub stopped_instances: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A message part representing a tool operation.
///
/// The durable record stores invocation identity and exactly one raw result.
/// Model and human presentations are runtime projections and never fields on
/// this type.
pub struct OperationPart {
    pub call_id: i64,
    pub invocation: ToolInvocation,
    /// Original provider protocol call, independent of the execution target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_api_call: Option<agena_domain::ToolApiCall>,
    #[serde(default, skip_serializing_if = "OperationAuthorization::is_empty")]
    pub authorization: OperationAuthorization,
    #[serde(default, skip_serializing_if = "OperationUserInput::is_empty")]
    pub user_input: OperationUserInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<RawOutput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<agena_domain::ContentRef>,
    #[serde(default)]
    pub state: ToolResultState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<OperationError>,
    /// Invocation and runtime-control metadata. Result facts belong inside
    /// `output.payload` so the tool owns one complete result object.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub lifecycle: TimeRange,
}

const PROVIDER_ONLY_METADATA_KEY: &str = "provider_only";
const ADVERTISED_TOOL_IDENTITY_METADATA_KEY: &str = "advertised_tool_identity";
const PROVIDER_TRACE_METADATA_KEY: &str = "agena.provider_trace";
/// Marker that an operation was launched into the background (a monitored
/// shell process or a delegated task) and must keep rendering as in-progress
/// on the transcript part until the background work actually finishes. The
/// value is a serialized [`BackgroundOperation`]; the session layer stamps it
/// at tool-success time, and the runtime's completion bridge reads it back to
/// terminalize the part when the process/task settles.
pub(crate) const BACKGROUND_OPERATION_METADATA_KEY: &str = "agena.background";
/// Durable claim that a background operation's completion has already been
/// notified to the model. Set on the launching tool part's operation metadata
/// once the notification run is committed, so a re-delivered completion signal
/// (e.g. a repeated `SessionMetaUpdated`) is a no-op — the agena analog of
/// Claude Code's atomic `notified` claim (`I4e`).
pub const NOTIFIED_METADATA_KEY: &str = "agena.notified";

/// Which background work a launched-but-unfinished operation corresponds to,
/// used to correlate the transcript part with the completion signal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BackgroundOperation {
    pub kind: String,
    pub id: String,
}

impl OperationPart {
    /// Construct an operation part in the `Pending` state.
    pub fn pending(call_id: i64, invocation: ToolInvocation, lifecycle: TimeRange) -> Self {
        Self {
            call_id,
            invocation,
            tool_api_call: None,
            authorization: OperationAuthorization::default(),
            user_input: OperationUserInput::default(),
            output: None,
            resources: Vec::new(),
            state: ToolResultState::Pending,
            error: None,
            metadata: BTreeMap::new(),
            lifecycle,
        }
    }

    /// Construct an operation part in the `Completed` state with optional raw output.
    pub fn completed(
        call_id: i64,
        invocation: ToolInvocation,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self {
            call_id,
            invocation,
            tool_api_call: None,
            authorization: OperationAuthorization::default(),
            user_input: OperationUserInput::default(),
            output: (!output.is_empty()).then_some(output),
            resources: Vec::new(),
            state: ToolResultState::Completed,
            error: None,
            metadata: BTreeMap::new(),
            lifecycle,
        }
    }

    /// Construct an operation part in the `Failed` state with a structured failure.
    pub fn failed(
        call_id: i64,
        invocation: ToolInvocation,
        failure: agena_failure::Failure,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self {
            call_id,
            invocation,
            tool_api_call: None,
            authorization: OperationAuthorization::default(),
            user_input: OperationUserInput::default(),
            output: (!output.is_empty()).then_some(output),
            resources: Vec::new(),
            state: ToolResultState::Failed,
            error: Some(OperationError { failure }),
            metadata: BTreeMap::new(),
            lifecycle,
        }
    }

    /// Construct an operation part rejected by permission policy.
    pub fn policy_denied(
        call_id: i64,
        invocation: ToolInvocation,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self::non_execution(
            call_id,
            invocation,
            ToolResultState::PolicyDenied,
            output,
            lifecycle,
        )
    }

    /// Construct an operation part declined by the user.
    pub fn user_declined(
        call_id: i64,
        invocation: ToolInvocation,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self::non_execution(
            call_id,
            invocation,
            ToolResultState::UserDeclined,
            output,
            lifecycle,
        )
    }

    /// Construct an operation part whose required capability is unavailable.
    pub fn capability_unavailable(
        call_id: i64,
        invocation: ToolInvocation,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self::non_execution(
            call_id,
            invocation,
            ToolResultState::CapabilityUnavailable,
            output,
            lifecycle,
        )
    }

    /// Construct an operation part whose target tool is unavailable.
    pub fn tool_unavailable(
        call_id: i64,
        invocation: ToolInvocation,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self::non_execution(
            call_id,
            invocation,
            ToolResultState::ToolUnavailable,
            output,
            lifecycle,
        )
    }

    fn non_execution(
        call_id: i64,
        invocation: ToolInvocation,
        state: ToolResultState,
        output: RawOutput,
        lifecycle: TimeRange,
    ) -> Self {
        Self {
            call_id,
            invocation,
            tool_api_call: None,
            authorization: OperationAuthorization::default(),
            user_input: OperationUserInput::default(),
            output: (!output.is_empty()).then_some(output),
            resources: Vec::new(),
            state,
            error: None,
            metadata: BTreeMap::new(),
            lifecycle,
        }
    }

    /// Mark or unmark this operation as provider-only (not executed locally).
    pub fn set_provider_only(&mut self, value: bool) {
        if value {
            self.metadata.insert(
                PROVIDER_ONLY_METADATA_KEY.to_string(),
                serde_json::Value::Bool(true),
            );
        } else {
            self.metadata.remove(PROVIDER_ONLY_METADATA_KEY);
        }
    }

    /// Return `true` if this operation is marked as provider-only.
    pub fn is_provider_only(&self) -> bool {
        self.metadata
            .get(PROVIDER_ONLY_METADATA_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// Record the tool identity string as advertised to the model provider.
    pub fn set_advertised_tool_identity(&mut self, identity: impl Into<String>) {
        self.metadata.insert(
            ADVERTISED_TOOL_IDENTITY_METADATA_KEY.to_string(),
            serde_json::Value::String(identity.into()),
        );
    }

    /// Return the advertised tool identity string, if recorded.
    pub fn advertised_tool_identity(&self) -> Option<&str> {
        self.metadata
            .get(ADVERTISED_TOOL_IDENTITY_METADATA_KEY)
            .and_then(serde_json::Value::as_str)
    }

    /// Stamp the background-work correlation marker on this operation. The
    /// storage part state stays `InProgress` (so the transcript keeps showing
    /// the spinner) while `status()` still reports terminal via the lifecycle
    /// end — the provider pairing and the running spinner are independent.
    pub fn set_background_operation(&mut self, background: &BackgroundOperation) {
        match serde_json::to_value(background) {
            Ok(value) => {
                self.metadata
                    .insert(BACKGROUND_OPERATION_METADATA_KEY.to_string(), value);
            }
            Err(error) => tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize a background-operation marker",
                    &error,
                ),
                "background-operation marker was not persisted"
            ),
        }
    }

    /// The background-work correlation marker, when this operation was
    /// launched into the background and has not been terminalized yet.
    pub fn background_operation(&self) -> Option<BackgroundOperation> {
        let value = self.metadata.get(BACKGROUND_OPERATION_METADATA_KEY)?;
        match serde_json::from_value::<BackgroundOperation>(value.clone()) {
            Ok(operation) => Some(operation),
            Err(error) => {
                tracing::warn!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "decode a persisted background-operation marker",
                        &error,
                    ),
                    "persisted background-operation marker is malformed"
                );
                None
            }
        }
    }

    /// Atomically claim that this operation's completion has been notified to
    /// the model (see [`NOTIFIED_METADATA_KEY`]).
    pub fn set_notified(&mut self) {
        self.metadata.insert(
            NOTIFIED_METADATA_KEY.to_string(),
            serde_json::Value::Bool(true),
        );
    }

    /// Whether this operation's completion has already been notified.
    pub fn is_notified(&self) -> bool {
        self.metadata
            .get(NOTIFIED_METADATA_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// Return the monotonic call identifier for this tool operation.
    pub fn call_id(&self) -> i64 {
        self.call_id
    }

    /// Return the tool invocation details (name, plugin, and structured input).
    pub fn invocation(&self) -> &ToolInvocation {
        &self.invocation
    }

    /// Return the operation's start/end timestamp range.
    pub fn lifecycle(&self) -> &TimeRange {
        &self.lifecycle
    }

    /// Return a mutable reference to the operation's timestamp range.
    pub fn lifecycle_mut(&mut self) -> &mut TimeRange {
        &mut self.lifecycle
    }

    /// Return the raw tool output envelope, if present.
    pub fn raw_output(&self) -> Option<&RawOutput> {
        self.output.as_ref()
    }

    /// Return a mutable reference to the raw output envelope, initializing it if absent.
    pub fn raw_output_mut(&mut self) -> &mut RawOutput {
        self.output.get_or_insert_with(RawOutput::default)
    }

    /// Protocol diagnostics use the same canonical content resources as all
    /// other large facts. Opaque provider continuation lives on its run.
    pub fn set_provider_trace(&mut self, reference: Option<agena_domain::ContentRef>) {
        if let Some(previous) = self.provider_trace() {
            self.resources
                .retain(|resource| resource.resource_id != previous.resource_id);
        }
        match reference {
            Some(reference) => {
                if !self.resources.contains(&reference) {
                    self.resources.push(reference.clone());
                }
                self.metadata.insert(
                    PROVIDER_TRACE_METADATA_KEY.to_owned(),
                    serde_json::to_value(reference).expect("content reference serializes"),
                );
            }
            None => {
                self.metadata.remove(PROVIDER_TRACE_METADATA_KEY);
            }
        }
    }

    /// Return the content reference pointing to stored provider protocol diagnostics, if any.
    pub fn provider_trace(&self) -> Option<agena_domain::ContentRef> {
        self.metadata
            .get(PROVIDER_TRACE_METADATA_KEY)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Best-effort model-visible text carved from the single payload. The
    /// authoritative per-tool model projection lives in the provider layer;
    /// this accessor only serves lossy fallbacks (text summaries, plain-text
    /// transcripts).
    pub fn output_text(&self) -> Option<&str> {
        let output = self.output.as_ref()?;
        output.payload.as_ref().and_then(|payload| {
            payload
                .as_str()
                .or_else(|| payload.get("text").and_then(serde_json::Value::as_str))
        })
    }

    /// Return the operation's display title (the non-empty invocation tool name).
    pub fn title(&self) -> Option<&str> {
        (!self.invocation.name.is_empty()).then_some(self.invocation.name.as_str())
    }

    /// Return the user-facing error message when this operation recorded a failure.
    pub fn error_message(&self) -> Option<&str> {
        self.error.as_ref().map(OperationError::user_message)
    }

    /// Derive the high-level [`ExecutionStatus`] from the operation's state, error, and lifecycle.
    pub fn status(&self) -> ExecutionStatus {
        if self.state == ToolResultState::PolicyDenied {
            ExecutionStatus::PolicyDenied
        } else if self.state == ToolResultState::UserDeclined {
            ExecutionStatus::UserDeclined
        } else if self.state == ToolResultState::CapabilityUnavailable {
            ExecutionStatus::CapabilityUnavailable
        } else if self.state == ToolResultState::ToolUnavailable {
            ExecutionStatus::ToolUnavailable
        } else if self.state == ToolResultState::Failed {
            ExecutionStatus::Failed
        } else if self.state == ToolResultState::Cancelled {
            ExecutionStatus::Cancelled
        } else if self.error.is_some() {
            ExecutionStatus::Failed
        } else if self.state == ToolResultState::Completed {
            ExecutionStatus::Completed
        } else if self.state == ToolResultState::Running {
            ExecutionStatus::InProgress
        } else if self.lifecycle.end_ms.is_some() {
            ExecutionStatus::Completed
        } else {
            ExecutionStatus::Pending
        }
    }
}
