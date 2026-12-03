//! Bounded-memory line paging. The size of the whole file does not determine
//! whether a small page can be read; CPU/scan/output budgets remain explicit.
use super::*;
use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, SeekFrom},
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};
const MAX_SCAN_BYTES: usize = 256 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 64 * 1024;
const PREFIX_BYTES: usize = MAX_LINE_CHARS * 4 + 4;

/// Byte paging avoids clipping a giant JSON/log line to its first 2000 chars.
/// A page reads only its own range, preserving complete UTF-8 code points.
pub(super) fn read_bytes(
    executor: &ToolExecutor,
    input: &ReadToolInput,
    mut file: File,
    display_path: &str,
) -> Result<ToolPayloadExecution, ToolError> {
    executor.ensure_not_cancelled()?;
    let offset = input.byte_offset.unwrap_or(0);
    let limit = input.byte_limit.unwrap_or(8192) as usize;
    if !(4..=16384).contains(&limit) {
        return Err(ToolError::invalid_input("byte_limit must be 4–16384"));
    }
    let before = file.metadata()?;
    if offset > before.len() {
        return Err(ToolError::invalid_input(
            "byte_offset exceeds the file size",
        ));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(limit + 4);
    let read_limit = (limit as u64 + 4).min(before.len() - offset);
    (&mut file).take(read_limit).read_to_end(&mut bytes)?;
    executor.ensure_not_cancelled()?;
    let bytes_read = bytes.len() as u64;
    let reached_eof = bytes_read < read_limit || offset + bytes_read >= before.len();
    let skip = if offset > 0 {
        bytes
            .iter()
            .take(3)
            .take_while(|byte| **byte & 0xc0 == 0x80)
            .count()
    } else {
        0
    };
    let text = decode_byte_page(&bytes[skip..], limit, reached_eof)?;
    let end = skip + text.len();
    let next_offset = offset + end as u64;
    let next = (end < bytes.len() || !reached_eof).then_some(next_offset);
    let after = file.metadata()?;
    let changed = before.len() != after.len() || before.modified().ok() != after.modified().ok();
    let info = serde_json::json!({
        "unit": "bytes",
        "requested_byte_offset": offset,
        "byte_offset": offset + skip as u64,
        "returned_bytes": text.len(),
        "next_byte_offset": next,
        "source_bytes": before.len(),
        "source_changed": changed,
    });
    let mut preview = text.to_owned();
    if let Some(next) = next {
        preview.push_str(&format!(
            "\n[More bytes: continue fs.read with byte_offset={next}, byte_limit={limit}.]"
        ));
    }
    if changed {
        preview.push_str("\n[Source changed during the read; this range is a live sample.]");
    }
    let output = ToolPayloadOutput::Read {
        preview: Some(preview.clone()),
        truncated: next.is_some(),
        loaded_paths: vec![display_path.to_owned()],
        attachment: None,
        read_info: Some(info),
    };
    let mut view = ToolExecutionView::simple(
        format!("Read {display_path}"),
        format!("Byte range from {offset}"),
        preview,
    );
    view.metadata.insert("unit".into(), "bytes".into());
    view.metadata
        .insert("byte_offset".into(), offset.to_string());
    view.metadata.insert("byte_limit".into(), limit.to_string());
    Ok(ToolPayloadExecution::new(output, view))
}

fn decode_byte_page(bytes: &[u8], limit: usize, reached_eof: bool) -> Result<&str, ToolError> {
    match std::str::from_utf8(&bytes[..bytes.len().min(limit)]) {
        Ok(text) => return Ok(text),
        Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => {
            let (prefix, lookahead) = bytes.split_at(error.valid_up_to());
            // Read-ahead can reach EOF while the selected page ends inside a
            // scalar. In that case the next page must start with a full scalar.
            if !reached_eof
                || std::str::from_utf8(lookahead)
                    .err()
                    .is_none_or(|error| error.valid_up_to() > 0)
            {
                return Ok(std::str::from_utf8(prefix).expect("validated UTF-8 prefix"));
            }
        }
        Err(_) => {}
    }
    Err(ToolError::invalid_input(
        "selected byte range is not UTF-8; use attachment mode for binary content",
    ))
}

pub(super) struct Page {
    pub preview: String,
    pub returned: usize,
    pub next_offset: Option<usize>,
    pub next_byte_offset: Option<u64>,
    pub total_lines: Option<usize>,
    pub truncated_lines: bool,
    pub scanned_bytes: usize,
    pub checkpoint_line: Option<usize>,
    pub checkpoint_byte: Option<u64>,
    pub source_bytes: u64,
    pub modified_ns: Option<u128>,
}
#[derive(Clone, PartialEq, Eq)]
struct Revision {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: std::time::SystemTime,
}

impl Revision {
    fn from_metadata(metadata: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
            #[cfg(not(unix))]
            created: metadata.created().ok()?,
        })
    }
}

