use std::io::{self, Write};

use agena_domain::text::{MarkerPlacement, truncate_utf8_with_marker};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) fn excerpt(text: &str, limit: usize) -> String {
    truncate_utf8_with_marker(text, limit, "…", MarkerPlacement::InsideBudget).text
}

pub(super) fn push_excerpt(output: &mut String, text: &str, limit: usize) {
    let remaining = limit.saturating_sub(output.len());
    if text.len() <= remaining {
        output.push_str(text);
    } else {
        output.push_str(&excerpt(text, remaining));
    }
}

struct LimitedWriter<W> {
    inner: W,
    remaining: usize,
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 && !bytes.is_empty() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let written = self
            .inner
            .write(&bytes[..bytes.len().min(self.remaining)])?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn json_size(
    value: &(impl Serialize + ?Sized),
    limit: usize,
) -> serde_json::Result<Option<usize>> {
    let mut writer = LimitedWriter {
        inner: io::sink(),
        remaining: limit,
    };
    match serde_json::to_writer(&mut writer, value) {
        Ok(()) => Ok(Some(limit - writer.remaining)),
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn json_preview(value: &impl Serialize, limit: usize) -> String {
    let mut writer = LimitedWriter {
        inner: Vec::new(),
        remaining: limit,
    };
    let result = serde_json::to_writer(&mut writer, value);
    match result {
        Ok(()) => String::from_utf8_lossy(&writer.inner).into_owned(),
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => {
            let marker = agena_domain::text::truncate_utf8_prefix("…", limit).text;
            let end = limit - marker.len();
            let (text, _) = agena_domain::text::truncate_lossy_utf8_prefix(&writer.inner, end);
            format!("{text}{marker}")
        }
        Err(_) => String::new(),
    }
}

pub(super) fn json_digest(value: &(impl Serialize + ?Sized)) -> serde_json::Result<[u8; 32]> {
    struct HashWriter(Sha256);

    impl Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.0.finalize().into())
}
