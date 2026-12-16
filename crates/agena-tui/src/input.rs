//! Configurable composer input policy.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A key chord (modifiers plus key).
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    /// Creates a `KeyChord` from a `KeyCode` and `KeyModifiers`.
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    /// Returns `true` if `event` has the same key code and modifiers as this chord.
    ///
    /// For `Ctrl+<letter>` chords without `Shift`, ASCII letter case is ignored
    /// so CapsLock or Windows ConPTY uppercase control events still match.
    pub fn matches(&self, event: &KeyEvent) -> bool {
        if event.modifiers != self.modifiers {
            return false;
        }
        if self.modifiers.contains(KeyModifiers::CONTROL)
            && !self.modifiers.contains(KeyModifiers::SHIFT)
            && let (KeyCode::Char(expected), KeyCode::Char(actual)) = (self.code, event.code)
            && expected.is_ascii_alphabetic()
            && actual.is_ascii_alphabetic()
        {
            return expected.eq_ignore_ascii_case(&actual);
        }
        event.code == self.code
    }
}

#[derive(Debug, Clone)]
/// Key bindings of the composer.
pub struct ComposerKeyBindings {
    pub submit: Vec<KeyChord>,
    pub steer: Vec<KeyChord>,
    pub newline: Vec<KeyChord>,
    pub edit_queue: Vec<KeyChord>,
    pub cancel_pending: Vec<KeyChord>,
    pub clear_input: Vec<KeyChord>,
    pub focus_items: Vec<KeyChord>,
    pub insert_content: Vec<KeyChord>,
    pub attach_file: Vec<KeyChord>,
    pub external_editor: Vec<KeyChord>,
    pub attach_clipboard_image: Vec<KeyChord>,
    pub open_pending_user_input: Vec<KeyChord>,
    pub open_pending_permission: Vec<KeyChord>,
}

impl Default for ComposerKeyBindings {
    fn default() -> Self {
        Self {
            // Enter sends when idle and queues behind active work when busy.
            // Alt+Enter is the explicit "send now" action: it steers an active
            // native or external agent instead of waiting behind the current turn.
            submit: vec![
                KeyChord::new(KeyCode::Enter, KeyModifiers::empty()),
                KeyChord::new(KeyCode::Enter, KeyModifiers::CONTROL),
            ],
            steer: vec![KeyChord::new(KeyCode::Enter, KeyModifiers::ALT)],
            newline: vec![KeyChord::new(KeyCode::Enter, KeyModifiers::SHIFT)],
            edit_queue: vec![KeyChord::new(KeyCode::Char('p'), KeyModifiers::CONTROL)],
            cancel_pending: vec![KeyChord::new(KeyCode::Char('x'), KeyModifiers::CONTROL)],
            clear_input: vec![KeyChord::new(KeyCode::Char('c'), KeyModifiers::CONTROL)],
            focus_items: vec![KeyChord::new(KeyCode::Char('g'), KeyModifiers::CONTROL)],
            insert_content: vec![KeyChord::new(KeyCode::Char('a'), KeyModifiers::CONTROL)],
            attach_file: vec![KeyChord::new(KeyCode::Char('o'), KeyModifiers::CONTROL)],
            external_editor: vec![KeyChord::new(KeyCode::Char('e'), KeyModifiers::CONTROL)],
            attach_clipboard_image: vec![KeyChord::new(KeyCode::Char('t'), KeyModifiers::CONTROL)],
            open_pending_user_input: vec![KeyChord::new(KeyCode::Char('r'), KeyModifiers::CONTROL)],
            open_pending_permission: vec![KeyChord::new(KeyCode::Char('l'), KeyModifiers::CONTROL)],
        }
    }
}

impl ComposerKeyBindings {
    /// Maps a terminal `KeyEvent` to a `ComposerAction` if any binding matches.
    pub fn match_action(&self, event: &KeyEvent) -> Option<ComposerAction> {
        if self.submit.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::Submit);
        }
        if self.newline.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::Newline);
        }
        if self.clear_input.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::ClearInput);
        }
        if self
            .open_pending_user_input
            .iter()
            .any(|chord| chord.matches(event))
        {
            return Some(ComposerAction::OpenPendingUserInput);
        }
        if self
            .open_pending_permission
            .iter()
            .any(|chord| chord.matches(event))
        {
            return Some(ComposerAction::OpenPendingPermission);
        }
        if self.attach_file.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::AttachFile);
        }
        if self.insert_content.iter().any(|chord| chord.matches(event))
            || self.matches_legacy_ctrl_char(&self.insert_content, event, 'a', '\u{0001}')
        {
            return Some(ComposerAction::InsertContent);
        }
        if self
            .external_editor
            .iter()
            .any(|chord| chord.matches(event))
        {
            return Some(ComposerAction::ExternalEditor);
        }
        if self
            .attach_clipboard_image
            .iter()
            .any(|chord| chord.matches(event))
        {
            return Some(ComposerAction::AttachImage);
        }
        if self.focus_items.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::FocusItems);
        }
        if self.steer.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::Steer);
        }
        if self.edit_queue.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::EditQueue);
        }
        if self.cancel_pending.iter().any(|chord| chord.matches(event)) {
            return Some(ComposerAction::CancelPending);
        }
        None
    }

    /// In terminals without an enhanced keyboard protocol (e.g. default tmux,
    /// mobile SSH clients, or legacy ANSI terminals), Ctrl+<letter> can arrive
    /// as a raw ASCII control byte. Preserve configured Ctrl bindings in both
    /// encodings.
    fn matches_legacy_ctrl_char(
        &self,
        bindings: &[KeyChord],
        event: &KeyEvent,
        letter: char,
        control_char: char,
    ) -> bool {
        event.code == KeyCode::Char(control_char)
            && event.modifiers.is_empty()
            && bindings.iter().any(|chord| {
                chord.code == KeyCode::Char(letter) && chord.modifiers == KeyModifiers::CONTROL
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Action bound to a composer key.
pub enum ComposerAction {
    Submit,
    Steer,
    Newline,
    EditQueue,
    CancelPending,
    ClearInput,
    FocusItems,
    InsertContent,
    AttachFile,
    ExternalEditor,
    AttachImage,
    OpenPendingUserInput,
    OpenPendingPermission,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keybindings_map_enter_to_send_and_alt_enter_to_steer() {
        let kb = ComposerKeyBindings::default();
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(ComposerAction::Submit)
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            Some(ComposerAction::Steer)
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            Some(ComposerAction::Submit)
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            Some(ComposerAction::Newline)
        );
        // Ctrl+S and Ctrl+J are not composer shortcuts; legacy control bytes
        // for them must not sneak back in either.
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Char('S'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(
                KeyCode::Char('\u{0013}'),
                KeyModifiers::NONE
            )),
            None
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(KeyCode::Char('J'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            kb.match_action(&KeyEvent::new(
                KeyCode::Char('\u{000a}'),
                KeyModifiers::NONE
            )),
            None
        );
    }
}
