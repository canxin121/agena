# Agena Patch — `ratatui-image` (`11.0.6`)

- **Upstream crate**: `ratatui-image = 11.0.6`
- **Cargo patch**: `[patch.crates-io] ratatui-image = { path = "third_party/ratatui-image" }`
- **Why patched**: Upstream `ratatui-image 11.0.6` implements its bounded stdio capability query with a detached blocking reader thread. After a timeout that detached thread can steal subsequent keyboard input from Crossterm. This patch keeps the query on the owning thread using cancellable descriptor waits and never mutates `tmux` configuration.
- **Removal criteria**: Upstream `ratatui-image` replaces the detached reader thread with cancellable descriptor waits and removes `tmux` config mutation.
