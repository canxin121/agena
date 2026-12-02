//! Drain an async stream while bounding the data retained for display.

use std::collections::VecDeque;
use std::io;

use agena_domain::text::Utf8StreamDecoder;
use tokio::io::{AsyncRead, AsyncReadExt};

const READ_CHUNK_BYTES: usize = 16 * 1024;

/// The retained beginning of a stream after draining it to EOF.
#[derive(Debug, PartialEq, Eq)]
pub struct StreamCapture {
    pub bytes: Vec<u8>,
    /// Bytes read from the stream, saturating at `usize::MAX`.
    pub observed_bytes: usize,
    pub truncated: bool,
}

/// The retained beginning and end of a stream, in stream order.
#[derive(Debug, PartialEq, Eq)]
pub struct HeadTailCapture {
    pub head: Vec<u8>,
    pub tail: Vec<u8>,
    /// Bytes read from the stream, saturating at `usize::MAX`.
    pub observed_bytes: usize,
    pub truncated: bool,
}

impl HeadTailCapture {
    /// Decode as one stream if complete. If truncated, join the head and tail
    /// with `marker`, dropping partial scalars on either side of the gap.
    /// The marker and lossy replacements may expand the rendered byte length.
    pub fn into_utf8_lossy_with_marker(self, marker: &str) -> String {
        let mut decoder = Utf8StreamDecoder::new();
        let mut text = decoder.push(&self.head);
        if self.truncated {
            // Drop any pending head bytes and skip at most one partial scalar
            // at the start of the tail. Decode the remainder through EOF.
            let start = self
                .tail
                .iter()
                .take(3)
                .take_while(|&&byte| byte & 0xc0 == 0x80)
                .count();
            text.push_str(marker);
            text.push_str(&String::from_utf8_lossy(&self.tail[start..]));
        } else {
            text.push_str(&decoder.push(&self.tail));
            text.push_str(&decoder.finish());
        }
        text
    }
}

/// Retain up to `max_bytes` from the start of the stream and drain it to EOF,
/// including when the capture budget is zero.
pub async fn read_stream_head<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> io::Result<StreamCapture> {
    let mut bytes = Vec::new();
    let observed_bytes = drain(reader, |chunk| {
        let keep = chunk.len().min(max_bytes - bytes.len());
        bytes.extend_from_slice(&chunk[..keep]);
    })
    .await?;
    Ok(StreamCapture {
        truncated: observed_bytes > bytes.len(),
        bytes,
        observed_bytes,
    })
}

/// Drain to EOF, retaining the first `max_bytes / 2` bytes and up to the
/// remaining budget from the end. The two slices never overlap.
pub async fn read_stream_head_tail<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> io::Result<HeadTailCapture> {
    let head_limit = max_bytes / 2;
    let tail_limit = max_bytes - head_limit;
    let mut head = Vec::new();
    let mut tail = VecDeque::new();
    let observed_bytes = drain(reader, |chunk| {
        let keep = chunk.len().min(head_limit - head.len());
        head.extend_from_slice(&chunk[..keep]);
        let chunk = &chunk[keep..];
        let chunk = &chunk[chunk.len().saturating_sub(tail_limit)..];
        let discard = chunk.len().saturating_sub(tail_limit - tail.len());
        drop(tail.drain(..discard));
        tail.extend(chunk.iter().copied());
    })
    .await?;
    Ok(HeadTailCapture {
        truncated: observed_bytes > head.len() + tail.len(),
        head,
        tail: tail.into(),
        observed_bytes,
    })
}

/// Part of a decoded line, with the line ending removed.
#[derive(Debug, PartialEq, Eq)]
pub struct Utf8Segment {
    pub text: String,
    /// A previous segment belongs to this line.
    pub continuation: bool,
    /// Another segment follows on this line.
    pub continues: bool,
}

