//! Text sanitation, UTF-8 truncation and decoding, and serialized record budgets.

use std::borrow::Cow;

/// How to clean control characters and whitespace in text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SanitizeMode {
    /// Keep the input as-is.
    Raw,
    /// Keep newlines and tabs. Replace other control characters with spaces.
    PreserveNewlines,
    /// Collapse runs of whitespace and controls to spaces and trim both ends.
    SingleLine,
}

/// Clean text according to `mode`, borrowing whenever the result is a slice of
/// the input.
pub fn sanitize_text(input: &str, mode: SanitizeMode) -> Cow<'_, str> {
    match mode {
        SanitizeMode::Raw => Cow::Borrowed(input),
        SanitizeMode::PreserveNewlines => {
            let replace = |ch: char| ch.is_control() && !matches!(ch, '\n' | '\t');
            let Some(start) = input.find(replace) else {
                return Cow::Borrowed(input);
            };
            let mut text = String::with_capacity(input.len());
            text.push_str(&input[..start]);
            text.extend(
                input[start..]
                    .chars()
                    .map(|ch| if replace(ch) { ' ' } else { ch }),
            );
            Cow::Owned(text)
        }
        SanitizeMode::SingleLine => {
            let separator = |ch: char| ch.is_whitespace() || ch.is_control();
            let input = input.trim_matches(separator);
            let mut previous_space = false;
            let needs_collapse = input.chars().any(|ch| {
                let changed = if ch == ' ' {
                    previous_space
                } else {
                    separator(ch)
                };
                previous_space = ch == ' ';
                changed
            });
            if !needs_collapse {
                return Cow::Borrowed(input);
            }
            let mut text = String::with_capacity(input.len());
            for word in input.split(separator).filter(|word| !word.is_empty()) {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(word);
            }
            Cow::Owned(text)
        }
    }
}

/// A borrowed UTF-8 slice with source byte counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TruncatedSlice<'a> {
    pub text: &'a str,
    pub truncated: bool,
    pub original_bytes: usize,
    pub retained_bytes: usize,
}

impl<'a> TruncatedSlice<'a> {
    fn new(original_bytes: usize, text: &'a str) -> Self {
        Self {
            text,
            truncated: text.len() < original_bytes,
            original_bytes,
            retained_bytes: text.len(),
        }
    }
}

/// Borrow the longest UTF-8 prefix within `max_bytes`.
pub fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> TruncatedSlice<'_> {
    TruncatedSlice::new(s.len(), &s[..s.floor_char_boundary(max_bytes)])
}

/// Borrow the longest UTF-8 suffix within `max_bytes`.
pub fn truncate_utf8_suffix(s: &str, max_bytes: usize) -> TruncatedSlice<'_> {
    let start = s.ceil_char_boundary(s.len().saturating_sub(max_bytes));
    TruncatedSlice::new(s.len(), &s[start..])
}

/// If the source exceeds `max_bytes`, retain the prefix through the last newline
/// that fits, including the newline. With no such newline, retain a UTF-8 prefix
/// if `fallback_mid_line` is set, or return an empty slice.
pub fn truncate_utf8_prefix_line_boundary(
    s: &str,
    max_bytes: usize,
    fallback_mid_line: bool,
) -> TruncatedSlice<'_> {
    let prefix = truncate_utf8_prefix(s, max_bytes);
    if !prefix.truncated {
        return prefix;
    }
    let end = match prefix.text.rfind('\n') {
        Some(index) => index + 1,
        None if fallback_mid_line => return prefix,
        None => 0,
    };
    TruncatedSlice::new(s.len(), &s[..end])
}

/// Borrow the prefix containing up to `max_scalars` Unicode scalar values.
pub fn truncate_scalars_prefix(s: &str, max_scalars: usize) -> TruncatedSlice<'_> {
    let end = s
        .char_indices()
        .nth(max_scalars)
        .map_or(s.len(), |(index, _)| index);
    TruncatedSlice::new(s.len(), &s[..end])
}

/// Whether the truncation marker consumes part of the content budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerPlacement {
    /// Count the marker against the budget, clipping it to fit if needed.
    InsideBudget,
    /// Give the full budget to source text and add the marker separately.
    AfterContent,
}

