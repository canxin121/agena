//! Shared state for list-based workbenches.

use crate::SelectableListState;

#[derive(Debug, Clone)]
/// State of a list workbench.
pub struct ListWorkbenchState<TItem, TEditor> {
    pub title: String,
    pub footer: String,
    pub list: SelectableListState<TItem>,
    pub editor: Option<TEditor>,
}

impl<TItem, TEditor> ListWorkbenchState<TItem, TEditor> {
    /// Creates a new `ListWorkbenchState` with title, footer, and selectable list.
    pub fn new(title: String, footer: String, list: SelectableListState<TItem>) -> Self {
        Self {
            title,
            footer,
            list,
            editor: None,
        }
    }
}
