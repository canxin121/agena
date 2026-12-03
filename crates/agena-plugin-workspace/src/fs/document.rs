mod source;

use super::*;
use agena_process::sandbox::{SandboxPolicy, wrap_tokio_command};
use regex::{Regex, RegexBuilder};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::OnceCell,
    time::{Instant, timeout_at},
};

const MAX_SOURCE: usize = 32 * 1024 * 1024;
const MAX_CONVERTED: usize = 2 * 1024 * 1024;
const MAX_RECORDS: usize = 128 * 1024;
const MAX_LINE_BYTES: usize = 4096;
const CACHE_ENTRIES: usize = 8;
const DEADLINE: Duration = Duration::from_secs(30);
static EXTRACTIONS: Mutex<ExtractionCache> = Mutex::new(ExtractionCache(VecDeque::new()));
static CONVERTERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Backend {
    #[default]
    Auto,
    Pdftotext,
    Markitdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
#[input(non_empty_if_present("pattern"))]
pub(super) struct DocumentInput {
    /// Local PDF or Office document to extract.
    #[arg(trim, non_empty)]
    pub(super) path: String,
    /// Base folder for a relative path. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) folder: Option<String>,
    /// Text extraction backend. Auto selects a converter for the file format.
    #[serde(default)]
    backend: Backend,
    /// Restrict the result to matching extracted lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    pattern: Option<String>,
    /// Treat the pattern as literal text. Set false to use a regular expression.
    #[serde(default = "default_true")]
    fixed_strings: bool,
    /// Match the search pattern without regard to case.
    #[serde(default)]
    ignore_case: bool,
    /// Start at this one-based line in the extracted text.
    #[serde(default = "one")]
    #[arg(minimum = 1)]
    start_line: usize,
    /// Zero-based UTF-8 byte position within start_line. Use next_position to resume.
    #[serde(default)]
    start_byte: usize,
    /// Maximum number of extracted or matching lines to return.
    #[serde(default = "hundred")]
    #[arg(minimum = 1, maximum = 500)]
    max_lines: usize,
}
const fn one() -> usize {
    1
}
const fn hundred() -> usize {
    100
}

struct Source {
    directory: tempfile::TempDir,
    path: PathBuf,
    extension: String,
    sha256: String,
}

fn prepare(authorized_path: &Path, deadline: Instant) -> SdkResult<Source> {
    let path = authorized_path;
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "pdf" | "docx" | "pptx" | "xlsx") {
        return Err(PluginError::invalid_params(
            "document format must be pdf, docx, pptx or xlsx",
        ));
    }
    check_deadline(deadline)?;
    agena_process::sandbox::validate_resource_paths(&[path.to_owned()]).map_err(fs_error)?;
    let directory = tempfile::Builder::new()
        .prefix("agena-media-worker-document-")
        .tempdir()
        .map_err(fs_error)?;
    let target = directory.path().join(format!("source.{extension}"));
    let mut copy = std::fs::File::create_new(&target).map_err(fs_error)?;
    let sha256 = source::copy(path, &mut copy, deadline)?;
    Ok(Source {
        directory,
        path: target,
        extension,
        sha256,
    })
}

fn matcher(input: &DocumentInput) -> SdkResult<Option<Regex>> {
    if input.start_line == 0 || !(1..=500).contains(&input.max_lines) {
        return Err(PluginError::invalid_params(
            "start_line must be positive and max_lines must be 1–500",
        ));
    }
    input
        .pattern
        .as_ref()
        .map(|pattern| {
            if pattern.is_empty() || pattern.len() > 4096 {
                return Err(PluginError::invalid_params(
                    "pattern must contain 1–4096 bytes",
                ));
            }
            RegexBuilder::new(&if input.fixed_strings {
                regex::escape(pattern)
            } else {
                pattern.clone()
            })
            .case_insensitive(input.ignore_case)
            .size_limit(1024 * 1024)
            .build()
            .map_err(|error| PluginError::invalid_params_error(&error))
        })
        .transpose()
}

#[derive(Clone, PartialEq, Eq)]
struct Converter {
    backend: &'static str,
    executable: PathBuf,
    format: String,
    sandbox_enabled: bool,
    executable_revision: Option<(std::time::SystemTime, u64)>,
}

