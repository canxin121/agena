use crossterm::event::{KeyCode as K, KeyEvent};

use super::{
    KeyAction as A, KeyContext, only_ctrl, only_ctrl_shift, only_shift, tab_navigation_action,
    unmodified, unmodified_or_shift,
};

pub(super) fn resolve(context: KeyContext, key: KeyEvent) -> Option<A> {
    match context {
        KeyContext::Global => match key.code {
            K::Char('b') if only_ctrl(key) => Some(A::OpenBot),
            K::Char('g') if only_ctrl(key) => Some(A::OpenHub),
            K::Char('c') if only_ctrl(key) => Some(A::Interrupt),
            K::Char('.') if only_ctrl(key) => Some(A::StopRun),
            K::Char('h') if only_ctrl(key) => Some(A::Help),
            K::Char('\u{0008}') if unmodified(key) => Some(A::Help),
            _ => None,
        },
        KeyContext::Main => match key.code {
            K::Char(']') if only_ctrl(key) => Some(A::ToggleSessionWork),
            K::Char('/') if unmodified(key) => Some(A::SearchForward),
            K::Char('?') if unmodified_or_shift(key) => Some(A::SearchBackward),
            K::Char('N') if unmodified_or_shift(key) => Some(A::SearchPrevious),
            K::Char('n') if only_ctrl(key) => Some(A::New),
            K::Char('n') if unmodified(key) => Some(A::SearchNext),
            K::Char('r') if unmodified(key) => Some(A::Continue),
            K::Char('U') if unmodified_or_shift(key) => Some(A::OpenUsage),
            K::Char('p') if only_ctrl(key) => Some(A::OpenPlan),
            _ => None,
        },
        KeyContext::Sessions => match key.code {
            K::Char('1') if unmodified(key) => Some(A::ModeAll),
            K::Char('2') if unmodified(key) => Some(A::ModeRoots),
            K::Char('3') if unmodified(key) => Some(A::ModeSubtree),
            K::Char('m') if unmodified(key) => Some(A::ModeCycle),
            K::Char('f') if unmodified(key) => Some(A::ToggleFavorite),
            K::Up | K::Char('k') if unmodified(key) => Some(A::MoveUp),
            K::Down | K::Char('j') if unmodified(key) => Some(A::MoveDown),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Home if unmodified(key) => Some(A::Home),
            K::End if unmodified(key) => Some(A::End),
            K::Enter if unmodified(key) => Some(A::Open),
            _ => None,
        },
        KeyContext::Transcript => match key.code {
            K::Enter if only_ctrl(key) => Some(A::EditFoldCount),
            K::Char('=') if unmodified_or_shift(key) => Some(A::EditFoldCount),
            K::Char('k') if only_ctrl(key) => Some(A::PreviousMessage),
            K::Char('j') if only_ctrl(key) => Some(A::NextMessage),
            K::Char(digit @ '1'..='9') if unmodified(key) => {
                Some(A::CountDigit(digit as u8 - b'0'))
            }
            K::Char('i') if unmodified(key) => Some(A::EnterInsert),
            K::Char('v') if unmodified(key) => Some(A::ToggleVisualCharacter),
            K::Char('V') if unmodified_or_shift(key) => Some(A::ToggleVisualLine),
            K::Char('v') if only_ctrl(key) => Some(A::ToggleVisualBlock),
            K::Char('\u{0016}') if unmodified(key) => Some(A::ToggleVisualBlock),
            K::Esc if unmodified(key) => Some(A::CancelSelection),
            K::Char('y') if unmodified(key) => Some(A::Copy),
            K::Char('Y') if unmodified_or_shift(key) => Some(A::YankLine),
            K::Enter if only_ctrl_shift(key) => Some(A::ExpandAll),
            K::Char('A') if unmodified_or_shift(key) => Some(A::ExpandAll),
            K::Enter if unmodified(key) => Some(A::LoadOlderParts),
            K::Left | K::Char('h') if unmodified(key) => Some(A::MoveLeft),
            K::Right | K::Char('l') if unmodified(key) => Some(A::MoveRight),
            K::Up | K::Char('k') if unmodified(key) => Some(A::MoveUp),
            K::Down | K::Char('j') if unmodified(key) => Some(A::MoveDown),
            K::Home | K::Char('0') if unmodified(key) => Some(A::LineStart),
            K::Char('^') if unmodified_or_shift(key) => Some(A::LineFirstNonBlank),
            K::End | K::Char('$') if unmodified_or_shift(key) => Some(A::LineEnd),
            K::Char('w') if unmodified(key) => Some(A::WordForward),
            K::Char('b') if unmodified(key) => Some(A::WordBackward),
            K::Char('e') if unmodified(key) => Some(A::WordEnd),
            K::Char('W') if unmodified_or_shift(key) => Some(A::BigWordForward),
            K::Char('B') if unmodified_or_shift(key) => Some(A::BigWordBackward),
            K::Char('E') if unmodified_or_shift(key) => Some(A::BigWordEnd),
            K::Char('g') if unmodified(key) => Some(A::GotoPrefix),
            K::Char('G') if unmodified_or_shift(key) => Some(A::End),
            K::Char('f') if unmodified(key) => Some(A::FindForward),
            K::Char('F') if unmodified_or_shift(key) => Some(A::FindBackward),
            K::Char('t') if unmodified(key) => Some(A::FindTillForward),
            K::Char('T') if unmodified_or_shift(key) => Some(A::FindTillBackward),
            K::Char(';') if unmodified(key) => Some(A::RepeatFind),
            K::Char(',') if unmodified(key) => Some(A::RepeatFindReverse),
            K::Char('H') if unmodified_or_shift(key) => Some(A::ViewTop),
            K::Char('L') if unmodified_or_shift(key) => Some(A::ViewBottom),
            K::Char('z') if unmodified(key) => Some(A::ViewportPrefix),
            K::Char('o') if unmodified(key) => Some(A::SwapVisualEndpoint),
            K::Char('O') if unmodified_or_shift(key) => Some(A::SwapVisualBlockCorner),
            K::Char('a') if unmodified(key) => Some(A::AroundTextObject),
            K::Char('m') if unmodified(key) => Some(A::TextObjectMarkdown),
            K::Char('M') if unmodified_or_shift(key) => Some(A::TextObjectMessage),
            K::Char('p') if unmodified(key) => Some(A::TextObjectParagraph),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::Char('b') if only_ctrl(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Char('f') if only_ctrl(key) => Some(A::PageDown),
            K::Char(' ') if only_shift(key) => Some(A::PageUp),
            K::Char(' ') if unmodified(key) => Some(A::PageDown),
            K::Char('u') if only_ctrl(key) => Some(A::HalfPageUp),
            K::Char('d') if only_ctrl(key) => Some(A::HalfPageDown),
            K::Char('e') if only_ctrl(key) => Some(A::ScrollLineDown),
            K::Char('y') if only_ctrl(key) => Some(A::ScrollLineUp),
            K::Char('o') if only_ctrl(key) => Some(A::JumpBackward),
            K::Char('i') if only_ctrl(key) => Some(A::JumpForward),
            _ => None,
        },
        KeyContext::Composer => match key.code {
            K::Esc if unmodified(key) => Some(A::EnterView),
            _ => None,
        },
        KeyContext::ComposerItem => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::BackTab if unmodified_or_shift(key) => Some(A::Previous),
            K::Left | K::Char('h') if unmodified(key) => Some(A::Previous),
            K::Tab | K::Right | K::Char('l') if unmodified(key) => Some(A::Next),
            K::Char('d') if only_ctrl(key) => Some(A::Delete),
            K::Enter | K::Char('o') if unmodified(key) => Some(A::Open),
            _ => None,
        },
        KeyContext::PromptHistory => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Char('c') if only_ctrl(key) => Some(A::Close),
            K::Enter if unmodified(key) => Some(A::Accept),
            K::Char('r') if only_ctrl(key) => Some(A::Older),
            K::Up if unmodified(key) => Some(A::Previous),
            K::Down if unmodified(key) => Some(A::Next),
            K::Char('s') if only_ctrl(key) => Some(A::NewerKeepOpen),
            _ => None,
        },
        KeyContext::Suggestion => match key.code {
            K::Up if unmodified(key) => Some(A::Previous),
            K::Char('p') if only_ctrl(key) => Some(A::Previous),
            K::Down if unmodified(key) => Some(A::Next),
            K::Char('n') if only_ctrl(key) => Some(A::Next),
            K::Esc if unmodified(key) => Some(A::Close),
            K::Tab if unmodified(key) => Some(A::Fill),
            K::Enter if unmodified(key) => Some(A::Accept),
            _ => None,
        },
        KeyContext::Help => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Up if unmodified(key) => Some(A::MoveUp),
            K::Down if unmodified(key) => Some(A::MoveDown),
            _ => None,
        },
        KeyContext::Choice | KeyContext::FileAttach => match key.code {
            K::Enter if unmodified(key) => Some(A::Accept),
            _ => None,
        },
        KeyContext::SessionSearch => match key.code {
            K::Enter if unmodified(key) => Some(A::Open),
            K::Char('/') if unmodified(key) => Some(A::SearchForward),
            K::Char('f') if only_ctrl(key) => Some(A::SearchForward),
            K::Char('f')
                if unmodified(key) || key.modifiers == crossterm::event::KeyModifiers::ALT =>
            {
                Some(A::ToggleFavorite)
            }
            K::Char('p')
                if unmodified(key) || key.modifiers == crossterm::event::KeyModifiers::ALT =>
            {
                Some(A::HubTogglePinned)
            }
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Home if unmodified(key) => Some(A::Home),
            K::End if unmodified(key) => Some(A::End),
            K::Tab | K::BackTab if unmodified_or_shift(key) => Some(A::NextTab),
            K::Char('r') if only_ctrl(key) => Some(A::Refresh),
            _ => None,
        },
        KeyContext::Hub => match key.code {
            K::Char('b') if unmodified(key) => Some(A::OpenBot),
            K::Char('p') if only_ctrl(key) => Some(A::HubAddProject),
            K::Esc if unmodified(key) => Some(A::Close),
            K::Left | K::Char('h') if unmodified(key) => Some(A::MoveLeft),
            K::Right | K::Char('l') if unmodified(key) => Some(A::MoveRight),
            K::Up | K::Char('k') if unmodified(key) => Some(A::MoveUp),
            K::Down | K::Char('j') if unmodified(key) => Some(A::MoveDown),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Home if unmodified(key) => Some(A::Home),
            K::End if unmodified(key) => Some(A::End),
            K::Tab | K::BackTab => tab_navigation_action(key),
            K::Char('[') if unmodified(key) => Some(A::HubPreviousPage),
            K::Char(']') if unmodified(key) => Some(A::HubNextPage),
            K::Enter if unmodified(key) => Some(A::Open),
            K::Char('n') if only_ctrl(key) => Some(A::HubCreateSession),
            K::Char('c') if unmodified(key) => Some(A::HubCreateSession),
            K::Char('f') if only_ctrl(key) => Some(A::SearchForward),
            K::Char('f')
                if unmodified(key) || key.modifiers == crossterm::event::KeyModifiers::ALT =>
            {
                Some(A::ToggleFavorite)
            }
            K::Char('p')
                if unmodified(key) || key.modifiers == crossterm::event::KeyModifiers::ALT =>
            {
                Some(A::HubTogglePinned)
            }
            K::Char('r') if only_ctrl(key) => Some(A::Refresh),
            _ => None,
        },
        KeyContext::Picker => match key.code {
            K::Enter if unmodified(key) => Some(A::Accept),
            _ => None,
        },
        KeyContext::SessionModel => match key.code {
            K::Enter if unmodified(key) => Some(A::Accept),
            K::Char('o') if only_ctrl(key) => Some(A::SettingsSource),
            _ => None,
        },
        KeyContext::Timeline => match key.code {
            K::Enter if unmodified(key) => Some(A::Open),
            _ => None,
        },
        KeyContext::Confirm => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Enter if unmodified(key) => Some(A::Confirm),
            K::Char('y' | 'Y') if unmodified_or_shift(key) => Some(A::Confirm),
            _ => None,
        },
        KeyContext::PermissionPrompt => match key.code {
            K::Esc if unmodified(key) => Some(A::Back),
            K::Up if unmodified(key) => Some(A::MoveUp),
            K::Down if unmodified(key) => Some(A::MoveDown),
            K::Enter if unmodified(key) => Some(A::Activate),
            _ => None,
        },
        KeyContext::UserInputQuestion => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Enter if unmodified(key) => Some(A::Accept),
            K::Char('x') if only_ctrl(key) => Some(A::CancelRequest),
            K::Up if unmodified(key) => Some(A::MoveUp),
            K::Down if unmodified(key) => Some(A::MoveDown),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Char('b') if only_ctrl(key) => Some(A::PageUp),
            K::Char('f') if only_ctrl(key) => Some(A::PageDown),
            K::Char('u') if only_ctrl(key) => Some(A::HalfPageUp),
            K::Char('e') if only_ctrl(key) => Some(A::ScrollLineDown),
            K::Char('y') if only_ctrl(key) => Some(A::ScrollLineUp),
            K::Char(' ') if unmodified(key) => Some(A::Toggle),
            K::Char('e') if unmodified(key) => Some(A::Edit),
            K::Char('d') if only_ctrl(key) => Some(A::Clear),
            _ => tab_navigation_action(key),
        },
        KeyContext::UserInputReview => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Enter if unmodified(key) => Some(A::Accept),
            K::Char('q') if unmodified(key) => Some(A::Close),
            K::Char('x') if only_ctrl(key) => Some(A::CancelRequest),
            K::Up | K::Char('k') if unmodified(key) => Some(A::MoveUp),
            K::Down | K::Char('j') if unmodified(key) => Some(A::MoveDown),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::Char('b') if only_ctrl(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Char('f') if only_ctrl(key) => Some(A::PageDown),
            K::Char(' ') if only_shift(key) => Some(A::PageUp),
            K::Char(' ') if unmodified(key) => Some(A::PageDown),
            K::Char('u') if only_ctrl(key) => Some(A::HalfPageUp),
            K::Char('e') if only_ctrl(key) => Some(A::ScrollLineDown),
            K::Char('y') if only_ctrl(key) => Some(A::ScrollLineUp),
            K::Char('g') if unmodified(key) => Some(A::GotoPrefix),
            K::Char('G') if unmodified_or_shift(key) => Some(A::End),
            K::Char('z') if unmodified(key) => Some(A::ViewportPrefix),
            K::Char('t') if unmodified(key) => Some(A::ViewportTop),
            K::Char('b') if unmodified(key) => Some(A::ViewportBottom),
            K::Char('H') if unmodified_or_shift(key) => Some(A::ViewTop),
            K::Char('L') if unmodified_or_shift(key) => Some(A::ViewBottom),
            K::Home if unmodified(key) => Some(A::Home),
            K::End if unmodified(key) => Some(A::End),
            K::Char('e') if unmodified(key) => Some(A::Edit),
            K::Char('d') if only_ctrl(key) => Some(A::Clear),
            _ => tab_navigation_action(key),
        },
        KeyContext::PlanViewer => match key.code {
            K::Esc if unmodified(key) => Some(A::Close),
            K::Char('q') if unmodified(key) => Some(A::Close),
            K::Up | K::Char('k') if unmodified(key) => Some(A::MoveUp),
            K::Down | K::Char('j') if unmodified(key) => Some(A::MoveDown),
            K::PageUp if unmodified(key) => Some(A::PageUp),
            K::PageDown if unmodified(key) => Some(A::PageDown),
            K::Char('r') if unmodified_or_shift(key) || only_ctrl(key) => Some(A::Refresh),
            K::Char('a') if unmodified(key) || only_ctrl(key) => Some(A::PlanToggleAutorun),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers as M;

    #[test]
    fn transcript_fold_shortcuts_use_enter_for_loading_and_ctrl_enter_for_count() {
        for (modifiers, action) in [
            (M::NONE, A::LoadOlderParts),
            (M::CONTROL, A::EditFoldCount),
            (M::CONTROL | M::SHIFT, A::ExpandAll),
        ] {
            assert_eq!(
                resolve(KeyContext::Transcript, KeyEvent::new(K::Enter, modifiers)),
                Some(action)
            );
        }
        assert_eq!(
            resolve(KeyContext::Transcript, KeyEvent::new(K::Enter, M::ALT)),
            None
        );
    }

    #[test]
    fn hub_tabs_switch_views_and_horizontal_keys_switch_projects() {
        for (code, modifiers, expected) in [
            (K::Tab, M::NONE, A::NextTab),
            (K::Tab, M::SHIFT, A::PreviousTab),
            (K::BackTab, M::NONE, A::PreviousTab),
            (K::BackTab, M::SHIFT, A::PreviousTab),
            (K::Left, M::NONE, A::MoveLeft),
            (K::Char('h'), M::NONE, A::MoveLeft),
            (K::Right, M::NONE, A::MoveRight),
            (K::Char('l'), M::NONE, A::MoveRight),
            (K::Char('['), M::NONE, A::HubPreviousPage),
            (K::Char(']'), M::NONE, A::HubNextPage),
        ] {
            assert_eq!(
                resolve(KeyContext::Hub, KeyEvent::new(code, modifiers)),
                Some(expected)
            );
        }
        assert_eq!(
            resolve(KeyContext::Hub, KeyEvent::new(K::Char('t'), M::NONE)),
            None
        );
        assert_eq!(
            resolve(KeyContext::Hub, KeyEvent::new(K::Tab, M::CONTROL)),
            None
        );
    }
}

#[cfg(test)]
mod bot_tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn bot_and_projects_shortcuts_are_global_and_do_not_capture_plain_typing() {
        assert_eq!(
            resolve(
                KeyContext::Global,
                KeyEvent::new(K::Char('b'), KeyModifiers::CONTROL)
            ),
            Some(A::OpenBot)
        );
        assert_eq!(
            resolve(
                KeyContext::Global,
                KeyEvent::new(K::Char('g'), KeyModifiers::CONTROL)
            ),
            Some(A::OpenHub)
        );
        assert_eq!(
            resolve(
                KeyContext::Hub,
                KeyEvent::new(K::Char('b'), KeyModifiers::NONE)
            ),
            Some(A::OpenBot)
        );
        assert_eq!(
            resolve(
                KeyContext::Global,
                KeyEvent::new(K::Char('b'), KeyModifiers::NONE)
            ),
            None
        );
    }
}
