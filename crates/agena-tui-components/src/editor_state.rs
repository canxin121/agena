//! Editor state and reducer.

use crossterm::event::KeyEvent;

use crate::{Editor, InputDialogAction, input_dialog_action};

#[derive(Debug, Clone)]
/// State of the editor dialog.
pub struct EditorDialogState<TAction> {
    pub title: String,
    pub prompt: String,
    pub footer: String,
    pub multiline: bool,
    pub input: Editor,
    pub action: TAction,
}

impl<TAction> EditorDialogState<TAction> {
    /// Creates a new `EditorDialogState` with title, prompt, editor buffer, and submit action.
    pub fn new(
        title: String,
        prompt: String,
        footer: String,
        multiline: bool,
        input: Editor,
        action: TAction,
    ) -> Self {
        Self {
            title,
            prompt,
            footer,
            multiline,
            input,
            action,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of an editor dialog key.
pub enum EditorDialogKeyResult<TAction> {
    Continue,
    Close,
    Submit(TAction, String),
}

/// Handles a `KeyEvent` for an `EditorDialogState` and returns the resulting dialog outcome.
pub fn drive_editor_dialog_key<TAction: Clone>(
    editor: &mut EditorDialogState<TAction>,
    key: KeyEvent,
) -> EditorDialogKeyResult<TAction> {
    if input_dialog_action(key, editor.multiline) == Some(InputDialogAction::Close) {
        return EditorDialogKeyResult::Close;
    }

    if editor.multiline {
        if input_dialog_action(key, true) == Some(InputDialogAction::Submit) {
            return EditorDialogKeyResult::Submit(
                editor.action.clone(),
                editor.input.text().to_string(),
            );
        }
        editor.input.handle_multiline_input_key(key);
        return EditorDialogKeyResult::Continue;
    }

    match input_dialog_action(key, false) {
        Some(InputDialogAction::Submit) => {
            EditorDialogKeyResult::Submit(editor.action.clone(), editor.input.text().to_string())
        }
        _ => {
            editor.input.handle_line_input_key(key);
            EditorDialogKeyResult::Continue
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    #[test]
    fn multiline_save_submits_empty_and_exact_text() {
        for text in ["", "  first line\nsecond line\n"] {
            let mut editor = EditorDialogState::new(
                String::new(),
                String::new(),
                String::new(),
                true,
                Editor::from_text(text.to_owned()),
                7,
            );
            assert_eq!(
                drive_editor_dialog_key(
                    &mut editor,
                    KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                ),
                EditorDialogKeyResult::Submit(7, text.to_owned())
            );
        }
    }
}
