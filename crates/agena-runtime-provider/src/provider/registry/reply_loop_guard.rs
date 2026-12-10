//! Streaming degenerate repetition-loop detector for assistant text and reasoning.
//!
//! Catches pathological generation loops (e.g. reasoning stuck repeating short
//! phrases like `"Now." "Writing." "OK."` or identical lines/clauses) before the
//! model burns its entire `max_tokens` budget. Conservative thresholds prevent
//! false positives on normal code, Markdown tables, or structured JSON.

use std::collections::{HashMap, VecDeque};

use agena_provider::CompletionStreamEvent;

const MAX_TAIL_BYTES: usize = 4_096;
const MIN_CYCLE_UNIT_BYTES: usize = 12;
const MAX_CYCLE_UNIT_BYTES: usize = 120;
const MIN_CYCLE_REPEATS: usize = 10;
const MIN_CYCLE_TOTAL_BYTES: usize = 200;

const MAX_RECENT_SEGMENTS: usize = 36;
const MIN_SEGMENT_CHARS: usize = 6;
const MAX_SEGMENT_CHARS: usize = 160;
const CONSECUTIVE_SEGMENT_LIMIT: usize = 12;
const WINDOW_SEGMENT_LIMIT: usize = 20;

#[derive(Debug, Default)]
struct ChannelLoopState {
    tail: String,
    pending_segment: String,
    recent_segments: VecDeque<String>,
    consecutive_same: usize,
    last_segment: Option<String>,
}

impl ChannelLoopState {
    fn observe(&mut self, delta: &str) -> Option<String> {
        if delta.is_empty() {
            return None;
        }
        self.tail.push_str(delta);
        if self.tail.len() > MAX_TAIL_BYTES {
            let trim_from = self.tail.len() - MAX_TAIL_BYTES;
            let mut boundary = trim_from;
            while boundary < self.tail.len() && !self.tail.is_char_boundary(boundary) {
                boundary += 1;
            }
            self.tail.drain(..boundary);
        }

        if let Some(reason) = detect_periodic_tail(&self.tail) {
            return Some(reason);
        }

        self.pending_segment.push_str(delta);
        while let Some(pos) = find_segment_delimiter(&self.pending_segment) {
            let segment = self.pending_segment[..pos].trim().to_owned();
            let next_start = self.pending_segment[pos..]
                .chars()
                .next()
                .map_or(pos, |ch| pos + ch.len_utf8());
            self.pending_segment.drain(..next_start);
            if let Some(reason) = self.record_segment(segment) {
                return Some(reason);
            }
        }
        if self.pending_segment.len() > MAX_SEGMENT_CHARS * 4 {
            self.pending_segment.clear();
        }
        None
    }

    fn record_segment(&mut self, segment: String) -> Option<String> {
        let char_len = segment.chars().count();
        if !(MIN_SEGMENT_CHARS..=MAX_SEGMENT_CHARS).contains(&char_len) {
            self.consecutive_same = 0;
            self.last_segment = None;
            return None;
        }
        // Ignore pure punctuation/border lines (e.g., Markdown table separators).
        if !segment.chars().any(char::is_alphanumeric) {
            return None;
        }
        if self.last_segment.as_deref() == Some(segment.as_str()) {
            self.consecutive_same += 1;
            if self.consecutive_same >= CONSECUTIVE_SEGMENT_LIMIT {
                return Some(format!(
                    "repeated segment {} consecutive times",
                    self.consecutive_same
                ));
            }
        } else {
            self.last_segment = Some(segment.clone());
            self.consecutive_same = 1;
        }

        if self.recent_segments.len() >= MAX_RECENT_SEGMENTS {
            self.recent_segments.pop_front();
        }
        self.recent_segments.push_back(segment);

        let mut counts: HashMap<&str, usize> = HashMap::new();
        for seg in &self.recent_segments {
            let count = counts.entry(seg.as_str()).or_insert(0);
            *count += 1;
            if *count >= WINDOW_SEGMENT_LIMIT {
                return Some(format!(
                    "repeated segment {} times within last {} segments",
                    *count,
                    self.recent_segments.len()
                ));
            }
        }
        None
    }
}

