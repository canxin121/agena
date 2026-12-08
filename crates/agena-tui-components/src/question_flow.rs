//! Question flow state machine (multi-step prompts).

use crate::selection::SelectionCursor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Screen of the question flow.
pub enum QuestionFlowScreen {
    Question,
    Review,
}

#[derive(Debug, Clone)]
/// State of the question flow.
pub struct QuestionFlowState {
    question: SelectionCursor,
    option: SelectionCursor,
    screen: QuestionFlowScreen,
}

impl Default for QuestionFlowState {
    fn default() -> Self {
        Self {
            question: SelectionCursor::default(),
            option: SelectionCursor::default(),
            screen: QuestionFlowScreen::Question,
        }
    }
}

impl QuestionFlowState {
    /// Creates a `QuestionFlowState` initialized with question/option indices and screen.
    pub fn new(
        selected_question: usize,
        selected_option: usize,
        screen: QuestionFlowScreen,
    ) -> Self {
        Self {
            question: SelectionCursor::new(selected_question),
            option: SelectionCursor::new(selected_option),
            screen,
        }
    }

    /// Returns the currently active `QuestionFlowScreen`.
    pub fn screen(&self) -> QuestionFlowScreen {
        self.screen
    }

    /// Sets the active `QuestionFlowScreen`.
    pub fn set_screen(&mut self, screen: QuestionFlowScreen) {
        self.screen = screen;
    }

    /// Returns the index of the currently selected question.
    pub fn selected_question(&self) -> usize {
        self.question.selected
    }

    /// Returns the index of the currently selected option.
    pub fn selected_option(&self) -> usize {
        self.option.selected
    }

    /// Sets the selected question index directly.
    pub fn set_selected_question(&mut self, index: usize) {
        self.question.selected = index;
    }

    /// Sets the selected option index directly.
    pub fn set_selected_option(&mut self, index: usize) {
        self.option.selected = index;
    }

    /// Resets question/option selection and returns to the question screen.
    pub fn clear(&mut self) {
        self.question.selected = 0;
        self.option.selected = 0;
        self.screen = QuestionFlowScreen::Question;
    }

    /// Focuses question `index` clamped to `question_count` and switches to the question screen.
    pub fn focus_question(&mut self, index: usize, question_count: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.screen = QuestionFlowScreen::Question;
        self.question.selected = index;
        self.question.clamp(question_count);
    }

    /// Switches to the review screen when at least one question exists.
    pub fn focus_review(&mut self, question_count: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.screen = QuestionFlowScreen::Review;
        self.question.clamp(question_count);
    }

    /// Moves the selected question index by `delta` within `question_count`.
    pub fn move_question(&mut self, question_count: usize, delta: isize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.question.move_by(question_count, delta);
    }

    /// Moves the selected question index by `delta` pages of `page_size`.
    pub fn move_question_page(&mut self, question_count: usize, delta: isize, page_size: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.question.move_page(question_count, delta, page_size);
    }

    /// Moves focus to the first question.
    pub fn move_question_home(&mut self, question_count: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.question.move_home();
    }

    /// Moves focus to the last question.
    pub fn move_question_end(&mut self, question_count: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.question.move_end(question_count);
    }

    /// Clamps the selected question index to remain within `question_count`.
    pub fn clamp_questions(&mut self, question_count: usize) {
        if question_count == 0 {
            self.clear();
            return;
        }
        self.question.clamp(question_count);
    }

    /// Moves the selected option index by `delta` within `option_count`.
    pub fn move_option(&mut self, option_count: usize, delta: isize) {
        self.option.move_by(option_count, delta);
    }

    /// Moves option selection to the first option.
    pub fn move_option_home(&mut self) {
        self.option.move_home();
    }

    /// Moves option selection to the last option.
    pub fn move_option_end(&mut self, option_count: usize) {
        self.option.move_end(option_count);
    }

    /// Clamps the selected option index to remain within `option_count`.
    pub fn clamp_options(&mut self, option_count: usize) {
        self.option.clamp(option_count);
    }
}
