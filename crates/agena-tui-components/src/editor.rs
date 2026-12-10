//! Text editor widget.

use std::{
    cmp::{max, min},
    collections::VecDeque,
    ops::Range,
    sync::{Arc, Mutex, OnceLock},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::search_picker::SearchPickerInput;
use crate::text::{grapheme_display_width, next_grapheme_boundary};

#[cfg(test)]
#[path = "editor_responsiveness_tests.rs"]
mod responsiveness_tests;

#[derive(Debug, Clone, Default)]
/// A text editor widget.
pub struct Editor {
    text: String,
    cursor: usize,
    preferred_column: Option<usize>,
    kill_buffer: String,
    elements: Vec<EditorElement>,
    // Cloned dialog projections share immutable layout until their text is
    // edited. Repainting must not wrap the whole prompt again.
    layout: Arc<EditorLayoutCache>,
}

#[derive(Debug, Default)]
struct EditorLayoutCache {
    logical: OnceLock<Arc<Vec<Range<usize>>>>,
    wrapped: Mutex<VecDeque<(u16, WrappedLayout)>>,
    column: Mutex<Option<(usize, usize)>>,
}

type WrappedLayout = Arc<Vec<WrappedEditorLine>>;

#[derive(Debug, Clone)]
/// View of the text editor.
pub struct EditorView {
    pub lines: Vec<Line<'static>>,
    pub cursor_x: u16,
    pub cursor_y: u16,
}

#[derive(Debug, Clone)]
struct EditorElement {
    range: Range<usize>,
}

impl Editor {
    /// Creates an `Editor` initialized with sanitized `text` and cursor at the end.
    pub fn from_text(text: String) -> Self {
        let text = sanitize_editor_text(&text);
        let cursor = text.len();
        Self {
            text,
            cursor,
            preferred_column: None,
            kill_buffer: String::new(),
            elements: Vec::new(),
            layout: Default::default(),
        }
    }

    /// Returns the current editor buffer text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the current cursor byte offset within the buffer.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Move the cursor to a byte position while preserving UTF-8 and inline
    /// element boundaries. Composer history uses this to follow the familiar
    /// shell behavior: older entries begin at their start, newer entries and
    /// restored drafts end at their end.
    pub fn set_cursor(&mut self, position: usize) {
        let position = self.text.floor_char_boundary(position);
        self.cursor = self.clamp_pos_to_nearest_boundary(position);
        self.preferred_column = None;
    }

    /// Replaces the editor text with sanitized `text` and resets layout and cursor.
    pub fn set_text(&mut self, text: String) {
        self.text = sanitize_editor_text(&text);
        self.layout = Default::default();
        self.cursor = self.text.len();
        self.preferred_column = None;
        self.elements.clear();
    }

    /// Registers atomic element byte ranges tracked within the editor buffer.
    pub fn set_elements(&mut self, elements: Vec<Range<usize>>) {
        let mut normalized = elements
            .into_iter()
            .filter_map(|range| {
                let start = self.text.floor_char_boundary(range.start);
                let end = self.text.floor_char_boundary(range.end);
                (start < end).then_some(EditorElement { range: start..end })
            })
            .collect::<Vec<_>>();
        normalized.sort_by_key(|element| element.range.start);
        normalized.dedup_by(|a, b| a.range == b.range);
        self.elements = normalized;
        self.cursor = self.clamp_pos_to_nearest_boundary(self.cursor);
    }

    /// Returns the current atomic element byte ranges in the buffer.
    pub fn draft_elements(&self) -> Vec<Range<usize>> {
        self.elements
            .iter()
            .map(|element| element.range.clone())
            .collect()
    }

    /// Returns the text slices corresponding to each tracked atomic element.
    pub fn element_texts(&self) -> Vec<String> {
        self.elements
            .iter()
            .filter_map(|element| self.text.get(element.range.clone()).map(str::to_owned))
            .collect()
    }

    /// Clears the editor buffer, elements, and cursor state.
    pub fn clear(&mut self) {
        self.text.clear();
        self.layout = Default::default();
        self.cursor = 0;
        self.preferred_column = None;
        self.elements.clear();
    }

    /// Inserts a single character at the current cursor position.
    pub fn insert_char(&mut self, ch: char) {
        let mut buffer = [0_u8; 4];
        self.insert_str(ch.encode_utf8(&mut buffer));
    }

    /// Inserts sanitized `text` at the current cursor position.
    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let at = self.clamp_pos_for_insertion(self.cursor);
        self.insert_str_at(at, text);
    }

    /// Inserts sanitized `text` as an atomic element token at the cursor position.
    pub fn insert_element(&mut self, text: &str) {
        let text = sanitize_editor_text(text);
        if text.is_empty() {
            return;
        }
        let start = self.clamp_pos_for_insertion(self.cursor);
        self.insert_str_at(start, &text);
        let end = start + text.len();
        self.elements.push(EditorElement { range: start..end });
        self.elements.sort_by_key(|element| element.range.start);
        self.cursor = end;
        self.preferred_column = None;
    }

    /// Returns the number of newline-separated logical lines in the buffer.
    pub fn logical_line_count(&self) -> usize {
        self.logical_lines().len()
    }

    /// Number of terminal rows needed when the editor is soft-wrapped to the
    /// supplied width. Explicit newlines still start a new logical line.
    pub fn wrapped_line_count(&self, width: u16) -> usize {
        self.wrapped_lines(width).len()
    }

    fn logical_lines(&self) -> Arc<Vec<Range<usize>>> {
        self.layout
            .logical
            .get_or_init(|| Arc::new(split_editor_lines_with_offsets(&self.text)))
            .clone()
    }

    fn wrapped_lines(&self, width: u16) -> WrappedLayout {
        let width = width.max(1);
        {
            let cache = self
                .layout
                .wrapped
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, lines)) = cache
                .iter()
                .find(|(cached_width, _)| *cached_width == width)
            {
                return lines.clone();
            }
        }
        // Work outside the lock so another clone is not held up by Unicode
        // layout. Retain only two widths even through repeated terminal resize.
        let lines = Arc::new(wrapped_editor_lines(&self.text, width));
        let mut cache = self
            .layout
            .wrapped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|(cached_width, _)| *cached_width != width);
        cache.push_back((width, lines.clone()));
        while cache.len() > 2 {
            cache.pop_front();
        }
        lines
    }

    /// Handles a single-line editing `KeyEvent`.
    pub fn handle_line_input_key(&mut self, key: KeyEvent) {
        self.handle_input_key(key, false);
    }

    /// Handles a multiline editing `KeyEvent`.
    pub fn handle_multiline_input_key(&mut self, key: KeyEvent) {
        self.handle_input_key(key, true);
    }

    /// Computes a wrapped `EditorView` viewport for the given `width` and `height`.
    pub fn render_view(&self, width: u16, height: u16) -> EditorView {
        let width = max(width as usize, 1);
        let height = max(height as usize, 1);
        let lines = self.logical_lines();
        let current_line_index = self.current_line_index();
        let current_col = self.current_display_column();
        // Scroll only once the cursor moves past the last visible column.
        // Keeping the window at column 0 while the text (or the cursor at the
        // end of an exactly-fitting line) still fits avoids hiding the leading
        // characters: e.g. "abcd" in a 4-column input must not show "bcd".
        let hscroll = if current_col > width {
            current_col.saturating_sub(width.saturating_sub(1))
        } else {
            0
        };
        let vscroll = current_line_index.saturating_sub(height.saturating_sub(1));
        let visible_lines = lines
            .iter()
            .skip(vscroll)
            .take(height)
            .map(|range| {
                slice_display_window_styled(
                    self.text.as_str(),
                    range.clone(),
                    hscroll,
                    hscroll.saturating_add(width),
                    self.elements.as_slice(),
                )
            })
            .collect::<Vec<_>>();

        EditorView {
            lines: visible_lines,
            cursor_x: min(
                min(current_col.saturating_sub(hscroll), width.saturating_sub(1)),
                u16::MAX as usize,
            ) as u16,
            cursor_y: min(
                current_line_index.saturating_sub(vscroll),
                u16::MAX as usize,
            ) as u16,
        }
    }

    /// Render a soft-wrapped editor viewport. This is used by the chat
    /// composer so a long prompt grows vertically instead of horizontally
    /// scrolling or hiding its tail.
    pub fn render_wrapped_view(&self, width: u16, height: u16) -> EditorView {
        let width = max(width as usize, 1);
        let height = max(height as usize, 1);
        let lines = self.wrapped_lines(width as u16);
        let byte_row = lines
            .partition_point(|line| line.visible_range.start <= self.cursor)
            .saturating_sub(1);
        let logical_line = lines
            .get(byte_row)
            .map_or(0, |line| line.logical_line_index);
        let cursor_column = lines.get(byte_row).map_or(0, |line| {
            line.start_column
                + self.text[line.visible_range.start..self.cursor]
                    .graphemes(true)
                    .map(grapheme_display_width)
                    .sum::<usize>()
        });
        // set_cursor also accepts a UTF-8 boundary inside a multi-codepoint
        // grapheme. Preserve the existing display-column rule for that case.
        let candidate = lines.partition_point(|line| {
            line.logical_line_index < logical_line
                || (line.logical_line_index == logical_line && line.end_column <= cursor_column)
        });
        let cursor_visual_line = if lines
            .get(candidate)
            .is_some_and(|line| line.logical_line_index == logical_line)
        {
            candidate
        } else {
            lines
                .partition_point(|line| line.logical_line_index <= logical_line)
                .saturating_sub(1)
        };
        let vscroll = cursor_visual_line.saturating_sub(height.saturating_sub(1));
        let visible_lines = lines
            .iter()
            .skip(vscroll)
            .take(height)
            .map(|line| {
                slice_display_window_styled(
                    self.text.as_str(),
                    line.visible_range.clone(),
                    0,
                    line.end_column.saturating_sub(line.start_column).min(width),
                    self.elements.as_slice(),
                )
            })
            .collect::<Vec<_>>();
        let cursor_x = cursor_column
            .saturating_sub(lines[cursor_visual_line].start_column)
            .min(width.saturating_sub(1));

        EditorView {
            lines: visible_lines,
            cursor_x: min(cursor_x, u16::MAX as usize) as u16,
            cursor_y: min(
                cursor_visual_line.saturating_sub(vscroll),
                u16::MAX as usize,
            ) as u16,
        }
    }

    /// Place the cursor in the same wrapped viewport used by the renderer.
    pub fn move_to_visual_cell(&mut self, width: u16, height: u16, column: u16, row: u16) {
        let lines = self.wrapped_lines(width);
        let current = visual_row_index_for_cursor(
            &lines,
            self.current_line_index(),
            self.current_display_column(),
        )
        .unwrap_or(0);
        let top = current.saturating_sub(usize::from(height.max(1).saturating_sub(1)));
        let target = top
            .saturating_add(usize::from(row))
            .min(lines.len().saturating_sub(1));
        if let Some(line) = lines.get(target) {
            let position = byte_index_at_display_column(
                &self.text[line.range.clone()],
                line.range.start,
                line.start_column.saturating_add(usize::from(column)),
            );
            self.set_cursor(position);
        }
    }

    /// Inserts a newline character at the current cursor position.
    pub fn insert_explicit_newline(&mut self) {
        self.insert_newline();
    }

    /// Move the cursor up one soft-wrapped visual row. Unlike `move_up`
    /// (which jumps between explicit `\n` logical lines), this walks the same
    /// wrap boundaries used by `render_wrapped_view` so long prompts can be
    /// edited row by row. `width` must match the editor viewport width.
    pub fn move_visual_up(&mut self, width: u16) {
        let cursor_column = self.current_display_column();
        let target_col = self.preferred_column.unwrap_or(cursor_column);
        let lines = self.wrapped_lines(width);
        let Some(visual_index) =
            visual_row_index_for_cursor(&lines, self.current_line_index(), cursor_column)
        else {
            return;
        };
        if visual_index == 0 {
            // Already on the first visual row: land on the head of the
            // current logical line (matching the existing first-line
            // behavior of the non-wrapped `move_up`).
            let bol = self.current_line_start();
            self.cursor = self.clamp_pos_to_nearest_boundary(bol);
            self.preferred_column = None;
            return;
        }
        let previous = &lines[visual_index - 1];
        if previous.logical_line_index != self.current_line_index() {
            // Crossing into the previous logical line: prefer its head so the
            // transition is deterministic instead of jumping to an arbitrary
            // wrapped column.
            let prev_bol = self.beginning_of_line(previous.range.start);
            self.cursor = self.clamp_pos_to_nearest_boundary(prev_bol);
            self.preferred_column = None;
            return;
        }
        let line_text = &self.text[previous.range.clone()];
        self.cursor = byte_index_at_display_column(
            line_text,
            previous.range.start,
            target_col.saturating_sub(previous.start_column),
        );
        self.cursor = self.clamp_pos_to_nearest_boundary(self.cursor);
        self.preferred_column = Some(target_col);
    }

    /// Move the cursor down one soft-wrapped visual row. See `move_visual_up`.
    pub fn move_visual_down(&mut self, width: u16) {
        let cursor_column = self.current_display_column();
        let target_col = self.preferred_column.unwrap_or(cursor_column);
        let lines = self.wrapped_lines(width);
        let Some(visual_index) =
            visual_row_index_for_cursor(&lines, self.current_line_index(), cursor_column)
        else {
            return;
        };
        let Some(next) = lines.get(visual_index + 1) else {
            // Last visual row: land on the tail of the current logical line.
            let eol = self.current_line_end();
            self.cursor = self.clamp_pos_to_nearest_boundary(eol);
            self.preferred_column = None;
            return;
        };
        if next.logical_line_index != self.current_line_index() {
            let next_bol = self.beginning_of_line(next.range.start);
            self.cursor = self.clamp_pos_to_nearest_boundary(next_bol);
            self.preferred_column = None;
            return;
        }
        let line_text = &self.text[next.range.clone()];
        self.cursor = byte_index_at_display_column(
            line_text,
            next.range.start,
            target_col.saturating_sub(next.start_column),
        );
        self.cursor = self.clamp_pos_to_nearest_boundary(self.cursor);
        self.preferred_column = Some(target_col);
    }

    /// Returns `true` if the cursor is currently on the first logical line.
    pub fn cursor_on_first_line(&self) -> bool {
        self.current_line_index() == 0
    }

    fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    fn handle_input_key(&mut self, key: KeyEvent, multiline: bool) {
        match key {
            KeyEvent {
                code: KeyCode::Char('\u{0001}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('a'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
            | KeyEvent {
                code: KeyCode::Left,
                modifiers: KeyModifiers::SUPER,
                ..
            } => {
                self.move_home(true);
            }
            KeyEvent {
                code: KeyCode::Char('\u{0002}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('b'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
            | KeyEvent {
                code: KeyCode::Left,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.move_left();
            }
            KeyEvent {
                code: KeyCode::Left,
                modifiers,
                ..
            } if modifiers == KeyModifiers::CONTROL || modifiers == KeyModifiers::ALT => {
                self.move_word_left();
            }
            // Alt+B is the classic Emacs/macOS Option-as-Meta encoding for
            // word-left (the terminal sends ESC b). CSI-u terminals report the
            // Left cursor key as control code U+0001 (\u001b[1;3u / \u001b[1;5u).
            KeyEvent {
                code: KeyCode::Char('b'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.move_word_left();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0001}'),
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.move_word_left();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0005}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('e'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
            | KeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::SUPER,
                ..
            } => {
                self.move_end(true);
            }
            KeyEvent {
                code: KeyCode::Char('\u{0006}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('f'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
            | KeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.move_right();
            }
            KeyEvent {
                code: KeyCode::Right,
                modifiers,
                ..
            } if modifiers == KeyModifiers::CONTROL || modifiers == KeyModifiers::ALT => {
                self.move_word_right();
            }
            // Alt+F and the CSI-u Right-cursor control code U+0002.
            KeyEvent {
                code: KeyCode::Char('f'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.move_word_right();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0002}'),
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.move_word_right();
            }
            KeyEvent {
                code: KeyCode::Up,
                modifiers: KeyModifiers::NONE,
                ..
            } if multiline => {
                self.move_up();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0010}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('p'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } if multiline => {
                self.move_up();
            }
            KeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::NONE,
                ..
            } if multiline => {
                self.move_down();
            }
            KeyEvent {
                code: KeyCode::Char('\u{000e}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('n'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } if multiline => {
                self.move_down();
            }
            KeyEvent {
                code: KeyCode::Home,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.move_home(false);
            }
            KeyEvent {
                code: KeyCode::End,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.move_end(false);
            }
            // Word-level deletion. Alt+Backspace is Option+Delete on macOS
            // and Alt+Backspace in most Linux terminals; Ctrl+Backspace is the
            // common Windows/Linux word-delete chord. Terminals without the
            // enhanced keyboard protocol send Alt+Backspace as ESC DEL, which
            // crossterm surfaces as an ALT-modified 0x7F char. Ctrl+Alt+H is
            // kept as the historical Emacs-style word-kill chord.
            KeyEvent {
                code: KeyCode::Backspace,
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.delete_backward_word();
            }
            KeyEvent {
                code: KeyCode::Char('\u{007f}'),
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.delete_backward_word();
            }
            KeyEvent {
                code: KeyCode::Char('h'),
                modifiers,
                ..
            } if modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.delete_backward_word();
            }
            // Terminals that send BS (U+0008) instead of DEL for Option/Ctrl
            // + Backspace (\u001b\b arrives as an ALT-modified 0x08 char).
            KeyEvent {
                code: KeyCode::Char('\u{0008}'),
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.delete_backward_word();
            }
            KeyEvent {
                code: KeyCode::Char('\u{007f}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Backspace,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.backspace();
            }
            KeyEvent {
                code: KeyCode::Delete,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                if self.cursor >= self.text.len() {
                    self.backspace();
                } else {
                    self.delete();
                }
            }
            // Forward word deletion (Option+Delete / Alt+D on macOS/Emacs,
            // Ctrl+Delete on Windows/Linux).
            KeyEvent {
                code: KeyCode::Delete,
                modifiers,
                ..
            } if modifiers == KeyModifiers::ALT || modifiers == KeyModifiers::CONTROL => {
                self.delete_forward_word();
            }
            KeyEvent {
                code: KeyCode::Char('d'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.delete_forward_word();
            }
            // macOS Cmd+Backspace deletes to the start of the current line.
            KeyEvent {
                code: KeyCode::Backspace,
                modifiers: KeyModifiers::SUPER,
                ..
            } => {
                self.kill_to_start_of_line(multiline);
            }
            // Multiline newline insertion (Enter, Shift+Enter, or universal Ctrl+J).
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::NONE | KeyModifiers::SHIFT,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('j'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('\u{000a}'),
                modifiers: KeyModifiers::NONE,
                ..
            } if multiline => {
                self.insert_newline();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0004}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('d'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.delete();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0017}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('w'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.delete_backward_word();
            }
            KeyEvent {
                code: KeyCode::Char('\u{0015}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('u'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.kill_to_start_of_line(multiline);
            }
            KeyEvent {
                code: KeyCode::Char('\u{000b}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('k'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.kill_to_end_of_line(multiline);
            }
            KeyEvent {
                code: KeyCode::Char('\u{0019}'),
                modifiers: KeyModifiers::NONE,
                ..
            }
            | KeyEvent {
                code: KeyCode::Char('y'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.yank();
            }
            KeyEvent {
                code: KeyCode::Char(c),
                modifiers,
                ..
            } if is_altgr(modifiers) && !c.is_control() => {
                self.handle_plain_char(c);
            }
            KeyEvent {
                code: KeyCode::Char(c),
                modifiers: KeyModifiers::NONE | KeyModifiers::SHIFT,
                ..
            } if !c.is_control() => {
                self.handle_plain_char(c);
            }
            _ => {}
        }
    }

    fn handle_plain_char(&mut self, ch: char) {
        self.insert_char(ch);
    }

    fn move_left(&mut self) {
        self.cursor = self.prev_atomic_boundary(self.cursor);
        self.preferred_column = None;
    }

    fn move_right(&mut self) {
        self.cursor = self.next_atomic_boundary(self.cursor);
        self.preferred_column = None;
    }

    fn move_word_left(&mut self) {
        self.cursor = self.beginning_of_previous_word();
        self.preferred_column = None;
    }

    fn move_word_right(&mut self) {
        self.cursor = self.end_of_next_word();
        self.preferred_column = None;
    }

    fn move_home(&mut self, move_up_at_bol: bool) {
        let bol = self.current_line_start();
        if move_up_at_bol && self.cursor == bol && bol > 0 {
            self.cursor = self.clamp_pos_to_nearest_boundary(self.beginning_of_line(bol - 1));
        } else {
            self.cursor = self.clamp_pos_to_nearest_boundary(bol);
        }
        self.preferred_column = None;
    }

    fn move_end(&mut self, move_down_at_eol: bool) {
        let eol = self.current_line_end();
        if move_down_at_eol && self.cursor == eol && eol < self.text.len() {
            self.cursor = self.clamp_pos_to_nearest_boundary(self.end_of_line(eol + 1));
        } else {
            self.cursor = self.clamp_pos_to_nearest_boundary(eol);
        }
        self.preferred_column = None;
    }

    fn move_up(&mut self) {
        let current_start = self.current_line_start();
        if current_start == 0 {
            // First line: there is no previous row, so land on the line head
            // (the beginning of the whole input) instead of doing nothing.
            self.cursor = 0;
            self.preferred_column = None;
            return;
        }
        let target_end = current_start.saturating_sub(1);
        let target_start = self.text[..target_end]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let target_col = self
            .preferred_column
            .unwrap_or_else(|| self.current_display_column());
        self.cursor = byte_index_at_display_column(
            &self.text[target_start..target_end],
            target_start,
            target_col,
        );
        self.cursor = self.clamp_pos_to_nearest_boundary(self.cursor);
        self.preferred_column = Some(target_col);
    }

    fn move_down(&mut self) {
        let current_end = self.current_line_end();
        if current_end >= self.text.len() {
            // Last line: there is no next row, so land on the line tail (the
            // end of the whole input) instead of doing nothing.
            self.cursor = self.text.len();
            self.preferred_column = None;
            return;
        }
        let target_start = current_end + 1;
        let target_end = self.text[target_start..]
            .find('\n')
            .map(|index| target_start + index)
            .unwrap_or(self.text.len());
        let target_col = self
            .preferred_column
            .unwrap_or_else(|| self.current_display_column());
        self.cursor = byte_index_at_display_column(
            &self.text[target_start..target_end],
            target_start,
            target_col,
        );
        self.cursor = self.clamp_pos_to_nearest_boundary(self.cursor);
        self.preferred_column = Some(target_col);
    }

    fn backspace(&mut self) {
        let previous = self.prev_atomic_boundary(self.cursor);
        if previous < self.cursor {
            self.remove_range(previous, self.cursor);
        }
    }

    fn delete(&mut self) {
        let next = self.next_atomic_boundary(self.cursor);
        if next > self.cursor {
            self.remove_range(self.cursor, next);
        }
    }

    fn delete_backward_word(&mut self) {
        let start = self.beginning_of_previous_word();
        self.kill_buffer = self.remove_range(start, self.cursor);
    }

    fn delete_forward_word(&mut self) {
        let end = self.end_of_next_word();
        self.kill_buffer = self.remove_range(self.cursor, end);
    }

    fn kill_to_start_of_line(&mut self, multiline: bool) {
        let start = self.current_line_start();
        if self.cursor == start && multiline && start > 0 {
            self.kill_buffer = self.remove_range(start - 1, start);
        } else {
            self.kill_buffer = self.remove_range(start, self.cursor);
        }
    }

    fn kill_to_end_of_line(&mut self, multiline: bool) {
        let end = self.current_line_end();
        if self.cursor == end && multiline && end < self.text.len() {
            self.kill_buffer = self.remove_range(self.cursor, end + 1);
        } else {
            self.kill_buffer = self.remove_range(self.cursor, end);
        }
    }

    fn yank(&mut self) {
        if !self.kill_buffer.is_empty() {
            let text = self.kill_buffer.clone();
            self.insert_str(text.as_str());
        }
    }

    /// Removes the byte range `[start, end)` (expanding across atomic elements) and returns the removed text.
    pub fn remove_range(&mut self, start: usize, end: usize) -> String {
        let range = self.expand_range_to_element_boundaries(
            min(start, self.text.len())..min(end, self.text.len()),
        );
        if range.start >= range.end {
            return String::new();
        }
        let removed = self.text[range.clone()].to_string();
        self.text.replace_range(range.clone(), "");
        self.layout = Default::default();
        self.update_elements_after_replace(range.start, range.end, 0);
        self.cursor = self.clamp_pos_to_nearest_boundary(range.start);
        self.preferred_column = None;
        removed
    }

    fn current_line_index(&self) -> usize {
        self.logical_lines()
            .partition_point(|line| line.start <= self.cursor)
            .saturating_sub(1)
    }

    fn current_line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0)
    }

    fn current_line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map(|index| self.cursor + index)
            .unwrap_or(self.text.len())
    }

    fn beginning_of_line(&self, pos: usize) -> usize {
        let pos = min(pos, self.text.len());
        self.text[..pos]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0)
    }

    fn end_of_line(&self, pos: usize) -> usize {
        let pos = min(pos, self.text.len());
        self.text[pos..]
            .find('\n')
            .map(|index| pos + index)
            .unwrap_or(self.text.len())
    }

    fn current_display_column(&self) -> usize {
        if let Some((cursor, column)) = *self
            .layout
            .column
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            && cursor == self.cursor
        {
            return column;
        }
        let column = self.text[self.current_line_start()..self.cursor]
            .graphemes(true)
            .map(grapheme_display_width)
            .sum();
        *self
            .layout
            .column
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((self.cursor, column));
        column
    }

    fn beginning_of_previous_word(&self) -> usize {
        let mut pos = self.cursor;
        while pos > 0 {
            let start = self.prev_atomic_boundary(pos);
            if is_word_grapheme(&self.text[start..pos]) {
                break;
            }
            pos = start;
        }
        while pos > 0 {
            let start = self.prev_atomic_boundary(pos);
            if !is_word_grapheme(&self.text[start..pos]) {
                break;
            }
            pos = start;
        }
        self.adjust_pos_out_of_elements(pos, true)
    }

    fn end_of_next_word(&self) -> usize {
        let mut pos = self.cursor;
        while pos < self.text.len() {
            let end = self.next_atomic_boundary(pos);
            if is_word_grapheme(&self.text[pos..end]) {
                break;
            }
            pos = end;
        }
        while pos < self.text.len() {
            let end = self.next_atomic_boundary(pos);
            if !is_word_grapheme(&self.text[pos..end]) {
                break;
            }
            pos = end;
        }
        self.adjust_pos_out_of_elements(pos, false)
    }

    /// Inserts sanitized `text` at byte offset `at`, clamping to a valid character boundary.
    pub fn insert_str_at(&mut self, at: usize, text: &str) {
        let at = self.clamp_pos_for_insertion(at);
        let text = sanitize_editor_text(text);
        if text.is_empty() {
            return;
        }
        self.text.insert_str(at, &text);
        self.layout = Default::default();
        self.update_elements_after_replace(at, at, text.len());
        self.cursor = at + text.len();
        self.preferred_column = None;
    }

    fn find_element_containing(&self, pos: usize) -> Option<usize> {
        self.elements
            .iter()
            .position(|element| pos > element.range.start && pos < element.range.end)
    }

    fn clamp_pos_to_nearest_boundary(&self, mut pos: usize) -> usize {
        pos = min(pos, self.text.len());
        if let Some(index) = self.find_element_containing(pos) {
            let element = &self.elements[index];
            let dist_start = pos.saturating_sub(element.range.start);
            let dist_end = element.range.end.saturating_sub(pos);
            if dist_start <= dist_end {
                element.range.start
            } else {
                element.range.end
            }
        } else {
            pos
        }
    }

    fn clamp_pos_for_insertion(&self, pos: usize) -> usize {
        self.clamp_pos_to_nearest_boundary(pos)
    }

    fn expand_range_to_element_boundaries(&self, mut range: Range<usize>) -> Range<usize> {
        loop {
            let mut changed = false;
            for element in &self.elements {
                if element.range.start < range.end && element.range.end > range.start {
                    let next_start = min(range.start, element.range.start);
                    let next_end = max(range.end, element.range.end);
                    if next_start != range.start || next_end != range.end {
                        range.start = next_start;
                        range.end = next_end;
                        changed = true;
                    }
                }
            }
            if !changed {
                return range;
            }
        }
    }

    fn shift_elements(&mut self, at: usize, removed: usize, inserted: usize) {
        let end = at.saturating_add(removed);
        let delta = inserted as isize - removed as isize;
        self.elements
            .retain(|element| !(element.range.start >= at && element.range.end <= end));

        for element in &mut self.elements {
            if element.range.end <= at {
                continue;
            }
            if element.range.start >= end {
                element.range.start = ((element.range.start as isize) + delta) as usize;
                element.range.end = ((element.range.end as isize) + delta) as usize;
                continue;
            }

            let new_start = min(at, element.range.start);
            let tail = element.range.end.saturating_sub(end);
            element.range.start = new_start;
            element.range.end = at.saturating_add(inserted).saturating_add(tail);
        }
    }

    fn update_elements_after_replace(&mut self, start: usize, end: usize, inserted_len: usize) {
        self.shift_elements(start, end.saturating_sub(start), inserted_len);
    }

    fn prev_atomic_boundary(&self, pos: usize) -> usize {
        if pos == 0 {
            return 0;
        }
        if let Some(index) = self
            .elements
            .iter()
            .position(|element| pos > element.range.start && pos <= element.range.end)
        {
            return self.elements[index].range.start;
        }
        let boundary = previous_grapheme_boundary(self.text.as_str(), pos);
        if let Some(index) = self.find_element_containing(boundary) {
            self.elements[index].range.start
        } else {
            boundary
        }
    }

    fn next_atomic_boundary(&self, pos: usize) -> usize {
        if pos >= self.text.len() {
            return self.text.len();
        }
        if let Some(index) = self
            .elements
            .iter()
            .position(|element| pos >= element.range.start && pos < element.range.end)
        {
            return self.elements[index].range.end;
        }
        let boundary = next_grapheme_boundary(self.text.as_str(), pos);
        if let Some(index) = self.find_element_containing(boundary) {
            self.elements[index].range.end
        } else {
            boundary
        }
    }

    fn adjust_pos_out_of_elements(&self, pos: usize, prefer_start: bool) -> usize {
        if let Some(index) = self.find_element_containing(pos) {
            let element = &self.elements[index];
            if prefer_start {
                element.range.start
            } else {
                element.range.end
            }
        } else {
            pos
        }
    }
}

impl SearchPickerInput for Editor {
    fn text(&self) -> &str {
        self.text()
    }

    fn set_text(&mut self, text: String) {
        Self::set_text(self, text);
    }

    fn handle_line_input_key(&mut self, key: KeyEvent) {
        Self::handle_line_input_key(self, key);
    }
}

fn split_editor_lines_with_offsets(text: &str) -> Vec<Range<usize>> {
    let mut start = 0;
    let mut lines = Vec::new();
    for (index, ch) in text.char_indices() {
        if ch == '\n' {
            lines.push(start..index);
            start = index + 1;
        }
    }
    lines.push(start..text.len());
    lines
}

#[derive(Debug, Clone)]
struct WrappedEditorLine {
    range: Range<usize>,
    // Exact row bytes; visible rows no longer rescan the entire logical line.
    visible_range: Range<usize>,
    logical_line_index: usize,
    start_column: usize,
    end_column: usize,
}

fn wrapped_editor_lines(text: &str, width: u16) -> Vec<WrappedEditorLine> {
    let width = usize::from(width.max(1));
    let mut lines = Vec::new();
    for (logical_line_index, range) in split_editor_lines_with_offsets(text)
        .into_iter()
        .enumerate()
    {
        let line_text = &text[range.clone()];
        // Rows are placed by grapheme display width, not by an arithmetic
        // `row_index * width`. A wide (CJK / emoji) grapheme that would
        // straddle a wrap boundary is pushed onto the next row so it never
        // overflows the requested width or offsets the cursor. Each row keeps
        // the absolute start/end display column of its content.
        let mut start_column = 0_usize;
        let mut start_byte = range.start;
        let mut column = 0_usize;
        for (offset, grapheme) in line_text.grapheme_indices(true) {
            let grapheme_width = grapheme_display_width(grapheme);
            let row_width = column.saturating_sub(start_column);
            if row_width > 0 && row_width.saturating_add(grapheme_width) > width {
                lines.push(WrappedEditorLine {
                    range: range.clone(),
                    visible_range: start_byte..range.start + offset,
                    logical_line_index,
                    start_column,
                    end_column: column,
                });
                start_column = column;
                start_byte = range.start + offset;
            }
            column = column.saturating_add(grapheme_width);
        }
        // The final (possibly empty) row of the logical line.
        lines.push(WrappedEditorLine {
            range: range.clone(),
            visible_range: start_byte..range.end,
            logical_line_index,
            start_column,
            end_column: column,
        });
    }
    lines
}

fn previous_grapheme_boundary(text: &str, index: usize) -> usize {
    text[..index]
        .grapheme_indices(true)
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn byte_index_at_display_column(line: &str, offset: usize, target_column: usize) -> usize {
    let mut width = 0_usize;
    for (index, grapheme) in line.grapheme_indices(true) {
        let grapheme_width = grapheme_display_width(grapheme);
        if width.saturating_add(grapheme_width) > target_column {
            return offset + index;
        }
        width = width.saturating_add(grapheme_width);
    }
    offset + line.len()
}

/// Map a cursor position to the index of the visual (soft-wrapped) row that
/// holds the cursor within the wrapped line set for a logical line. The
/// cursor is expressed as an absolute byte offset into the buffer; the cursor
/// column is the display column of the cursor within its logical line.
///
/// Returns `None` when the logical line has no rows (empty buffer), which
/// callers treat as "no row to move within".
fn visual_row_index_for_cursor(
    lines: &[WrappedEditorLine],
    logical_line_index: usize,
    cursor_column: usize,
) -> Option<usize> {
    // Only rows belonging to the requested logical line are candidates; a
    // wrapped line's `start_column`/`end_column` are absolute within that
    // logical line, so we can compare directly against the cursor column.
    let mut index = 0_usize;
    for (row_index, row) in lines.iter().enumerate() {
        if row.logical_line_index != logical_line_index {
            continue;
        }
        if row.end_column == 0 {
            // Empty row (empty logical line): the cursor sits on it.
            return Some(row_index);
        }
        if cursor_column >= row.start_column && cursor_column < row.end_column {
            return Some(row_index);
        }
        index = row_index;
    }
    // The cursor is at or past the last row's end column.
    if lines
        .iter()
        .any(|row| row.logical_line_index == logical_line_index)
    {
        Some(index)
    } else {
        None
    }
}

fn slice_display_window_styled(
    text: &str,
    range: Range<usize>,
    start_column: usize,
    end_column: usize,
    elements: &[EditorElement],
) -> Line<'static> {
    if end_column <= start_column {
        return Line::default();
    }

    let line_text = &text[range.clone()];
    let mut current_column = 0_usize;
    let mut current_style: Option<Style> = None;
    let mut current_segment = String::new();
    let mut spans = Vec::new();

    for (offset, grapheme) in line_text.grapheme_indices(true) {
        let grapheme_width = grapheme_display_width(grapheme);
        let next_column = current_column.saturating_add(grapheme_width);
        if next_column <= start_column {
            current_column = next_column;
            continue;
        }
        if current_column >= end_column
            || (current_column >= start_column && next_column > end_column)
        {
            break;
        }

        let absolute_start = range.start + offset;
        let absolute_end = absolute_start + grapheme.len();
        let style = if elements
            .iter()
            .any(|element| element.range.start < absolute_end && element.range.end > absolute_start)
        {
            Style::default()
                .fg(crate::theme::accent_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        if !current_segment.is_empty() && current_style.is_some_and(|current| style != current) {
            spans.push(Span::styled(
                std::mem::take(&mut current_segment),
                current_style.unwrap_or_default(),
            ));
        }
        current_style = Some(style);
        if current_column < start_column {
            // Keep the visible cells of the clipped grapheme empty so that
            // the following text stays aligned with the cursor's columns.
            let visible_width = next_column.min(end_column) - start_column;
            current_segment.extend(std::iter::repeat_n(' ', visible_width));
        } else {
            current_segment.push_str(grapheme);
        }
        current_column = next_column;
    }

    if !current_segment.is_empty() {
        spans.push(Span::styled(
            current_segment,
            current_style.unwrap_or_default(),
        ));
    }

    if spans.is_empty() {
        Line::from("")
    } else {
        Line::from(spans)
    }
}

/// Terminal-safe display text for the editor buffer.
///
/// Shares the multiline display sanitizer so the editor never
/// stores bytes that ratatui's buffer renderer drops or that make the
/// terminal's visible output disagree with the width math used for cursor
/// placement. The transcript sanitizes external content before display; the
/// editor applies the same policy at every mutation entry point (typing,
/// paste, history recall, attachment insertion) so the stored buffer is
/// always exactly what is rendered and measured.
///
/// Public so composer code can sanitize generated placeholders with the same
/// policy before storing them as composer-item placeholders; otherwise an
/// i18n placeholder that carries characters the editor strips (for example
/// Unicode bidi isolation marks around interpolated variables) would never
/// match the editor element text and the attachment would be dropped.
pub fn sanitize_editor_text(text: &str) -> String {
    crate::text::sanitize_terminal_text(text).replace('\t', "    ")
}

fn is_altgr(modifiers: KeyModifiers) -> bool {
    cfg!(windows)
        && modifiers.contains(KeyModifiers::CONTROL)
        && modifiers.contains(KeyModifiers::ALT)
}

fn is_word_grapheme(grapheme: &str) -> bool {
    grapheme.chars().any(|ch| ch == '_' || ch.is_alphanumeric())
}
