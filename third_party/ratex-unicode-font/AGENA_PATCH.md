# Agena Patch — `ratex-unicode-font` (`0.1.13`)

- **Upstream crate**: `ratex-unicode-font = 0.1.13`
- **Cargo patch**: `[patch.crates-io] ratex-unicode-font = { path = "third_party/ratex-unicode-font" }`
- **Why patched**: Upstream RaTeX `0.1.13` writes font-discovery diagnostics directly to `stderr`. Direct terminal writes corrupt a running alternate-screen TUI, so this minimal patch silences direct stderr output.
- **Removal criteria**: Upstream `ratex-unicode-font` removes direct `stderr` writes or routes diagnostics through a configurable logger/callback.