fn find_segment_delimiter(text: &str) -> Option<usize> {
    text.find(['\n', '.', '!', '?', '。', '！', '？'])
}

fn detect_periodic_tail(tail: &str) -> Option<String> {
    let bytes = tail.as_bytes();
    if bytes.len() < MIN_CYCLE_TOTAL_BYTES {
        return None;
    }
    let max_period = MAX_CYCLE_UNIT_BYTES.min(bytes.len() / MIN_CYCLE_REPEATS);
    for period in MIN_CYCLE_UNIT_BYTES..=max_period {
        let unit = &bytes[bytes.len() - period..];
        if !unit.iter().any(|b| b.is_ascii_alphanumeric() || *b >= 0x80) {
            continue;
        }
        let mut repeats = 1usize;
        let mut cursor = bytes.len() - period;
        while cursor >= period && &bytes[cursor - period..cursor] == unit {
            repeats += 1;
            cursor -= period;
        }
        if repeats >= MIN_CYCLE_REPEATS && repeats * period >= MIN_CYCLE_TOTAL_BYTES {
            return Some(format!(
                "periodic {}-byte sequence repeated {} times",
                period, repeats
            ));
        }
    }
    None
}

#[derive(Debug, Default)]
pub(crate) struct ReplyLoopGuard {
    text: ChannelLoopState,
    thinking: ChannelLoopState,
}

impl ReplyLoopGuard {
    pub(crate) fn observe(&mut self, event: &CompletionStreamEvent) -> Option<String> {
        match event {
            CompletionStreamEvent::TextDelta { delta, .. } => self
                .text
                .observe(delta)
                .map(|reason| format!("text stream {reason}")),
            CompletionStreamEvent::ThinkingDelta { delta, .. } => self
                .thinking
                .observe(delta)
                .map(|reason| format!("thinking stream {reason}")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::{ModelId, ProviderId};

    fn text_event(delta: &str) -> CompletionStreamEvent {
        CompletionStreamEvent::TextDelta {
            provider_id: ProviderId::new("test"),
            model: ModelId::new("m"),
            delta: delta.to_owned(),
        }
    }

    fn thinking_event(delta: &str) -> CompletionStreamEvent {
        CompletionStreamEvent::ThinkingDelta {
            provider_id: ProviderId::new("test"),
            model: ModelId::new("m"),
            delta: delta.to_owned(),
        }
    }

    #[test]
    fn normal_code_and_tables_do_not_trigger() {
        let mut guard = ReplyLoopGuard::default();
        let sample = "| col1 | col2 |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |\n| gamma | 3 |\n";
        for chunk in sample.as_bytes().chunks(11) {
            let s = std::str::from_utf8(chunk).unwrap();
            assert!(guard.observe(&text_event(s)).is_none());
        }
    }

    #[test]
    fn detects_english_thinking_repetition_loop() {
        let mut guard = ReplyLoopGuard::default();
        let mut triggered = None;
        for _ in 0..25 {
            if let Some(reason) = guard.observe(&thinking_event("Let me write it now. ")) {
                triggered = Some(reason);
                break;
            }
        }
        assert!(triggered.is_some(), "expected thinking repetition loop detection");
    }

    #[test]
    fn detects_cjk_repetition_loop() {
        let mut guard = ReplyLoopGuard::default();
        let mut triggered = None;
        for _ in 0..25 {
            if let Some(reason) = guard.observe(&text_event("好的，我现在继续处理这个问题。")) {
                triggered = Some(reason);
                break;
            }
        }
        assert!(triggered.is_some(), "expected CJK repetition loop detection");
    }
}
