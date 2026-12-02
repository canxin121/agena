//! Terminal-native window titles and attention notifications.
//!
//! This module translates session presentation state into validated OSC
//! frames. It owns sanitization and per-family protocol selection but has no
//! terminal handle and performs no writes; callers emit the returned frames
//! through [`TerminalRuntime::write_protocol`](crate::terminal::TerminalRuntime).
//!
//! Selection rules are deliberately conservative:
//! * Window titles (OSC 0/2) are consumed locally by a multiplexer as the pane
//!   title rather than forwarded, so they are never path-gated and work inside
//!   tmux/screen/Zellij.
//! * Notifications use BEL as the universal baseline. A family that profiles
//!   OSC 9 upgrades to a desktop notification; iTerm2 additionally requests
//!   one-shot Dock attention instead of leaving a persistent badge.

use crate::terminal::TerminalFamily;
use agena_tui_components::text::clip_display_width_and_bytes;

const MAX_TITLE_DISPLAY_WIDTH: usize = 120;
const MAX_OSC_TEXT_BYTES: usize = 512;

/// Neutralizes control characters in OSC payload text so a title or
/// notification cannot terminate its own frame with an embedded BEL/ESC or
/// inject a nested terminal sequence. Newlines become spaces because most
/// notification consumers render them inconsistently.
pub fn sanitize_osc_text(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn title_display_text(text: &str) -> String {
    let sanitized = sanitize_osc_text(text);
    let title =
        clip_display_width_and_bytes(&sanitized, MAX_TITLE_DISPLAY_WIDTH, MAX_OSC_TEXT_BYTES);
    if title.is_empty() {
        "agena".to_owned()
    } else {
        title.to_owned()
    }
}

/// Builds the OSC frames that set the terminal window/tab title to `title`.
///
/// OSC 2 is the universally consumed title selector. iTerm2 and Apple
/// Terminal additionally honor OSC 0 (window + icon/tab title), so both frames
/// are emitted there; emitting OSC 0 elsewhere would overwrite the icon name
/// that xterm-compatible terminals expose.
pub fn title_frames(family: TerminalFamily, title: &str) -> Vec<Vec<u8>> {
    let title = title_display_text(title);
    match family {
        TerminalFamily::Iterm2 | TerminalFamily::AppleTerminal => vec![
            format!("\x1b]2;{title}\x07").into_bytes(),
            format!("\x1b]0;{title}\x07").into_bytes(),
        ],
        _ => vec![format!("\x1b]2;{title}\x07").into_bytes()],
    }
}

/// The attention/notification method selected for one terminal family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationMethod {
    /// A single BEL (0x07). The universal attention signal.
    Bell,
    /// OSC 9 desktop notification (Windows Terminal, WezTerm).
    Osc9,
    /// OSC 9 desktop notification plus a one-shot iTerm2 Dock attention
    /// request.
    Osc9AndItermAttention,
}

/// Selects the notification method for `family`, or `None` when the terminal
/// cannot render any attention signal. BEL is the baseline for every supported
/// family; OSC 9 (and the iTerm2 Dock attention upgrade) is used for the
/// families verified to implement it.
///
/// Verified OSC 9 implementations: iTerm2, Windows Terminal, WezTerm, Ghostty,
/// foot, and Warp. Kitty uses its own OSC 99 notification protocol, so it
/// falls back to BEL here; xterm-compatible and unknown terminals are also
/// conservative BEL.
pub fn notification_method(family: TerminalFamily) -> Option<NotificationMethod> {
    match family {
        TerminalFamily::Iterm2 => Some(NotificationMethod::Osc9AndItermAttention),
        TerminalFamily::WindowsTerminal
        | TerminalFamily::WezTerm
        | TerminalFamily::Ghostty
        | TerminalFamily::Foot
        | TerminalFamily::Warp => Some(NotificationMethod::Osc9),
        TerminalFamily::Dumb | TerminalFamily::LinuxConsole => None,
        _ => Some(NotificationMethod::Bell),
    }
}

/// Builds the OSC frames that raise `text` as a terminal-native notification
/// using `method`. The returned frames are ordered so the one-shot attention
/// request follows the desktop notification.
pub fn notification_frames(method: NotificationMethod, text: &str) -> Vec<Vec<u8>> {
    let sanitized = sanitize_osc_text(text);
    let text = clip_display_width_and_bytes(&sanitized, usize::MAX, MAX_OSC_TEXT_BYTES);
    match method {
        NotificationMethod::Bell => vec![b"\x07".to_vec()],
        NotificationMethod::Osc9 => vec![format!("\x1b]9;{text}\x07").into_bytes()],
        NotificationMethod::Osc9AndItermAttention => vec![
            format!("\x1b]9;{text}\x07").into_bytes(),
            b"\x1b]1337;RequestAttention=yes\x07".to_vec(),
        ],
    }
}

/// The OSC 9;4 progress-bar state projected from session activity.
///
/// The ConEmu numbering is shared by iTerm2, Windows Terminal, WezTerm,
/// Ghostty, VS Code/xterm.js, Konsole and Warp. State 3 is indeterminate:
/// the terminal animates a pulsing/indeterminate indicator itself, so a
/// single frame is enough to signal "working" without a client-side loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
    /// State 0 - remove/hide the progress indicator.
    Clear,
    /// State 3 - indeterminate (pulsing/back-and-forth animation).
    Working,
    /// State 4 - paused/warning: awaiting permission or user input.
    Awaiting,
    /// State 2 - error: the run ended and needs recovery.
    Error,
}

impl ProgressState {
    const fn osc_state(self) -> u8 {
        match self {
            Self::Clear => 0,
            Self::Working => 3,
            Self::Awaiting => 4,
            Self::Error => 2,
        }
    }
}

/// Builds the OSC 9;4 frame that reports `state` to the terminal chrome.
/// Unlike titles, this sequence is only safe when the endpoint is verified
/// to support progress; unsupported terminals may interpret `OSC 9;4;*` as
/// an OSC 9 notification.
pub fn progress_frames(state: ProgressState) -> Vec<Vec<u8>> {
    vec![format!("\x1b]9;4;{}\x07", state.osc_state()).into_bytes()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc_titles_respect_the_cell_and_byte_caps_at_grapheme_boundaries() {
        assert_eq!(title_display_text(&"界".repeat(61)), "界".repeat(60));
        assert_eq!(title_display_text(&"👩‍💻".repeat(50)), "👩‍💻".repeat(46));

        let prefix = format!("Az{}", "\u{200b}".repeat(170));
        let title = format!("{prefix}\u{200b}!");
        let frames = title_frames(TerminalFamily::Iterm2, &title);
        assert_eq!(
            frames,
            [
                format!("\x1b]2;{prefix}\x07").into_bytes(),
                format!("\x1b]0;{prefix}\x07").into_bytes(),
            ]
        );
        assert_eq!(prefix.len(), 512);

        let oversized_grapheme = format!("e{}", "\u{301}".repeat(300));
        assert_eq!(
            title_display_text(&format!("ok/{oversized_grapheme}")),
            "ok/"
        );
        assert_eq!(title_display_text(&oversized_grapheme), "agena");
    }
}
