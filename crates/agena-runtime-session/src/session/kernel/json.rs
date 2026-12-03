use serde::Serialize;
use std::io::{self, Write};

/// Cap serialization before the underlying writer copies or retains any bytes.
pub(crate) fn write(
    writer: impl Write,
    value: &impl Serialize,
    limit: usize,
) -> serde_json::Result<usize> {
    struct Capped<W> {
        writer: W,
        remaining: usize,
    }

    impl<W: Write> Write for Capped<W> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.remaining {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let written = self.writer.write(bytes)?;
            self.remaining -= written;
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.writer.flush()
        }
    }

    let mut capped = Capped {
        writer,
        remaining: limit,
    };
    serde_json::to_writer(&mut capped, value)?;
    Ok(limit - capped.remaining)
}

pub(crate) fn size(value: &impl Serialize, limit: usize) -> serde_json::Result<usize> {
    write(io::sink(), value, limit)
}

pub(crate) fn encode(value: &impl Serialize, limit: usize) -> serde_json::Result<String> {
    let mut bytes = Vec::new();
    write(&mut bytes, value, limit)?;
    Ok(String::from_utf8(bytes).expect("serde_json writes UTF-8"))
}
