//! Scroll position state and scrolling helpers.

use crossterm::event::KeyEvent;

use crate::{NavigationAction, navigation_action, structural_navigation_action};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
/// Scroll position state.
pub struct ScrollState {
    pub scroll: u16,
}

impl ScrollState {
    /// Creates a `ScrollState` initialized to `scroll`.
    pub fn new(scroll: u16) -> Self {
        Self { scroll }
    }

    /// Clamps the scroll offset so it does not exceed `max_scroll`.
    pub fn clamp(&mut self, max_scroll: u16) {
        self.scroll = self.scroll.min(max_scroll);
    }

    /// Adjusts the scroll offset by `delta`, clamped to `[0, max_scroll]`.
    pub fn move_by(&mut self, delta: i16, max_scroll: u16) {
        let next = i32::from(self.scroll) + i32::from(delta);
        self.scroll = next.clamp(0, i32::from(max_scroll)) as u16;
    }

    /// Scrolls by `delta` pages of `page_size`, clamped to `[0, max_scroll]`.
    pub fn move_page(&mut self, delta: i16, page_size: u16, max_scroll: u16) {
        let step = delta.saturating_mul(page_size.max(1) as i16);
        self.move_by(step, max_scroll);
    }

    /// Resets the scroll offset to the top (`0`).
    pub fn move_home(&mut self) {
        self.scroll = 0;
    }

    /// Moves the scroll offset to `max_scroll`.
    pub fn move_end(&mut self, max_scroll: u16) {
        self.scroll = max_scroll;
    }

    /// Applies a navigation `KeyEvent` to this scroll state, returning `true` if handled.
    pub fn handle_navigation_key(
        &mut self,
        key: KeyEvent,
        max_scroll: u16,
        page_size: u16,
    ) -> bool {
        self.handle_navigation_action(navigation_action(key), max_scroll, page_size)
    }

    /// Applies non-character structural navigation keys to this scroll state, returning `true` if handled.
    pub fn handle_structural_navigation_key(
        &mut self,
        key: KeyEvent,
        max_scroll: u16,
        page_size: u16,
    ) -> bool {
        self.handle_navigation_action(structural_navigation_action(key), max_scroll, page_size)
    }

    fn handle_navigation_action(
        &mut self,
        action: Option<NavigationAction>,
        max_scroll: u16,
        page_size: u16,
    ) -> bool {
        match action {
            Some(NavigationAction::Up) => {
                self.move_by(-1, max_scroll);
                true
            }
            Some(NavigationAction::Down) => {
                self.move_by(1, max_scroll);
                true
            }
            Some(NavigationAction::PageUp) => {
                self.move_page(-1, page_size, max_scroll);
                true
            }
            Some(NavigationAction::PageDown) => {
                self.move_page(1, page_size, max_scroll);
                true
            }
            Some(NavigationAction::Home) => {
                self.move_home();
                true
            }
            Some(NavigationAction::End) => {
                self.move_end(max_scroll);
                true
            }
            _ => false,
        }
    }
}
