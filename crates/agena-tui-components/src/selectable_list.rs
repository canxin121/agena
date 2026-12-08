//! Selectable list widget.

use crossterm::event::KeyEvent;

use crate::{NavigationAction, navigation_action, structural_navigation_action};

use crate::selection::{
    clamp_selected_index, clamped_selected_index, move_selected_index, move_selected_index_end,
    move_selected_index_home, move_selected_index_page,
};

#[derive(Debug, Clone)]
/// State of a selectable list.
pub struct SelectableListState<T> {
    pub items: Vec<T>,
    pub selected: usize,
}

impl<T> Default for SelectableListState<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            selected: 0,
        }
    }
}

impl<T> SelectableListState<T> {
    /// Creates a `SelectableListState` with `items` and an initial clamped selection.
    pub fn new(items: Vec<T>, selected: usize) -> Self {
        let selected = clamped_selected_index(selected, items.len());
        Self { items, selected }
    }

    /// Returns a reference to the currently selected item, if any.
    pub fn selected_item(&self) -> Option<&T> {
        self.items.get(self.selected)
    }

    /// Returns a mutable reference to the currently selected item, if any.
    pub fn selected_item_mut(&mut self) -> Option<&mut T> {
        self.items.get_mut(self.selected)
    }

    /// Clamps the selected index to remain within the item list.
    pub fn clamp_selection(&mut self) {
        clamp_selected_index(&mut self.selected, self.items.len());
    }

    /// Moves selection by `delta` rows.
    pub fn move_selection(&mut self, delta: isize) {
        move_selected_index(&mut self.selected, self.items.len(), delta);
    }

    /// Moves selection by `delta` pages of `page_size`.
    pub fn move_selection_page(&mut self, delta: isize, page_size: usize) {
        move_selected_index_page(&mut self.selected, self.items.len(), delta, page_size);
    }

    /// Moves selection to the first item.
    pub fn move_selection_home(&mut self) {
        move_selected_index_home(&mut self.selected);
    }

    /// Moves selection to the last item.
    pub fn move_selection_end(&mut self) {
        move_selected_index_end(&mut self.selected, self.items.len());
    }

    /// Handles a navigation `KeyEvent`, returning `true` if selection was updated.
    pub fn handle_navigation_key(&mut self, key: KeyEvent, page_size: usize) -> bool {
        self.handle_navigation_action(navigation_action(key), page_size)
    }

    /// Handles non-character structural navigation keys, returning `true` if handled.
    pub fn handle_structural_navigation_key(&mut self, key: KeyEvent, page_size: usize) -> bool {
        self.handle_navigation_action(structural_navigation_action(key), page_size)
    }

    fn handle_navigation_action(
        &mut self,
        action: Option<NavigationAction>,
        page_size: usize,
    ) -> bool {
        match action {
            Some(NavigationAction::PageUp) => {
                self.move_selection_page(-1, page_size);
                true
            }
            Some(NavigationAction::PageDown) => {
                self.move_selection_page(1, page_size);
                true
            }
            Some(NavigationAction::Home) => {
                self.move_selection_home();
                true
            }
            Some(NavigationAction::End) => {
                self.move_selection_end();
                true
            }
            Some(NavigationAction::Up) => {
                self.move_selection(-1);
                true
            }
            Some(NavigationAction::Down) => {
                self.move_selection(1);
                true
            }
            _ => false,
        }
    }
}