/// Owned text with any truncation marker already inserted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedText {
    pub text: String,
    pub truncated: bool,
    pub original_bytes: usize,
    /// Bytes retained from the source, excluding the marker.
    pub retained_bytes: usize,
}

impl BoundedText {
    fn from_segments(original_bytes: usize, head: &str, marker: &str, tail: &str) -> Self {
        let retained_bytes = head.len() + tail.len();
        Self {
            text: [head, marker, tail].concat(),
            truncated: retained_bytes < original_bytes,
            original_bytes,
            retained_bytes,
        }
    }
}

/// Keep a byte-bounded UTF-8 prefix and append `marker` only if truncated.
pub fn truncate_utf8_with_marker(
    s: &str,
    max_bytes: usize,
    marker: &str,
    placement: MarkerPlacement,
) -> BoundedText {
    if s.len() <= max_bytes {
        return BoundedText::from_segments(s.len(), s, "", "");
    }
    let (content_budget, marker) = match placement {
        MarkerPlacement::InsideBudget => {
            let marker = truncate_utf8_prefix(marker, max_bytes).text;
            (max_bytes - marker.len(), marker)
        }
        MarkerPlacement::AfterContent => (max_bytes, marker),
    };
    let head = truncate_utf8_prefix(s, content_budget).text;
    BoundedText::from_segments(s.len(), head, marker, "")
}

/// Keep a scalar-bounded prefix and append `marker` only if truncated.
pub fn truncate_scalars_with_marker(
    s: &str,
    max_scalars: usize,
    marker: &str,
    placement: MarkerPlacement,
) -> BoundedText {
    let prefix = truncate_scalars_prefix(s, max_scalars);
    if !prefix.truncated {
        return BoundedText::from_segments(s.len(), s, "", "");
    }
    let (content_budget, marker) = scalar_marker_budget(max_scalars, marker, placement);
    let head = if content_budget == max_scalars {
        prefix.text
    } else {
        truncate_scalars_prefix(prefix.text, content_budget).text
    };
    BoundedText::from_segments(s.len(), head, marker, "")
}

/// Keep both ends of `s` with `marker` between them when truncated.
///
/// The marker takes priority and is clipped to a UTF-8 boundary if needed.
/// The head gets `floor(remaining * head_num / head_den)` and the tail gets
/// the rest. Ratios above one are clamped to one. A zero denominator splits
/// the available budget evenly, with the extra byte going to the tail.
pub fn truncate_head_tail_bytes(
    s: &str,
    max_bytes: usize,
    head_num: usize,
    head_den: usize,
    marker: &str,
) -> BoundedText {
    if s.len() <= max_bytes {
        return BoundedText::from_segments(s.len(), s, "", "");
    }
    let marker = truncate_utf8_prefix(marker, max_bytes).text;
    let content_budget = max_bytes - marker.len();
    let head_budget = head_share(content_budget, head_num, head_den);
    let head = truncate_utf8_prefix(s, head_budget).text;
    let tail = truncate_utf8_suffix(s, content_budget - head_budget).text;
    BoundedText::from_segments(s.len(), head, marker, tail)
}

/// Keep both ends of `s` within a Unicode scalar budget, inserting `marker`
/// between them if truncated. Uses the ratio rules of [`truncate_head_tail_bytes`].
pub fn truncate_head_tail_scalars(
    s: &str,
    max_scalars: usize,
    head_num: usize,
    head_den: usize,
    marker: &str,
    placement: MarkerPlacement,
) -> BoundedText {
    let prefix = truncate_scalars_prefix(s, max_scalars);
    if !prefix.truncated {
        return BoundedText::from_segments(s.len(), s, "", "");
    }
    let (content_budget, marker) = scalar_marker_budget(max_scalars, marker, placement);
    let head_budget = head_share(content_budget, head_num, head_den);
    let head = truncate_scalars_prefix(prefix.text, head_budget).text;
    let tail_budget = content_budget - head_budget;
    let start = s
        .char_indices()
        .rev()
        .nth(tail_budget)
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    BoundedText::from_segments(s.len(), head, marker, &s[start..])
}