/// Drain a stream into lossy UTF-8 line segments. Line endings (`\n` and
/// `\r\n`) are removed, and a blank line emits one empty segment.
///
/// `max_segment_bytes` bounds decoded segment text. A scalar wider than a
/// budget below four bytes is emitted on its own so every scalar is preserved
/// and draining can continue. A full segment is held until the next scalar or
/// EOF so its continuation flag also works at exact boundaries.
pub async fn drain_segmented_utf8<R: AsyncRead + Unpin, F: FnMut(Utf8Segment)>(
    reader: R,
    max_segment_bytes: usize,
    on_segment: F,
) -> io::Result<()> {
    let mut decoder = Utf8StreamDecoder::new();
    let mut segmenter = Segmenter {
        on_segment,
        max_bytes: max_segment_bytes,
        text: String::new(),
        continuation: false,
        pending_cr: false,
    };
    // Bound the decoded scratch text separately from the fixed read buffer.
    let decode_chunk_bytes = (max_segment_bytes / char::REPLACEMENT_CHARACTER.len_utf8()).max(1);
    drain(reader, |bytes| {
        for chunk in bytes.chunks(decode_chunk_bytes) {
            segmenter.push(&decoder.push(chunk));
        }
    })
    .await?;
    segmenter.push(&decoder.finish());
    segmenter.finish();
    Ok(())
}

struct Segmenter<F> {
    on_segment: F,
    max_bytes: usize,
    text: String,
    continuation: bool,
    pending_cr: bool,
}

impl<F: FnMut(Utf8Segment)> Segmenter<F> {
    fn push(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' {
                self.pending_cr = false;
                self.emit(false);
                continue;
            }
            if std::mem::take(&mut self.pending_cr) {
                self.push_char('\r');
            }
            if ch == '\r' {
                self.pending_cr = true;
            } else {
                self.push_char(ch);
            }
        }
    }

    fn push_char(&mut self, ch: char) {
        if !self.text.is_empty() && ch.len_utf8() > self.max_bytes.saturating_sub(self.text.len()) {
            self.emit(true);
        }
        self.text.push(ch);
    }

    fn finish(mut self) {
        if self.pending_cr {
            self.push_char('\r');
        }
        if !self.text.is_empty() {
            self.emit(false);
        }
    }

    fn emit(&mut self, continues: bool) {
        (self.on_segment)(Utf8Segment {
            text: std::mem::take(&mut self.text),
            continuation: self.continuation,
            continues,
        });
        self.continuation = continues;
    }
}