fn select_converter(
    workspace: &Path,
    source: &Source,
    backend: Backend,
    sandbox_enabled: bool,
) -> SdkResult<Converter> {
    let path = std::env::var_os("PATH");
    let poppler = || which::which_in("pdftotext", path.as_ref(), workspace).ok();
    let pdftotext = match backend {
        Backend::Pdftotext if source.extension != "pdf" => {
            return Err(PluginError::invalid_params(
                "pdftotext only supports PDF files",
            ));
        }
        Backend::Pdftotext => Some(poppler().ok_or_else(|| {
            PluginError::invalid_params(
                "pdftotext is unavailable in the host PATH; install Poppler or choose MarkItDown",
            )
        })?),
        Backend::Auto if source.extension == "pdf" => poppler(),
        _ => None,
    };
    let (backend, executable) = if let Some(executable) = pdftotext {
        ("pdftotext", executable)
    } else {
        let python = std::env::var_os("AGENA_DOCUMENT_PYTHON").unwrap_or_else(|| {
            if cfg!(windows) {
                "python".into()
            } else {
                "python3".into()
            }
        });
        let executable = which::which_in(python, path.as_ref(), workspace).map_err(|_| PluginError::invalid_params("document Python interpreter not found; set AGENA_DOCUMENT_PYTHON to an environment containing MarkItDown"))?;
        ("markitdown", executable)
    };
    let executable_revision = std::fs::metadata(&executable)
        .ok()
        .and_then(|metadata| Some((metadata.modified().ok()?, metadata.len())));
    Ok(Converter {
        backend,
        executable,
        format: source.extension.clone(),
        sandbox_enabled,
        executable_revision,
    })
}

fn command(
    source: &Source,
    converter: &Converter,
    remaining: Duration,
) -> SdkResult<tokio::process::Command> {
    let mut command = tokio::process::Command::new(&converter.executable);
    if converter.backend == "pdftotext" {
        command
            .args(["-layout", "-enc", "UTF-8"])
            .arg(&source.path)
            .arg("-");
    } else {
        command
            .args([
                "-I",
                "-X",
                "utf8",
                "-c",
                include_str!("document/convert.py"),
            ])
            .arg(&source.path)
            .arg(&source.extension);
    }
    command
        .current_dir(source.directory.path())
        .env("PYTHONIOENCODING", "utf-8")
        .env("NO_COLOR", "1");
    // Conversion only needs the bounded copy prepared above. MXC supplies a
    // private writable home/cache/temp directory and denies network access.
    // The original document and the surrounding project are not exposed.
    let policy = SandboxPolicy {
        disabled: !converter.sandbox_enabled,
        private_paths: vec![source.directory.path().to_path_buf()],
        readonly_paths: vec![source.directory.path().to_path_buf()],
        timeout_ms: Some((remaining.as_millis() as u64).max(1)),
        ..Default::default()
    };
    wrap_tokio_command(&mut command, &policy).map_err(fs_error)?;
    command.stdin(std::process::Stdio::null());
    Ok(command)
}

struct Extraction {
    text: String,
    warnings: String,
}

#[derive(Clone, PartialEq, Eq)]
struct ExtractionKey {
    sha256: String,
    converter: Converter,
}

type ExtractionSlot = Arc<OnceCell<Arc<Extraction>>>;
struct ExtractionCache(VecDeque<(ExtractionKey, ExtractionSlot)>);

impl ExtractionCache {
    fn entry(&mut self, key: &ExtractionKey) -> ExtractionSlot {
        let entry = self
            .0
            .iter()
            .position(|(entry, _)| entry == key)
            .and_then(|position| self.0.remove(position))
            .unwrap_or_else(|| (key.clone(), Arc::default()));
        let slot = entry.1.clone();
        self.0.push_front(entry);
        self.0.truncate(CACHE_ENTRIES);
        slot
    }
}

fn document_timeout() -> PluginError {
    PluginError::timeout_with_public_detail(
        "document extraction exceeded its deadline",
        "Document extraction exceeded its 30-second deadline.",
    )
}

