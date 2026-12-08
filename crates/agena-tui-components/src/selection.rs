//! Selection state primitives.

use crossterm::event::KeyEvent;

use crate::{NavigationAction, navigation_action, structural_navigation_action};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
/// A selection cursor.
pub struct SelectionCursor {
    pub selected: usize,
}

impl SelectionCursor {
    /// Creates a `SelectionCursor` initialized to `selected`.
    pub fn new(selected: usize) -> Self {
        Self { selected }
    }

    /// Clamps the cursor index to remain within `item_count`.
    pub fn clamp(&mut self, item_count: usize) {
        clamp_selected_index(&mut self.selected, item_count);
    }

    /// Moves the cursor by `delta` within `item_count`.
    pub fn move_by(&mut self, item_count: usize, delta: isize) {
        move_selected_index(&mut self.selected, item_count, delta);
    }

    /// Moves the cursor by `delta` pages of `page_size` within `item_count`.
    pub fn move_page(&mut self, item_count: usize, delta: isize, page_size: usize) {
        move_selected_index_page(&mut self.selected, item_count, delta, page_size);
    }

    /// Moves the cursor to index `0`.
    pub fn move_home(&mut self) {
        move_selected_index_home(&mut self.selected);
    }

    /// Moves the cursor to the last valid index in `item_count`.
    pub fn move_end(&mut self, item_count: usize) {
        move_selected_index_end(&mut self.selected, item_count);
    }

    /// Applies a navigation `KeyEvent` to this cursor, returning `true` if handled.
    pub fn handle_navigation_key(
        &mut self,
        key: KeyEvent,
        item_count: usize,
        page_size: usize,
    ) -> bool {
        self.handle_navigation_action(navigation_action(key), item_count, page_size)
    }

    /// Applies non-character structural navigation keys to this cursor, returning `true` if handled.
    pub fn handle_structural_navigation_key(
        &mut self,
        key: KeyEvent,
        item_count: usize,
        page_size: usize,
    ) -> bool {
        self.handle_navigation_action(structural_navigation_action(key), item_count, page_size)
    }

    fn handle_navigation_action(
        &mut self,
        action: Option<NavigationAction>,
        item_count: usize,
        page_size: usize,
    ) -> bool {
        match action {
            Some(NavigationAction::PageUp) => {
                self.move_page(item_count, -1, page_size);
                true
            }
            Some(NavigationAction::PageDown) => {
                self.move_page(item_count, 1, page_size);
                true
            }
            Some(NavigationAction::Home) => {
                self.move_home();
                true
            }
            Some(NavigationAction::End) => {
                self.move_end(item_count);
                true
            }
            Some(NavigationAction::Up) => {
                self.move_by(item_count, -1);
                true
            }
            Some(NavigationAction::Down) => {
                self.move_by(item_count, 1);
                true
            }
            _ => false,
        }
    }
}

/// Clamps `selected` in place to remain within `item_count`.
pub fn clamp_selected_index(selected: &mut usize, item_count: usize) {
    *selected = clamped_selected_index(*selected, item_count);
}

/// Returns `selected` clamped to `[0, item_count - 1]`, or `0` when empty.
pub fn clamped_selected_index(selected: usize, item_count: usize) -> usize {
    if item_count == 0 {
        0
    } else {
        selected.min(item_count.saturating_sub(1))
    }
}

/// Moves `selected` in place by `delta` within `item_count`.
pub fn move_selected_index(selected: &mut usize, item_count: usize, delta: isize) {
    if item_count == 0 {
        *selected = 0;
        return;
    }
    let current = *selected as isize;
    let last = item_count.saturating_sub(1) as isize;
    *selected = current.saturating_add(delta).clamp(0, last) as usize;
}

/// Moves `selected` in place by `delta` pages of `page_size` within `item_count`.
pub fn move_selected_index_page(
    selected: &mut usize,
    item_count: usize,
    delta: isize,
    page_size: usize,
) {
    move_selected_index(
        selected,
        item_count,
        delta.saturating_mul(page_size.max(1) as isize),
    );
}

/// Resets `selected` to `0`.
pub fn move_selected_index_home(selected: &mut usize) {
    *selected = 0;
}

/// Sets `selected` to the last valid index in `item_count`, or `0` when empty.
pub fn move_selected_index_end(selected: &mut usize, item_count: usize) {
    if item_count == 0 {
        *selected = 0;
    } else {
        *selected = item_count.saturating_sub(1);
    }
}