async fn drain(
    mut reader: impl AsyncRead + Unpin,
    mut on_chunk: impl FnMut(&[u8]),
) -> io::Result<usize> {
    let mut buffer = [0; READ_CHUNK_BYTES];
    let mut observed_bytes = 0_usize;
    loop {
        tokio::task::consume_budget().await;
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(observed_bytes);
        }
        observed_bytes = observed_bytes.saturating_add(read);
        on_chunk(&buffer[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, DuplexStream};

    async fn write_pipe(mut writer: DuplexStream, bytes: &[u8]) -> io::Result<()> {
        writer.write_all(bytes).await?;
        writer.shutdown().await
    }

    #[tokio::test]
    async fn stream_head_handles_empty_exact_and_zero_budgets() {
        for (input, budget, retained) in [
            (b"".as_slice(), 0, b"".as_slice()),
            (b"abc", 0, b""),
            (b"abc", 3, b"abc"),
            (b"abc", usize::MAX, b"abc"),
        ] {
            let mut reader = input;
            assert_eq!(
                read_stream_head(&mut reader, budget).await.unwrap(),
                StreamCapture {
                    bytes: retained.to_vec(),
                    observed_bytes: input.len(),
                    truncated: retained.len() < input.len(),
                }
            );
            assert!(reader.is_empty());
        }
    }

    #[tokio::test]
    async fn stream_head_drains_a_backpressured_pipe_past_the_budget() {
        let input = vec![b'x'; READ_CHUNK_BYTES * 3];
        let (writer, reader) = tokio::io::duplex(256);
        let (written, capture) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(write_pipe(writer, &input), read_stream_head(reader, 17))
        })
        .await
        .unwrap();
        written.unwrap();
        assert_eq!(
            capture.unwrap(),
            StreamCapture {
                bytes: input[..17].to_vec(),
                observed_bytes: input.len(),
                truncated: true,
            }
        );
    }

    #[tokio::test]
    async fn stream_head_tail_preserves_order_when_the_tail_rolls_over() {
        let input: Vec<_> = (0..READ_CHUNK_BYTES * 4 + 29)
            .map(|n| (n % 251) as u8)
            .collect();
        for budget in [0, 1, 7, READ_CHUNK_BYTES * 3 + 1, input.len(), usize::MAX] {
            let capture = read_stream_head_tail(input.as_slice(), budget)
                .await
                .unwrap();
            let head_end = (budget / 2).min(input.len());
            let tail_start = input
                .len()
                .saturating_sub(budget - budget / 2)
                .max(head_end);
            assert_eq!(capture.head, &input[..head_end]);
            assert_eq!(capture.tail, &input[tail_start..]);
            assert_eq!(capture.observed_bytes, input.len());
            assert_eq!(capture.truncated, budget < input.len());
        }
        assert_eq!(
            read_stream_head_tail(b"".as_slice(), 0).await.unwrap(),
            HeadTailCapture {
                head: Vec::new(),
                tail: Vec::new(),
                observed_bytes: 0,
                truncated: false,
            }
        );
    }

    #[tokio::test]
    async fn head_tail_decodes_across_contiguous_bytes_and_aligns_a_gap() {
        let input = "ab🙂xy";
        let complete = read_stream_head_tail(input.as_bytes(), input.len())
            .await
            .unwrap();
        assert_eq!(complete.head, &input.as_bytes()[..4]);
        assert!(!complete.truncated);
        assert_eq!(complete.into_utf8_lossy_with_marker("[…]"), input);

        let capture = read_stream_head_tail("A🙂__界Z".as_bytes(), 6)
            .await
            .unwrap();
        assert!(capture.truncated);
        assert_eq!(capture.into_utf8_lossy_with_marker("[…]"), "A[…]Z");

        let invalid = b"a\xff\xf0\x9f---\x80\x80\xe2\x82";
        let capture = read_stream_head_tail(invalid.as_slice(), 8).await.unwrap();
        assert_eq!(capture.into_utf8_lossy_with_marker("|"), "a�|�");
    }

    fn segment(text: &str, continuation: bool, continues: bool) -> Utf8Segment {
        Utf8Segment {
            text: text.to_owned(),
            continuation,
            continues,
        }
    }

    #[tokio::test]
    async fn segmented_utf8_preserves_scalars_and_marks_real_line_continuations() {
        let (writer, reader) = tokio::io::duplex(1);
        let input = "é\r\nabcd\r\n\nab🙂ç\nx\ry\nw\r";
        let mut actual = Vec::new();
        let (written, drained) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                write_pipe(writer, input.as_bytes()),
                drain_segmented_utf8(reader, 4, |part| actual.push(part))
            )
        })
        .await
        .unwrap();
        written.unwrap();
        drained.unwrap();
        assert_eq!(
            actual,
            [
                segment("é", false, false),
                segment("abcd", false, false),
                segment("", false, false),
                segment("ab", false, true),
                segment("🙂", true, true),
                segment("ç", true, false),
                segment("x\ry", false, false),
                segment("w\r", false, false),
            ]
        );
    }

    #[tokio::test]
    async fn segmented_utf8_has_no_extra_segment_at_exact_boundaries() {
        for (input, expected) in [
            ("", vec![]),
            ("\n", vec![segment("", false, false)]),
            ("abcd", vec![segment("abcd", false, false)]),
            ("abcd\n", vec![segment("abcd", false, false)]),
            (
                "abcdefgh",
                vec![segment("abcd", false, true), segment("efgh", true, false)],
            ),
        ] {
            let mut actual = Vec::new();
            drain_segmented_utf8(input.as_bytes(), 4, |part| actual.push(part))
                .await
                .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[tokio::test]
    async fn segmented_utf8_keeps_wide_scalars_whole_at_small_budgets() {
        for budget in 0..=3 {
            let mut actual = Vec::new();
            drain_segmented_utf8("a🙂b".as_bytes(), budget, |part| actual.push(part))
                .await
                .unwrap();
            assert_eq!(
                actual,
                [
                    segment("a", false, true),
                    segment("🙂", true, true),
                    segment("b", true, false)
                ]
            );
        }
    }

    #[tokio::test]
    async fn segmented_utf8_bounds_a_huge_line_and_drains_through_invalid_bytes() {
        let line = "x".repeat(1024 * 1024);
        let reader = line.as_bytes().chain(b"\xfflast\xf0\x9f".as_slice());
        let budget = 127;
        let mut actual = String::new();
        let mut continues = false;
        drain_segmented_utf8(reader, budget, |part| {
            assert!((1..=budget).contains(&part.text.len()));
            assert_eq!(part.continuation, continues);
            continues = part.continues;
            actual.push_str(&part.text);
        })
        .await
        .unwrap();
        assert!(!continues);
        assert_eq!(actual, line + "�last�");
    }
}
