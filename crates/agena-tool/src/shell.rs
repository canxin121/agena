//! Shell command execution contracts (`ShellRequest`, `ShellOutput`).

use agena_domain::text::{json_escaped_len, json_escaped_prefix_end, json_escaped_suffix_start};

/// Default timeout for a shell-tool process invocation.
pub const DEFAULT_SHELL_TIMEOUT_MS: u64 = 120_000;

const MAX_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_LINES: usize = 200;

/// Limit a shell result for model and presentation consumption.
pub fn truncate_shell_output(output: &str) -> (String, bool) {
    truncate_shell_output_budget(output, MAX_OUTPUT_BYTES)
}

/// Apply a requested preview budget before formatting, accounting for JSON
/// escaping and the omission notice. Disk capture is independent of preview.
pub fn truncate_shell_output_budget(output: &str, budget: usize) -> (String, bool) {
    truncate_shell_output_with_observed_bytes(output, budget, None)
}

/// Apply the preview budget to foreground output. When a stream was clipped
/// during capture, use the original byte count and disclose the earlier gap.
pub fn truncate_shell_output_with_observed_bytes(
    output: &str,
    budget: usize,
    observed_bytes: Option<usize>,
) -> (String, bool) {
    let budget = budget.clamp(384, MAX_OUTPUT_BYTES);
    let line_count = output.lines().count();
    let escaped_bytes = json_escaped_len(output);
    if observed_bytes.is_none() && escaped_bytes <= budget && line_count <= MAX_OUTPUT_LINES {
        return (output.to_owned(), false);
    }
    let marker = match observed_bytes {
        Some(bytes) => format!(
            "\n\n[output truncated: stream capture kept the beginning and end of oversized streams. Observed {bytes} bytes across stdout and stderr.]\n\n"
        ),
        None => format!(
            "\n\n[output truncated: preview keeps beginning and end of {line_count} lines / {} bytes. The output resource retains content independently of this preview.]\n\n",
            output.len(),
        ),
    };
    // Bound bytes before collecting lines: a multi-megabyte single line or
    // millions of empty lines must not allocate a full line index/copy.
    let content_budget = budget.saturating_sub(json_escaped_len(&marker));
    if escaped_bytes <= content_budget && line_count <= MAX_OUTPUT_LINES - 6 {
        return (format!("{output}{marker}"), true);
    }
    let half = content_budget / 2;
    let rows = (MAX_OUTPUT_LINES - 6) / 2;
    let head_end = json_escaped_prefix_end(output, half);
    let tail_start = json_escaped_suffix_start(output, half);
    let head = output[..head_end]
        .lines()
        .take(rows)
        .collect::<Vec<_>>()
        .join("\n");
    let mut tail = output[tail_start..]
        .lines()
        .rev()
        .take(rows)
        .collect::<Vec<_>>();
    tail.reverse();
    (format!("{head}{marker}{}", tail.join("\n")), true)
}

/// Build the platform-default shell command for one script expression.
///
/// Historical helper: it always runs `/bin/sh -lc` on POSIX systems. New code
/// resolves the user's own shell through `agena_process::shell` and builds argv
/// with [`ShellLaunchSpec`]; this remains for callers that need the fixed
/// platform default.
pub fn shell_command_for_platform(command: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![
            "cmd.exe".to_string(),
            "/d".to_string(),
            "/s".to_string(),
            "/c".to_string(),
            command.to_string(),
        ]
    } else {
        vec![
            "/bin/sh".to_string(),
            "-lc".to_string(),
            command.to_string(),
        ]
    }
}

/// Build the Windows PowerShell command for one script expression.
pub fn powershell_command_for_windows(command: &str) -> Vec<String> {
    vec![
        "powershell.exe".to_string(),
        "-NoLogo".to_string(),
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        command.to_string(),
    ]
}

/// Shell dialect whose command-line shape Agena builds.
///
/// The runtime resolves the concrete shell program (the user's login shell on
/// Unix, the configured command interpreter on Windows); this enum only records
/// which flag shape that program expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellDialect {
    Bash,
    Zsh,
    #[default]
    Sh,
    Powershell,
    Cmd,
}

impl ShellDialect {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Sh => "sh",
            Self::Powershell => "powershell",
            Self::Cmd => "cmd",
        }
    }

    /// True for dialects that read POSIX startup files and accept `-lc`/`-c`.
    pub const fn is_posix(self) -> bool {
        matches!(self, Self::Bash | Self::Zsh | Self::Sh)
    }

    /// Build the dialect-specific argv for one command string.
    ///
    /// `login` only distinguishes `-lc` from `-c`; PowerShell and Command Prompt
    /// keep their existing non-interactive flags, matching Agena's historical
    /// behavior for those dialects.
    pub fn argv(self, program: &str, command: &str, login: bool) -> Vec<String> {
        match self {
            Self::Bash | Self::Zsh | Self::Sh => vec![
                program.to_string(),
                if login { "-lc" } else { "-c" }.to_string(),
                command.to_string(),
            ],
            Self::Powershell => vec![
                program.to_string(),
                "-NoLogo".to_string(),
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                command.to_string(),
            ],
            Self::Cmd => vec![
                program.to_string(),
                "/d".to_string(),
                "/s".to_string(),
                "/c".to_string(),
                command.to_string(),
            ],
        }
    }
}

/// One resolved shell launch: program, dialect, login mode, and the replayable
/// startup preamble captured from the shell's own interactive startup.
///
/// The preamble is declaration-only shell source produced by the shell itself
/// (aliases and options). Agena never evaluates captured code; it replays those
/// declarations before the model's command so the command sees the same shell
/// state as the user's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellLaunchSpec {
    pub program: String,
    pub dialect: ShellDialect,
    pub login: bool,
    pub preamble: String,
    /// Where the program came from: `override`, `detected`, or `fallback`.
    pub source: String,
    /// Snapshot provenance for tool metadata: `disabled`, `used(...)`, or
    /// `fallback: ...`. Never contains captured values.
    pub snapshot: String,
}

impl ShellLaunchSpec {
    /// Tool-metadata projection: provenance only, never captured values.
    pub fn metadata(&self) -> Vec<(String, String)> {
        vec![
            ("shell".to_string(), self.dialect.name().to_string()),
            ("shell_program".to_string(), self.program.clone()),
            ("shell_source".to_string(), self.source.clone()),
            ("login_shell".to_string(), self.login.to_string()),
            ("shell_snapshot".to_string(), self.snapshot.clone()),
        ]
    }

    /// Command text with the startup preamble applied.
    pub fn script(&self, command: &str) -> String {
        if self.preamble.is_empty() {
            command.to_string()
        } else {
            format!("{}{command}", self.preamble)
        }
    }

    /// Full argv for one command string.
    pub fn argv(&self, command: &str) -> Vec<String> {
        self.dialect.argv(
            self.program.as_str(),
            self.script(command).as_str(),
            self.login,
        )
    }
}