fn check_deadline(deadline: Instant) -> SdkResult<()> {
    remaining_time(deadline).map(|_| ())
}

fn remaining_time(deadline: Instant) -> SdkResult<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(document_timeout)
}

pub(super) async fn invoke(
    workspace: &Path,
    input: DocumentInput,
    authorized_path: PathBuf,
) -> SdkResult<ToolInvokeOutput> {
    let deadline = Instant::now() + DEADLINE;
    timeout_at(
        deadline,
        extract(workspace, input, authorized_path, deadline),
    )
    .await
    .map_err(|_| document_timeout())?
}

async fn extract(
    workspace: &Path,
    input: DocumentInput,
    authorized_path: PathBuf,
    deadline: Instant,
) -> SdkResult<ToolInvokeOutput> {
    let _permit = CONVERTERS
        .acquire()
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    let root = workspace.to_owned();
    let sandbox_enabled = agena_plugin_support::sandbox_operations::enabled();
    // Only authorized bytes are staged, even on a cache hit. Hashing the copy
    // binds the cached extraction to the exact bytes a converter would read.
    let (input, regex, source, key) = run_fs_blocking(move || {
        check_deadline(deadline)?;
        let regex = matcher(&input)?;
        let source = prepare(&authorized_path, deadline)?;
        let converter = select_converter(&root, &source, input.backend, sandbox_enabled)?;
        let key = ExtractionKey {
            sha256: source.sha256.clone(),
            converter,
        };
        Ok((input, regex, source, key))
    })
    .await?;
    let backend = key.converter.backend;
    let extraction = extract_text(&EXTRACTIONS, &source, key, deadline).await?;
    let format = source.extension;
    let sha256 = source.sha256;
    run_fs_blocking(move || {
        let projection = project(&extraction.text, regex.as_ref(), &input, deadline)?;
        render(projection, &extraction, input.path, backend, format, sha256)
    })
    .await
}

async fn extract_text(
    cache: &Mutex<ExtractionCache>,
    source: &Source,
    key: ExtractionKey,
    deadline: Instant,
) -> SdkResult<Arc<Extraction>> {
    let slot = cache.lock().map_err(PluginError::internal)?.entry(&key);
    let extraction = slot
        .get_or_try_init(|| async {
            let backend = key.converter.backend;
            let remaining = remaining_time(deadline)?;
            let command = command(source, &key.converter, remaining)?;
            let result = agena_process::output(command, remaining_time(deadline)?, MAX_CONVERTED)
                .await
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::TimedOut {
                        document_timeout()
                    } else {
                        fs_error(error)
                    }
                })?;
            let warnings = String::from_utf8_lossy(&result.stderr)
                .chars()
                .take(4096)
                .collect::<String>();
            if !result.status.success() {
                return Err(PluginError::invalid_params(format!(
                    "{backend} conversion failed (exit {:?}): {warnings}",
                    result.status.code()
                )));
            }
            let text = String::from_utf8(result.stdout).map_err(|_| {
                PluginError::invalid_params("document converter returned non-UTF-8 output")
            })?;
            Ok(Arc::new(Extraction { text, warnings }))
        })
        .await?;
    Ok(extraction.clone())
}

fn render(
    projection: Projection,
    extraction: &Extraction,
    path: String,
    backend: &str,
    format: String,
    sha256: String,
) -> SdkResult<ToolInvokeOutput> {
    let empty = extraction.text.trim().is_empty();
    let mut body = String::new();
    if empty {
        body.push_str("No text was extracted. A scanned PDF may require OCR.");
    } else if projection.lines.is_empty() {
        body.push_str("No extracted lines matched in the requested range.");
    } else {
        for row in &projection.lines {
            let _ = writeln!(
                body,
                "{}: {}{}{}",
                row.line,
                if row.start_byte > 0 { "…" } else { "" },
                row.text,
                if row.next_byte.is_some() { "…" } else { "" }
            );
        }
    }
    if let Some(next) = &projection.next_position {
        let _ = write!(
            body,
            "\nContinue with start_line={} and start_byte={}.",
            next.start_line, next.start_byte
        );
    }
    if !extraction.warnings.is_empty() {
        let _ = write!(body, "\nConverter warnings: {}", extraction.warnings);
    }
    Ok(ToolInvokeOutput::from_parts(
        format!("Read document · {path}"),
        format!("{} extracted lines · {backend}", projection.total_lines),
        body,
        Some(serde_json::json!({
            "path":path,"backend":backend,"format":format,"source_sha256":sha256,
            "total_lines":projection.total_lines,"matching_lines":projection.matching_lines,
            "lines":projection.lines,"truncated":projection.truncated,
            "next_position":projection.next_position,"conversion_complete":true,
            "warnings":extraction.warnings,"empty":empty
        })),
        Default::default(),
        Vec::new(),
    ))
}