struct FileCheckpoints {
    path: PathBuf,
    revision: Revision,
    offsets: BTreeMap<usize, u64>,
}

static CHECKPOINTS: LazyLock<parking_lot::Mutex<VecDeque<FileCheckpoints>>> =
    LazyLock::new(|| parking_lot::Mutex::new(VecDeque::new()));

fn checkpoint(path: &Path, revision: &Revision, offset: usize) -> Option<(usize, u64)> {
    let checkpoints = CHECKPOINTS.lock();
    let file = checkpoints
        .iter()
        .find(|file| file.path == path && &file.revision == revision)?;
    file.offsets
        .range(..=offset)
        .next_back()
        .map(|(&line, &byte)| (line, byte))
}

fn save_checkpoint(path: &Path, revision: Revision, line: usize, byte: u64) {
    let mut checkpoints = CHECKPOINTS.lock();
    let mut file = checkpoints
        .iter()
        .position(|entry| entry.path == path)
        .and_then(|index| checkpoints.remove(index))
        .filter(|entry| entry.revision == revision)
        .unwrap_or_else(|| FileCheckpoints {
            path: path.to_owned(),
            revision,
            offsets: BTreeMap::new(),
        });
    file.offsets.insert(line, byte);
    if file.offsets.len() > 256 {
        file.offsets.pop_first();
    }
    checkpoints.push_front(file);
    checkpoints.truncate(64);
}

pub(super) fn read_page(
    file: File,
    path: &Path,
    offset: usize,
    limit: usize,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    use_line_checkpoints: bool,
) -> Result<Page, ToolError> {
    read_page_with_scan_limit(
        file,
        path,
        offset,
        limit,
        cancel,
        use_line_checkpoints,
        MAX_SCAN_BYTES,
    )
}

