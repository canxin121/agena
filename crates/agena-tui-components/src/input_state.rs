//! Input state and reducer.

use crossterm::event::KeyEvent;

use crate::{Editor, InputDialogAction, input_dialog_action};

#[derive(Debug, Clone)]
/// State of the input dialog.
pub struct InputDialogState<TAction> {
    pub title: String,
    pub prompt: String,
    pub input: Editor,
    pub action: TAction,
}

impl<TAction> InputDialogState<TAction> {
    /// Creates a new `InputDialogState` with title, prompt, editor, and submit action.
    pub fn new(title: String, prompt: String, input: Editor, action: TAction) -> Self {
        Self {
            title,
            prompt,
            input,
            action,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of an input dialog key.
pub enum InputDialogKeyResult<TAction> {
    Continue,
    Close,
    Submit(TAction, String),
}

/// Handles a `KeyEvent` for an `InputDialogState` and returns the resulting outcome.
pub fn drive_input_dialog_key<TAction: Clone>(
    dialog: &mut InputDialogState<TAction>,
    key: KeyEvent,
) -> InputDialogKeyResult<TAction> {
    match input_dialog_action(key, false) {
        Some(InputDialogAction::Close) => InputDialogKeyResult::Close,
        Some(InputDialogAction::Submit) => {
            InputDialogKeyResult::Submit(dialog.action.clone(), dialog.input.text().to_string())
        }
        _ => {
            dialog.input.handle_line_input_key(key);
            InputDialogKeyResult::Continue
        }
    }
}
