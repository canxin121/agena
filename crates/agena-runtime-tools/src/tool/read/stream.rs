//! Bounded-memory line paging. The size of the whole file does not determine
//! whether a small page can be read; CPU/scan/output budgets remain explicit.
use super::*;
use std::{
    io::BufRead,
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
    path: &std::path::Path,
    display_path: &str,
) -> Result<ToolPayloadExecution, ToolError> {
    use std::io::{Seek, SeekFrom};
    executor.ensure_not_cancelled()?;
    let offset = input.byte_offset.unwrap_or(0);
    let limit = input.byte_limit.unwrap_or(8192) as usize;
    if !(4..=16384).contains(&limit) {
        return Err(ToolError::invalid_input("byte_limit must be 4–16384"));
    }
    let mut file = agena_tool::file_io::open_regular_file(path)?;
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
    pub total_lines: Option<usize>,
    pub truncated_lines: bool,
    pub scanned_bytes: usize,
    pub source_bytes: u64,
    pub modified_ns: Option<u128>,
}
pub(super) fn read_page(
    path: &std::path::Path,
    offset: usize,
    limit: usize,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Page, ToolError> {
    let file = agena_tool::file_io::open_regular_file(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(ToolError::invalid_input(
            "read target must be a regular file",
        ));
    }
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut prefix = Vec::with_capacity(PREFIX_BYTES);
    let mut line = 1usize;
    let mut line_bytes = 0usize;
    let mut preview = String::new();
    let mut returned = 0usize;
    let mut scanned = 0usize;
    let mut clipped = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    let (next, total) = loop {
        if cancel.is_some_and(|token| token.is_cancelled()) {
            return Err(ToolError::Cancelled);
        }
        if Instant::now() >= deadline || scanned >= MAX_SCAN_BYTES {
            return Err(ToolError::invalid_input(
                "requested line range exceeds the 256 MiB / 5 second scan budget; narrow the range or use a byte-oriented tool",
            ));
        }
        let buffer = reader.fill_buf()?;
        let eof = buffer.is_empty();
        if eof && line_bytes == 0 {
            break (None, Some(line - 1));
        }
        let length = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|i| i + 1)
            .unwrap_or(buffer.len())
            .min(MAX_SCAN_BYTES - scanned);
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
                break (Some(line), None);
            }
            if !preview.is_empty() {
                preview.push('\n');
            }
            preview.push_str(&row);
            returned += 1;
            clipped |= line_clipped;
            if returned >= limit.min(2000) {
                let more = !reader.fill_buf()?.is_empty();
                break (more.then_some(line + 1), (!more).then_some(line));
            }
        }
        line += 1;
        line_bytes = 0;
        prefix.clear();
        if eof {
            break (None, Some(line - 1));
        }
    };
    if returned == 0 && total.is_some_and(|count| count > 0 && offset > count) {
        return Err(ToolError::invalid_input(format!(
            "read offset {offset} exceeds file line count {}",
            total.unwrap()
        )));
    }
    let after = reader.get_ref().metadata()?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(ToolError::invalid_input(
            "file changed during read; retry for a consistent page",
        ));
    }
    if let Some(next) = next {
        preview.push_str(&format!(
            "\n[More content: continue fs.read with offset={next}.]"
        ));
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
        total_lines: total,
        truncated_lines: clipped,
        scanned_bytes: scanned,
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
