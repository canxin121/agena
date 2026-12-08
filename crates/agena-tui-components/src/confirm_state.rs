//! Confirm dialog state and reducer.

#[derive(Debug, Clone)]
/// State of a confirm dialog.
pub struct ConfirmDialogState<TAction> {
    pub title: String,
    pub body_lines: Vec<String>,
    pub footer: String,
    pub action: TAction,
}

impl<TAction> ConfirmDialogState<TAction> {
    /// Creates a new `ConfirmDialogState` with title, body lines, footer, and confirmation action.
    pub fn new(title: String, body_lines: Vec<String>, footer: String, action: TAction) -> Self {
        Self {
            title,
            body_lines,
            footer,
            action,
        }
    }
}
