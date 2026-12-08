//! Dashboard selection state.

use crate::selection::SelectionCursor;

#[derive(Debug, Clone)]
/// Selection state of the dashboard.
pub struct DashboardSelectionState<TFocus>
where
    TFocus: Copy + Eq,
{
    focus_order: [TFocus; 3],
    focus: TFocus,
    top: SelectionCursor,
    left: SelectionCursor,
    right: SelectionCursor,
}

impl<TFocus> DashboardSelectionState<TFocus>
where
    TFocus: Copy + Eq,
{
    /// Creates a three-pane dashboard selection state with the given focus cycle and initial focus.
    pub fn new(
        focus_order: [TFocus; 3],
        focus: TFocus,
        top_selected: usize,
        left_selected: usize,
        right_selected: usize,
    ) -> Self {
        Self {
            focus_order,
            focus,
            top: SelectionCursor::new(top_selected),
            left: SelectionCursor::new(left_selected),
            right: SelectionCursor::new(right_selected),
        }
    }

    /// Returns the currently focused dashboard pane.
    pub fn focus(&self) -> TFocus {
        self.focus
    }

    /// Sets the currently focused dashboard pane.
    pub fn set_focus(&mut self, focus: TFocus) {
        self.focus = focus;
    }

    /// Advances focus to the next pane in `focus_order`.
    pub fn next_focus(&mut self) {
        self.focus = if self.focus == self.focus_order[0] {
            self.focus_order[1]
        } else if self.focus == self.focus_order[1] {
            self.focus_order[2]
        } else {
            self.focus_order[0]
        };
    }

    /// Moves focus to the previous pane in `focus_order`.
    pub fn prev_focus(&mut self) {
        self.focus = if self.focus == self.focus_order[0] {
            self.focus_order[2]
        } else if self.focus == self.focus_order[1] {
            self.focus_order[0]
        } else {
            self.focus_order[1]
        };
    }

    /// Returns the selected index in the top pane.
    pub fn top_selected(&self) -> usize {
        self.top.selected
    }

    /// Returns the selected index in the left pane.
    pub fn left_selected(&self) -> usize {
        self.left.selected
    }

    /// Returns the selected index in the right pane.
    pub fn right_selected(&self) -> usize {
        self.right.selected
    }

    /// Sets the selected index in the top pane.
    pub fn set_top_selected(&mut self, selected: usize) {
        self.top.selected = selected;
    }

    /// Sets the selected index in the left pane.
    pub fn set_left_selected(&mut self, selected: usize) {
        self.left.selected = selected;
    }

    /// Sets the selected index in the right pane.
    pub fn set_right_selected(&mut self, selected: usize) {
        self.right.selected = selected;
    }

    /// Clamps the top pane selection to remain within `item_count`.
    pub fn clamp_top(&mut self, item_count: usize) {
        self.top.clamp(item_count);
    }

    /// Clamps the left pane selection to remain within `item_count`.
    pub fn clamp_left(&mut self, item_count: usize) {
        self.left.clamp(item_count);
    }

    /// Clamps the right pane selection to remain within `item_count`.
    pub fn clamp_right(&mut self, item_count: usize) {
        self.right.clamp(item_count);
    }

    /// Moves the top pane selection by `delta` within `item_count`.
    pub fn move_top(&mut self, item_count: usize, delta: isize) {
        self.top.move_by(item_count, delta);
    }

    /// Moves the left pane selection by `delta` within `item_count`.
    pub fn move_left(&mut self, item_count: usize, delta: isize) {
        self.left.move_by(item_count, delta);
    }

    /// Moves the right pane selection by `delta` within `item_count`.
    pub fn move_right(&mut self, item_count: usize, delta: isize) {
        self.right.move_by(item_count, delta);
    }

    /// Moves the top pane selection by `delta` pages of `page_size`.
    pub fn move_top_page(&mut self, item_count: usize, delta: isize, page_size: usize) {
        self.top.move_page(item_count, delta, page_size);
    }

    /// Moves the left pane selection by `delta` pages of `page_size`.
    pub fn move_left_page(&mut self, item_count: usize, delta: isize, page_size: usize) {
        self.left.move_page(item_count, delta, page_size);
    }

    /// Moves the right pane selection by `delta` pages of `page_size`.
    pub fn move_right_page(&mut self, item_count: usize, delta: isize, page_size: usize) {
        self.right.move_page(item_count, delta, page_size);
    }

    /// Moves the top pane selection to the first item.
    pub fn move_top_home(&mut self) {
        self.top.move_home();
    }

    /// Moves the left pane selection to the first item.
    pub fn move_left_home(&mut self) {
        self.left.move_home();
    }

    /// Moves the right pane selection to the first item.
    pub fn move_right_home(&mut self) {
        self.right.move_home();
    }

    /// Moves the top pane selection to the last item.
    pub fn move_top_end(&mut self, item_count: usize) {
        self.top.move_end(item_count);
    }

    /// Moves the left pane selection to the last item.
    pub fn move_left_end(&mut self, item_count: usize) {
        self.left.move_end(item_count);
    }

    /// Moves the right pane selection to the last item.
    pub fn move_right_end(&mut self, item_count: usize) {
        self.right.move_end(item_count);
    }
}