fn scalar_marker_budget(
    max_scalars: usize,
    marker: &str,
    placement: MarkerPlacement,
) -> (usize, &str) {
    match placement {
        MarkerPlacement::InsideBudget => {
            let marker = truncate_scalars_prefix(marker, max_scalars).text;
            (max_scalars - marker.chars().count(), marker)
        }
        MarkerPlacement::AfterContent => (max_scalars, marker),
    }
}

fn head_share(budget: usize, numerator: usize, denominator: usize) -> usize {
    if denominator == 0 {
        return budget / 2;
    }
    // Widen before multiplying so even large ratios split the budget exactly.
    (budget as u128 * numerator.min(denominator) as u128 / denominator as u128) as usize
}

/// Decode up to `max_bytes` source bytes. Invalid sequences become U+FFFD even
/// when more valid text follows them. A potentially incomplete scalar at the
/// budget boundary is dropped. At EOF it becomes U+FFFD.
///
/// The flag indicates omitted source bytes. Replacement characters can make
/// the rendered text longer than the source byte budget.
pub fn truncate_lossy_utf8_prefix(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes {
        (String::from_utf8_lossy(bytes).into_owned(), false)
    } else {
        (Utf8StreamDecoder::new().push(&bytes[..max_bytes]), true)
    }
}

/// Number of bytes a scalar occupies inside a `serde_json` string literal.
pub fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        '\u{0}'..='\u{1f}' => 6,
        _ => ch.len_utf8(),
    }
}

/// `serde_json` string length excluding the enclosing quotes. Saturates on
/// lengths above `usize::MAX`.
pub fn json_escaped_len(s: &str) -> usize {
    s.chars()
        .map(json_escaped_char_len)
        .fold(0, usize::saturating_add)
}

/// End byte offset of the longest prefix that fits the escaped string budget,
/// excluding quotes.
pub fn json_escaped_prefix_end(s: &str, max_escaped_bytes: usize) -> usize {
    let mut remaining = max_escaped_bytes;
    for (index, ch) in s.char_indices() {
        let Some(left) = remaining.checked_sub(json_escaped_char_len(ch)) else {
            return index;
        };
        remaining = left;
    }
    s.len()
}

/// Start byte offset of the longest suffix that fits the escaped string budget,
/// excluding quotes.
pub fn json_escaped_suffix_start(s: &str, max_escaped_bytes: usize) -> usize {
    let mut remaining = max_escaped_bytes;
    for (index, ch) in s.char_indices().rev() {
        let Some(left) = remaining.checked_sub(json_escaped_char_len(ch)) else {
            return index + ch.len_utf8();
        };
        remaining = left;
    }
    0
}

/// Incrementally decode UTF-8 with the same replacement behavior as
/// [`String::from_utf8_lossy`] over the complete stream. Up to three pending
/// bytes are carried across pushes until they can be decoded or rejected.
#[derive(Debug, Default)]
pub struct Utf8StreamDecoder {
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf8StreamDecoder {
    /// Creates a new empty streaming UTF-8 decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether there is an incomplete scalar waiting for more bytes.
    pub fn is_empty(&self) -> bool {
        self.pending_len == 0
    }

    /// Decode the next chunk, holding any potentially valid trailing fragment.
    pub fn push(&mut self, mut bytes: &[u8]) -> String {
        let mut text = String::new();
        while !self.is_empty() && !bytes.is_empty() {
            let end = self.pending_len + 1;
            self.pending[self.pending_len] = bytes[0];
            match str::from_utf8(&self.pending[..end]) {
                Ok(valid) => {
                    text.push_str(valid);
                    self.pending_len = 0;
                }
                Err(error) if error.error_len().is_some() => {
                    // The new byte invalidates the pending sequence. Decode
                    // that byte again as the start of the remaining input.
                    text.push(char::REPLACEMENT_CHARACTER);
                    self.pending_len = 0;
                    break;
                }
                Err(_) => self.pending_len = end,
            }
            bytes = &bytes[1..];
        }
        while !bytes.is_empty() {
            match str::from_utf8(bytes) {
                Ok(valid) => {
                    text.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, rest) = bytes.split_at(error.valid_up_to());
                    text.push_str(str::from_utf8(valid).expect("validated UTF-8 prefix"));
                    if let Some(invalid_len) = error.error_len() {
                        text.push(char::REPLACEMENT_CHARACTER);
                        bytes = &rest[invalid_len..];
                    } else {
                        self.pending[..rest.len()].copy_from_slice(rest);
                        self.pending_len = rest.len();
                        break;
                    }
                }
            }
        }
        text
    }

