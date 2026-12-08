# Agena Patch — `crossterm` (`0.29.0`)

- **Upstream crate**: `crossterm = 0.29.0`
- **Cargo patch**: `[patch.crates-io] crossterm = { path = "third_party/crossterm" }`
- **Why patched**: Agena performs response-bearing terminal queries while the ratatui TUI is running. Upstream Crossterm 0.29 treats OSC replies as Alt-key input because its public event model has no terminal-response event. This local parser extension keeps terminal replies typed at the byte boundary so they can never leak into composer text.
- **Removal criteria**: Upstream Crossterm exposes typed terminal-response events (OSC/CSI replies) without misclassifying them as Alt-key sequences.