#[derive(Serialize)]
struct Line {
    line: usize,
    text: String,
    text_truncated: bool,
    start_byte: usize,
    next_byte: Option<usize>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Position {
    start_line: usize,
    start_byte: usize,
}

#[derive(Default)]
struct Projection {
    lines: Vec<Line>,
    total_lines: usize,
    matching_lines: usize,
    truncated: bool,
    next_position: Option<Position>,
}

fn project(
    text: &str,
    regex: Option<&Regex>,
    input: &DocumentInput,
    deadline: Instant,
) -> SdkResult<Projection> {
    let mut out = Projection::default();
    let mut bytes = 0;
    for (index, text) in text.lines().enumerate() {
        check_deadline(deadline)?;
        let line_number = index + 1;
        out.total_lines = line_number;
        if line_number < input.start_line {
            continue;
        }
        let offset = if line_number == input.start_line {
            input.start_byte
        } else {
            0
        };
        if !text.is_char_boundary(offset) {
            return Err(PluginError::invalid_params(
                "start_byte must be a UTF-8 boundary within start_line",
            ));
        }
        if offset != 0 && offset == text.len() {
            continue;
        }
        let matched = regex.and_then(|regex| regex.find(text));
        if regex.is_some() && matched.is_none() {
            continue;
        }
        out.matching_lines += 1;
        if out.next_position.is_some() {
            continue;
        }
        let resume = Position {
            start_line: line_number,
            start_byte: offset,
        };
        if out.lines.len() == input.max_lines {
            out.next_position = Some(resume);
            out.truncated = true;
            continue;
        }
        let start = match matched {
            Some(matched) if offset == 0 && text.len() > MAX_LINE_BYTES => {
                let context = MAX_LINE_BYTES.saturating_sub(matched.len()) / 2;
                let start = matched
                    .start()
                    .saturating_sub(context)
                    .min(text.len() - MAX_LINE_BYTES);
                text.ceil_char_boundary(start)
            }
            _ => offset,
        };
        let end = text.floor_char_boundary((start + MAX_LINE_BYTES).min(text.len()));
        let next_byte = (end < text.len()).then_some(end);
        let row = Line {
            line: line_number,
            text: text[start..end].to_owned(),
            text_truncated: start > 0 || next_byte.is_some(),
            start_byte: start,
            next_byte,
        };
        let size = serde_json::to_vec(&row)
            .expect("document line serializes")
            .len()
            + 1;
        if bytes + size > MAX_RECORDS {
            out.next_position = Some(resume);
            out.truncated = true;
            continue;
        }
        if let Some(start_byte) = next_byte {
            out.next_position = Some(Position {
                start_line: line_number,
                start_byte,
            });
        }
        bytes += size;
        out.truncated |= row.text_truncated;
        out.lines.push(row);
    }
    if input.start_byte > 0 && input.start_line > out.total_lines {
        return Err(PluginError::invalid_params(
            "start_byte requires an existing start_line",
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_prepare_copies_the_approved_revision() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let input = root.join("source.PDF");
        let bytes = b"%PDF-1.7\napproved document bytes";
        std::fs::write(&input, bytes).unwrap();
        let source = prepare(&input, Instant::now() + DEADLINE).unwrap();
        assert_eq!(source.extension, "pdf");
        assert_eq!(source.sha256, sha256_bytes(bytes));
        assert_eq!(std::fs::read(&source.path).unwrap(), bytes);
        assert!(
            source
                .directory
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("agena-media-worker-document-")
        );
        std::fs::write(input, b"changed original").unwrap();
        assert_eq!(std::fs::read(source.path).unwrap(), bytes);
    }

    #[test]
    fn document_prepare_keeps_the_source_size_bound() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let input = root.join("large.pdf");
        std::fs::File::create(&input)
            .unwrap()
            .set_len(MAX_SOURCE as u64 + 1)
            .unwrap();
        assert!(prepare(&input, Instant::now() + DEADLINE).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn document_prepare_does_not_resolve_a_replacement_link_after_approval() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let input = root.join("approved.pdf");
        let outside = root.join("private.pdf");
        std::fs::write(&input, b"approved document").unwrap();
        std::fs::write(&outside, b"private document").unwrap();
        let approved = std::fs::canonicalize(&input).unwrap();
        std::fs::remove_file(&input).unwrap();
        symlink(&outside, &input).unwrap();
        assert!(prepare(&approved, Instant::now() + DEADLINE).is_err());
        assert_eq!(std::fs::read(outside).unwrap(), b"private document");
    }

    #[test]
    fn long_lines_resume_at_utf8_boundaries_and_search_centers_late_matches() {
        let text = format!(
            "{} late-needle {}\nnext",
            "界".repeat(2500),
            "界".repeat(2500)
        );
        let deadline = Instant::now() + DEADLINE;
        let mut input =
            DocumentInput::parse_input(serde_json::json!({"path":"fixture.pdf","max_lines":5}))
                .unwrap();
        let first = project(&text, None, &input, deadline).unwrap();
        let first_line = &first.lines[0];
        assert_eq!(first_line.text.len(), 4095);
        assert_eq!(
            first.next_position,
            Some(Position {
                start_line: 1,
                start_byte: 4095
            })
        );
        input.start_byte = first.next_position.unwrap().start_byte;
        let second = project(&text, None, &input, deadline).unwrap();
        assert_eq!(
            second.lines[0].text,
            text[4095..text.floor_char_boundary(4095 + MAX_LINE_BYTES)]
        );
        assert_eq!(second.lines[0].start_byte, 4095);

        input.start_byte = 0;
        input.pattern = Some("late-needle".into());
        let regex = matcher(&input).unwrap();
        let found = project(&text, regex.as_ref(), &input, deadline).unwrap();
        assert_eq!(found.matching_lines, 1);
        assert!(found.lines[0].start_byte > 0);
        assert!(found.lines[0].text.contains("late-needle"));
        let resume_at = found.next_position.unwrap();
        input.start_byte = resume_at.start_byte;
        let resumed = project(&text, regex.as_ref(), &input, deadline).unwrap();
        assert_eq!(resumed.lines[0].start_byte, resume_at.start_byte);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn extraction_cache_reuses_the_converter_result_for_the_same_authorized_bytes() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().canonicalize().unwrap().join("fixture.pdf");
        let executable = input.with_extension("sh");
        let count_file = input.with_extension("calls");
        std::fs::write(&input, "%PDF fixture 1").unwrap();
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf 'converted line\\n'\nprintf x >> '{}'\n",
                count_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let converter = Converter {
            executable,
            backend: "pdftotext",
            format: "pdf".into(),
            sandbox_enabled: false,
            executable_revision: None,
        };
        let cache = Mutex::new(ExtractionCache(VecDeque::new()));
        let deadline = Instant::now() + DEADLINE;
        for expected in [1, 1, 2] {
            if expected == 2 {
                std::fs::write(&input, "%PDF fixture 2").unwrap();
            }
            let source = prepare(&input, deadline).unwrap();
            let key = ExtractionKey {
                sha256: source.sha256.clone(),
                converter: converter.clone(),
            };
            let extraction = extract_text(&cache, &source, key, deadline).await.unwrap();
            assert_eq!(extraction.text, "converted line\n");
            assert_eq!(std::fs::metadata(&count_file).unwrap().len(), expected);
        }
        for n in 0..(CACHE_ENTRIES * 2) {
            let key = ExtractionKey {
                sha256: n.to_string(),
                converter: converter.clone(),
            };
            cache.lock().unwrap().entry(&key);
        }
        assert_eq!(cache.lock().unwrap().0.len(), CACHE_ENTRIES);
    }
}