    /// Flush an incomplete sequence as U+FFFD and reset the decoder.
    pub fn finish(&mut self) -> String {
        if std::mem::take(&mut self.pending_len) == 0 {
            String::new()
        } else {
            char::REPLACEMENT_CHARACTER.to_string()
        }
    }
}

/// What to do when the first record exceeds the byte limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstItemPolicy {
    Error,
    /// Admit the record by itself so a consumer can make progress.
    AdmitOversized,
}

/// Result of attempting to admit a record.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmitDecision {
    Admitted,
    /// This record does not fit in the remaining budget.
    Full,
    /// The first record exceeds the byte limit and the policy is `Error`.
    FirstItemTooLarge,
}

/// Admission state for a batch of records bounded by count and serialized size.
#[derive(Debug)]
pub struct RecordBudget {
    remaining_items: usize,
    remaining_bytes: usize,
    first_item_policy: Option<FirstItemPolicy>,
}

impl RecordBudget {
    /// Creates a new batch budget bounded by `max_items` and `max_bytes`.
    pub fn new(max_items: usize, max_bytes: usize, first_item_policy: FirstItemPolicy) -> Self {
        Self {
            remaining_items: max_items,
            remaining_bytes: max_bytes,
            first_item_policy: Some(first_item_policy),
        }
    }