fn read_page_with_scan_limit(
    mut file: File,
    path: &Path,
    offset: usize,
    limit: usize,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    use_line_checkpoints: bool,
    scan_limit: usize,
) -> Result<Page, ToolError> {
    let before = file.metadata()?;
    let revision = Revision::from_metadata(&before);
    let (mut line, start_byte) = revision
        .as_ref()
        .filter(|_| use_line_checkpoints)
        .and_then(|revision| checkpoint(path, revision, offset))
        .unwrap_or((1, 0));
    file.seek(SeekFrom::Start(start_byte))?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut prefix = Vec::with_capacity(PREFIX_BYTES);
    let mut line_bytes = 0usize;
    let mut preview = String::new();
    let mut returned = 0usize;
    let mut scanned = 0usize;
    let mut clipped = false;
    let mut next_byte_offset = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    let (next, total, resume) = loop {
        if cancel.is_some_and(|token| token.is_cancelled()) {
            return Err(ToolError::Cancelled);
        }
        if Instant::now() >= deadline || scanned >= scan_limit {
            let complete_bytes = scanned - line_bytes;
            if !use_line_checkpoints {
                // A one-shot worker loses its cache on exit. Resume from
                // the last complete line boundary using a regular byte page.
                next_byte_offset = Some(start_byte + complete_bytes as u64);
                break (None, None, None);
            }
            if complete_bytes == 0 || revision.is_none() {
                return Err(ToolError::invalid_input(
                    "line scan reached the 256 MiB / 5 second limit without a reusable line boundary; use byte_offset",
                ));
            }
            break (
                Some(line.max(offset)),
                None,
                Some((line, start_byte + complete_bytes as u64)),
            );
        }
        let buffer = reader.fill_buf()?;
        let eof = buffer.is_empty();
        if eof && line_bytes == 0 {
            break (None, Some(line - 1), None);
        }
        let length = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|i| i + 1)
            .unwrap_or(buffer.len())
            .min(scan_limit - scanned);
        let complete = eof || buffer.get(length.wrapping_sub(1)) == Some(&b'\n');
        if line >= offset {
            prefix.extend_from_slice(&buffer[..length.min(PREFIX_BYTES - prefix.len())]);
        }
        scanned += length;
        line_bytes += length;
        reader.consume(length);
        if !complete {
            continue;
        }
        if line >= offset {
            let text = match std::str::from_utf8(&prefix) {
                Ok(text) => text,
                Err(error) if line_bytes > prefix.len() && error.error_len().is_none() => {
                    std::str::from_utf8(&prefix[..error.valid_up_to()])
                        .expect("verified UTF-8 prefix")
                }
                Err(_) => {
                    return Err(ToolError::invalid_input(
                        "selected file range is not UTF-8; use attachment mode for binary content",
                    ));
                }
            };
            let text = text
                .strip_suffix('\n')
                .unwrap_or(text)
                .strip_suffix('\r')
                .unwrap_or(text.strip_suffix('\n').unwrap_or(text));
            let shortened = truncate_line_chars(text);
            let line_clipped = line_bytes > prefix.len() || text.chars().count() > MAX_LINE_CHARS;
            let row = format!(
                "{line}: {shortened}{}",
                if line_bytes > prefix.len() && !shortened.ends_with('…') {
                    "…"
                } else {
                    ""
                }
            );
            if !preview.is_empty() && preview.len() + row.len() + 1 > MAX_PAGE_BYTES {
                break (
                    Some(line),
                    None,
                    Some((line, start_byte + (scanned - line_bytes) as u64)),
                );
            }
            if !preview.is_empty() {
                preview.push('\n');
            }
            preview.push_str(&row);
            returned += 1;
            clipped |= line_clipped;
            if returned >= limit.min(2000) {
                let more = !reader.fill_buf()?.is_empty();
                break (
                    more.then_some(line + 1),
                    (!more).then_some(line),
                    more.then_some((line + 1, start_byte + scanned as u64)),
                );
            }
        }
        line += 1;
        line_bytes = 0;
        prefix.clear();
        if eof {
            break (None, Some(line - 1), None);
        }
    };
    if returned == 0 && total.is_some_and(|count| count > 0 && offset > count) {
        return Err(ToolError::invalid_input(format!(
            "read offset {offset} exceeds file line count {}",
            total.unwrap()
        )));
    }
    let after = reader.get_ref().metadata()?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || revision != Revision::from_metadata(&after)
    {
        return Err(ToolError::invalid_input(
            "file changed during read; retry for a consistent page",
        ));
    }
    if use_line_checkpoints && let (Some(revision), Some((line, byte))) = (revision, resume) {
        save_checkpoint(path, revision, line, byte);
    }
    if let Some(next) = next_byte_offset {
        preview.push_str(&format!(
            "\n[Line scan reached its budget. Continue fs.read with byte_offset={next}; omit offset and limit.]"
        ));
    } else if let Some(next) = next {
        if returned == 0 {
            preview.push_str(&format!(
                "[Line scan paused before offset={next}. Repeat fs.read with offset={next} to continue scanning from the saved checkpoint.]"
            ));
        } else {
            preview.push_str(&format!(
                "\n[More content: continue fs.read with offset={next}.]"
            ));
        }
    }
    if clipped {
        preview.push_str(
            "\n[Long lines were shortened in this preview; this is not the complete byte content.]",
        );
    }
    Ok(Page {
        preview,
        returned,
        next_offset: next,
        next_byte_offset,
        total_lines: total,
        truncated_lines: clipped,
        scanned_bytes: scanned,
        checkpoint_line: resume.map(|(line, _)| line),
        checkpoint_byte: resume.map(|(_, byte)| byte),
        source_bytes: before.len(),
        modified_ns: before
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_checkpoints_advance_pages_and_are_scoped_to_the_source_revision() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("page.txt");
        let contents = (1..=300)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        std::fs::write(&path, &contents).unwrap();
        let read = |offset, limit| {
            read_page(File::open(&path).unwrap(), &path, offset, limit, None, true).unwrap()
        };
        let first = read(1, 100);
        assert_eq!(first.next_offset, Some(101));
        assert_eq!(first.checkpoint_line, Some(101));
        let second = read(101, 10);
        assert!(second.preview.starts_with("101: line 101"));
        assert!(second.scanned_bytes < first.scanned_bytes);
        std::fs::write(&path, format!("new first line\n{contents}")).unwrap();
        let changed = read(101, 10);
        assert!(changed.preview.starts_with("101: line 100"));
        assert!(changed.scanned_bytes > first.scanned_bytes);
    }

    #[test]
    fn one_shot_line_scan_budget_returns_a_byte_continuation() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("page.txt");
        std::fs::write(&path, "line one\nline two\nline three\n").unwrap();
        let scan = |offset, budget| {
            read_page_with_scan_limit(
                File::open(&path).unwrap(),
                &path,
                offset,
                1,
                None,
                false,
                budget,
            )
            .unwrap()
        };
        let page = scan(3, 12);
        assert_eq!(page.returned, 0);
        assert_eq!(page.next_offset, None);
        assert_eq!(page.checkpoint_byte, None);
        assert_eq!(page.next_byte_offset, Some(9));
        assert!(page.preview.contains("byte_offset=9"));
        assert_eq!(scan(3, 4).next_byte_offset, Some(0));

        let executor = ToolExecutor::new(
            fixture.path(),
            crate::authorization::ExecutionPrincipal::new(
                crate::permission::PermissionPolicy::allow_all(),
                crate::permission::ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        );
        let input = serde_json::from_value(serde_json::json!({
            "file_path": path, "byte_offset": page.next_byte_offset, "byte_limit": 32
        }))
        .unwrap();
        let bytes = read_bytes(&executor, &input, File::open(&path).unwrap(), "page.txt").unwrap();
        assert_eq!(bytes.view.output_text, "line two\nline three\n");
    }

    #[test]
    fn byte_page_rejects_an_incomplete_utf8_sequence_at_eof() {
        for bytes in [b"a\xf0\x9f".as_slice(), b"abc\xf0\x9f", b"\xf0\x9f"] {
            let error = decode_byte_page(bytes, 4, true).unwrap_err();
            assert!(matches!(error, ToolError::InvalidInput { .. }));
            assert!(
                error
                    .to_string()
                    .contains("selected byte range is not UTF-8")
            );
        }
    }

    #[test]
    fn byte_page_can_stop_before_a_complete_scalar_in_the_read_ahead() {
        let bytes = "abc🙂".as_bytes();
        let first = decode_byte_page(bytes, 4, true).unwrap();
        assert_eq!(first, "abc");
        assert_eq!(
            decode_byte_page(&bytes[first.len()..], 4, true).unwrap(),
            "🙂"
        );
    }
}