    /// Charge `item_bytes` on admission. Include any per-record framing in
    /// that size. Failed admissions leave the budget unchanged.
    pub fn try_admit(&mut self, item_bytes: usize) -> AdmitDecision {
        if self.remaining_items == 0 {
            return AdmitDecision::Full;
        }
        if let Some(remaining) = self.remaining_bytes.checked_sub(item_bytes) {
            self.remaining_bytes = remaining;
            self.remaining_items -= 1;
        } else {
            match self.first_item_policy {
                None => return AdmitDecision::Full,
                Some(FirstItemPolicy::Error) => return AdmitDecision::FirstItemTooLarge,
                Some(FirstItemPolicy::AdmitOversized) => self.remaining_items = 0,
            }
        }
        self.first_item_policy = None;
        AdmitDecision::Admitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_slice(result: TruncatedSlice<'_>, source: &str, expected: &str) {
        assert_eq!(
            result,
            TruncatedSlice {
                text: expected,
                truncated: expected.len() < source.len(),
                original_bytes: source.len(),
                retained_bytes: expected.len(),
            }
        );
        assert_eq!(result.text.as_ptr(), expected.as_ptr());
    }

    fn assert_bounded(result: BoundedText, source: &str, expected: &str, retained: usize) {
        assert_eq!(
            result,
            BoundedText {
                text: expected.to_owned(),
                truncated: retained < source.len(),
                original_bytes: source.len(),
                retained_bytes: retained,
            }
        );
    }

    #[test]
    fn sanitization_borrows_unchanged_text_and_cleans_unicode_separators() {
        use SanitizeMode::*;

        let input = "\r \tA\u{7f}é\u{a0}\n\t界\u{85}\0 ";
        assert!(matches!(sanitize_text(input, Raw), Cow::Borrowed(s) if s == input));
        assert_eq!(
            sanitize_text(input, PreserveNewlines),
            "  \tA é\u{a0}\n\t界   "
        );
        assert_eq!(sanitize_text(input, SingleLine), "A é 界");
        assert_eq!(sanitize_text("a  b", SingleLine), "a b");
        assert!(matches!(
            sanitize_text("a\n\t界", PreserveNewlines),
            Cow::Borrowed("a\n\t界")
        ));
        assert!(matches!(
            sanitize_text(" \tA 界 \n", SingleLine),
            Cow::Borrowed("A 界")
        ));
        assert!(matches!(
            sanitize_text(" \0\t\u{85}", SingleLine),
            Cow::Borrowed("")
        ));
        for mode in [Raw, PreserveNewlines, SingleLine] {
            assert!(matches!(sanitize_text("", mode), Cow::Borrowed("")));
        }
    }

    #[test]
    fn byte_prefix_and_suffix_borrow_at_every_utf8_boundary() {
        let source = "aé界🙂z";
        for (budget, prefix_end, suffix_start) in [
            (0, 0, 11),
            (1, 1, 10),
            (2, 1, 10),
            (3, 3, 10),
            (4, 3, 10),
            (5, 3, 6),
            (6, 6, 6),
            (7, 6, 6),
            (8, 6, 3),
            (9, 6, 3),
            (10, 10, 1),
            (11, 11, 0),
            (usize::MAX, 11, 0),
        ] {
            assert_slice(
                truncate_utf8_prefix(source, budget),
                source,
                &source[..prefix_end],
            );
            assert_slice(
                truncate_utf8_suffix(source, budget),
                source,
                &source[suffix_start..],
            );
        }
        assert_slice(truncate_utf8_prefix("", 0), "", "");
        assert_slice(truncate_utf8_suffix("", 0), "", "");
    }

    #[test]
    fn line_boundary_retains_the_newline_and_falls_back_only_when_requested() {
        let source = "é\n界\n🙂done";
        for (budget, fallback, end) in [
            (0, true, 0),
            (2, false, 0),
            (2, true, 2),
            (3, false, 3),
            (5, false, 3),
            (9, true, 7),
            (source.len(), false, source.len()),
        ] {
            assert_slice(
                truncate_utf8_prefix_line_boundary(source, budget, fallback),
                source,
                &source[..end],
            );
        }
        assert_slice(truncate_utf8_prefix_line_boundary("", 0, false), "", "");
    }

    #[test]
    fn scalar_prefix_counts_unicode_scalars_and_reports_bytes() {
        let source = "aé界🙂z";
        for (budget, end) in [0, 1, 3, 6, 10, 11, 11].into_iter().enumerate() {
            assert_slice(
                truncate_scalars_prefix(source, budget),
                source,
                &source[..end],
            );
        }
        assert_slice(truncate_scalars_prefix("", 0), "", "");
    }

    #[test]
    fn byte_prefix_marker_only_applies_when_truncated() {
        use MarkerPlacement::*;

        let source = "é界🙂xyz";
        for (budget, marker, placement, expected, retained) in [
            (source.len(), "…", InsideBudget, source, source.len()),
            (7, "…", InsideBudget, "é…", 2),
            (7, "…", AfterContent, "é界…", 5),
            (2, "🙂", InsideBudget, "é", 2),
            (0, "…", InsideBudget, "", 0),
            (0, "…", AfterContent, "…", 0),
        ] {
            assert_bounded(
                truncate_utf8_with_marker(source, budget, marker, placement),
                source,
                expected,
                retained,
            );
        }
        assert_bounded(
            truncate_utf8_with_marker("", 0, "…", AfterContent),
            "",
            "",
            0,
        );
    }

    #[test]
    fn byte_head_tail_bounds_split_and_clip_the_marker() {
        let source = "é界middle🙂z";
        assert_bounded(
            truncate_head_tail_bytes(source, 13, 1, 2, "…"),
            source,
            "é界…🙂z",
            10,
        );
        assert_bounded(
            truncate_head_tail_bytes(source, 12, 1, 2, "…"),
            source,
            "é…🙂z",
            7,
        );
        assert_bounded(
            truncate_head_tail_bytes(source, source.len(), 1, 2, "…"),
            source,
            source,
            source.len(),
        );

        let source = "abcdef";
        for (budget, numerator, denominator, marker, expected, retained) in [
            (4, usize::MAX - 1, usize::MAX, "|", "ab|f", 3),
            (4, 1, 0, "|", "a|ef", 3),
            (4, 3, 1, "|", "abc|", 3),
            (4, 0, 1, "|", "|def", 3),
            (3, 1, 2, "x🙂", "axf", 2),
            (2, 1, 2, "…🙂", "af", 2),
            (1, 1, 2, "x🙂", "x", 0),
            (0, 1, 2, "…", "", 0),
        ] {
            let result = truncate_head_tail_bytes(source, budget, numerator, denominator, marker);
            assert!(result.text.len() <= budget);
            assert_bounded(result, source, expected, retained);
        }
    }

    #[test]
    fn scalar_markers_and_tails_keep_whole_scalars() {
        use MarkerPlacement::*;

        let source = "é界🙂xyz";
        let marker = "…🙂";
        for (budget, placement, expected, retained) in [
            (6, InsideBudget, source, source.len()),
            (4, InsideBudget, "é界…🙂", 5),
            (4, AfterContent, "é界🙂x…🙂", 10),
            (1, InsideBudget, "…", 0),
        ] {
            assert_bounded(
                truncate_scalars_with_marker(source, budget, marker, placement),
                source,
                expected,
                retained,
            );
        }
        for (budget, numerator, denominator, placement, expected, retained) in [
            (6, 1, 2, InsideBudget, source, source.len()),
            (4, 1, 2, InsideBudget, "é…🙂z", 3),
            (3, 1, 3, AfterContent, "é…🙂yz", 4),
            (2, 1, 1, AfterContent, "é界…🙂", 5),
            (2, 0, 1, AfterContent, "…🙂yz", 2),
            (1, 1, 2, InsideBudget, "…", 0),
            (0, 1, 2, AfterContent, "…🙂", 0),
        ] {
            assert_bounded(
                truncate_head_tail_scalars(
                    source,
                    budget,
                    numerator,
                    denominator,
                    marker,
                    placement,
                ),
                source,
                expected,
                retained,
            );
        }
    }

    #[test]
    fn lossy_prefix_retains_valid_bytes_after_invalid_sequences() {
        for (input, budget, expected, truncated) in [
            (b"".as_slice(), 0, "", false),
            (b"\xffa\xc3\xa9z", 0, "", true),
            (b"\xffa\xc3\xa9z", 3, "�a", true),
            (b"\xffa\xc3\xa9z", 4, "�aé", true),
            (b"\xffa\xc3\xa9z", 5, "�aéz", false),
            (b"abc\xe2\x82", 5, "abc�", false),
        ] {
            assert_eq!(
                truncate_lossy_utf8_prefix(input, budget),
                (expected.to_owned(), truncated)
            );
        }
    }

    #[test]
    fn escaped_lengths_match_serde_json_for_ascii_and_unicode() {
        let scalars = (0_u8..=0x7f)
            .map(char::from)
            .chain("é界🙂\u{85}\u{2028}\u{2029}".chars());
        let source: String = scalars.clone().collect();
        for ch in scalars {
            let escaped = serde_json::to_string(&ch).unwrap();
            assert_eq!(json_escaped_char_len(ch), escaped.len() - 2, "{ch:?}");
        }
        assert_eq!(
            json_escaped_len(&source),
            serde_json::to_string(&source).unwrap().len() - 2
        );
        assert_eq!(json_escaped_len(""), 0);
    }

    #[test]
    fn escaped_offsets_select_the_longest_fitting_prefix_and_suffix() {
        let source = "a\"\0é界🙂\n";
        let escaped_len = |s: &str| serde_json::to_string(s).unwrap().len() - 2;
        let offsets: Vec<_> = source
            .char_indices()
            .map(|(index, _)| index)
            .chain([source.len()])
            .collect();
        for budget in 0..=escaped_len(source) + 1 {
            let prefix = offsets
                .iter()
                .copied()
                .rev()
                .find(|&end| escaped_len(&source[..end]) <= budget)
                .unwrap();
            let suffix = offsets
                .iter()
                .copied()
                .find(|&start| escaped_len(&source[start..]) <= budget)
                .unwrap();
            assert_eq!(
                json_escaped_prefix_end(source, budget),
                prefix,
                "budget {budget}"
            );
            assert_eq!(
                json_escaped_suffix_start(source, budget),
                suffix,
                "budget {budget}"
            );
        }
        assert_eq!(json_escaped_prefix_end("", 0), 0);
        assert_eq!(json_escaped_suffix_start("", 0), 0);
    }

    #[test]
    fn decoder_preserves_valid_scalars_at_every_split() {
        for source in ["é", "界", "🙂", "aé界🙂z"] {
            for split in 0..=source.len() {
                let mut decoder = Utf8StreamDecoder::new();
                let end = source.floor_char_boundary(split);
                assert_eq!(decoder.push(&source.as_bytes()[..split]), source[..end]);
                assert_eq!(decoder.is_empty(), end == split);
                assert_eq!(decoder.push(&[]), "");
                assert_eq!(decoder.push(&source.as_bytes()[split..]), source[end..]);
                assert!(decoder.is_empty());
                assert_eq!(decoder.finish(), "");
            }
            let mut decoder = Utf8StreamDecoder::new();
            let mut decoded = String::new();
            for byte in source.as_bytes().chunks(1) {
                decoded.push_str(&decoder.push(byte));
            }
            assert_eq!(decoded, source);
            assert!(decoder.is_empty());
        }
    }

    #[test]
    fn decoder_matches_whole_input_lossy_decoding_across_invalid_splits() {
        let input = b"\x80A\xf0\x9f\x92!\xe0\x80\xaf\xc3\xa9\xed\xa0\x80\xffZ\xe2\x82";
        let expected = String::from_utf8_lossy(input);
        for first in 0..=input.len() {
            for second in first..=input.len() {
                let mut decoder = Utf8StreamDecoder::new();
                let mut text = decoder.push(&input[..first]);
                text.push_str(&decoder.push(&input[first..second]));
                text.push_str(&decoder.push(&input[second..]));
                assert!(!decoder.is_empty());
                text.push_str(&decoder.finish());
                assert_eq!(text, expected, "split at {first} and {second}");
                assert!(decoder.is_empty());
            }
        }
    }

    #[test]
    fn decoder_flushes_incomplete_bytes_once_at_eof_and_can_be_reused() {
        let mut decoder = Utf8StreamDecoder::new();
        assert_eq!(decoder.push(b"\xffok\xf0"), "�ok");
        assert_eq!(decoder.push(b"\x9f"), "");
        assert_eq!(decoder.push(b"\x92"), "");
        assert!(!decoder.is_empty());
        assert_eq!(decoder.finish(), "�");
        assert_eq!(decoder.finish(), "");
        assert_eq!(decoder.push(b"next"), "next");
        assert!(decoder.is_empty());
    }

    #[test]
    fn record_budget_charges_whole_records_against_both_limits() {
        use AdmitDecision::*;

        let mut budget = RecordBudget::new(3, 5, FirstItemPolicy::Error);
        assert_eq!(budget.try_admit(3), Admitted);
        assert_eq!(budget.try_admit(3), Full);
        assert_eq!(budget.try_admit(2), Admitted);
        assert_eq!(budget.try_admit(1), Full);
        assert_eq!(budget.try_admit(0), Admitted);
        assert_eq!(budget.try_admit(0), Full);
    }

    #[test]
    fn record_budget_only_applies_the_first_item_policy_to_an_empty_batch() {
        use AdmitDecision::*;
        use FirstItemPolicy::*;

        let mut budget = RecordBudget::new(3, 0, Error);
        assert_eq!(budget.try_admit(1), FirstItemTooLarge);
        assert_eq!(budget.try_admit(0), Admitted);
        assert_eq!(budget.try_admit(1), Full);

        let mut budget = RecordBudget::new(3, 0, AdmitOversized);
        assert_eq!(budget.try_admit(usize::MAX), Admitted);
        assert_eq!(budget.try_admit(0), Full);

        let mut budget = RecordBudget::new(3, 0, AdmitOversized);
        assert_eq!(budget.try_admit(0), Admitted);
        assert_eq!(budget.try_admit(1), Full);

        let mut budget = RecordBudget::new(0, 0, AdmitOversized);
        assert_eq!(budget.try_admit(1), Full);
        assert_eq!(budget.try_admit(0), Full);
    }
}
