# Third-Party Vendored Crates Inventory & Governance

This document tracks all 45 crates under `third_party/` so maintainers can distinguish active functional patches from universal release-matrix/portability vendoring, prioritize security-sensitive de-vendoring, and keep `AGENA_PATCH.md` coverage complete (per `AGENTS.md`).

## Summary

- **Total vendored directories**: 45
- **Workspace path dependencies** (not in `[patch.crates-io]`): 2 (`agena-agent-browser`, `codex-mermaid`)
- **Active `[patch.crates-io]` overrides**: 39
- **Unpatched / orphaned directories** (neither workspace path dep nor `[patch.crates-io]`): 4 (`compact_str-0.8`, `process-control`, `prometheus`, `xxhash-rust`)
- **Multi-version vendored duplicates**:
  - `windows-sys` ×3 (`0.52.0`, `0.60.2`, `0.61.2`)
  - `nix` ×2 (`0.28.0`, `0.31.3`)
  - `getrandom` ×2 (`0.3.4`, `0.4.3`)
  - `cpufeatures` ×2 (`0.2.17`, `0.3.0`)
  - `compact_str` ×2 (`0.8.2` orphaned, `0.9.1` patched)

## Category A — Documented Functional / Compiler Patches (`AGENA_PATCH.md` present)

| Directory | Crate | Version | Purpose |
|---|---|---:|---|
| `third_party/tantivy` | `tantivy` | `0.26.1` | Panic isolation & portability build hardening |
| `third_party/crossterm` | `crossterm` | `0.29.0` | Typed terminal-response parsing so OSC replies never leak as Alt-key input |
| `third_party/proc-macro-error2` | `proc-macro-error2` | `2.0.1` | Visibility fix for `proc_macro` future-incompatibility hard error on Rust 1.97+ |
| `third_party/ratex-unicode-font` | `ratex-unicode-font` | `0.1.13` | Silences direct `stderr` font-discovery logs that corrupt alternate-screen TUI |
| `third_party/ratatui-image` | `ratatui-image` | `11.0.6` | Owning-thread cancellable stdio capability query; avoids detached reader thread stealing input |
| `third_party/bitvec` | `bitvec` | `1.1.1` | Relaxes m68k ABI-incorrect `align_of(T) == size_of(T)` assertion |

## Category B — Internal / Forked Engines (Workspace Path Dependencies)

| Directory | Crate | Version | Purpose |
|---|---|---:|---|
| `third_party/agena-agent-browser` | `agena-agent-browser` | `0.43.0` | Vendored Rust agent-browser CDP engine |
| `third_party/codex-mermaid` | `codex-mermaid` | `0.1.0` | Terminal Mermaid diagram layout/rendering engine |

## Category C — Security-Sensitive & High-Priority De-Vendoring Candidates

These crates are overridden via `[patch.crates-io]` (primarily introduced during `04348a24d ci: consolidate universal release matrix` or portability fixes) and bypass normal upstream `cargo update` / Renovate security updates. Audit diffs against upstream and return to `crates.io` as soon as upstream fixes land:

| Priority | Directory | Crate | Version | Risk / Rationale |
|---|---|---|---:|---|
| **P0** | `third_party/ring` | `ring` | `0.17.14` | Core cryptography & TLS; must stay aligned with upstream security advisories |
| **P0** | `third_party/tokio` | `tokio` | `1.52.3` | Async runtime; high patch velocity |
| **P0** | `third_party/reqwest-0.13` | `reqwest` | `0.13.4` | HTTP client (`278c25404` ring rustls provider fix) |
| **P0** | `third_party/libgit2-sys` | `libgit2-sys` | `0.18.7+1.9.6` | Native C library (`libgit2`); high CVE surface |
| **P1** | `third_party/tower-http` | `tower-http` | `0.7.0` | HTTP middleware (`24d9f4688` non-atomic64 portability) |
| **P1** | `third_party/rmcp` | `rmcp` | `3.1.3` | MCP transport/protocol (`f2332ef88`) |
| **P1** | `third_party/jsonschema` | `jsonschema` | `0.47.0` | JSON Schema validation (`9c326e14e` TLS portability) |
| **P1** | `third_party/aws-smithy-http-client` | `aws-smithy-http-client` | `1.4.0` | AWS Bedrock HTTP client |
| **P1** | `third_party/gcp_auth` | `gcp_auth` | `0.12.7` | Google Cloud ADC auth client |

## Category D — Portability / Release-Matrix `[patch.crates-io]` Crates

| Directory | Crate | Version | Notes |
|---|---|---:|---|
| `third_party/abi_stable` | `abi_stable` | `0.11.3` | Universal release matrix / Rust 1.97 warning fixes |
| `third_party/blake3` | `blake3` | `1.8.5` | Universal release matrix |
| `third_party/compact_str-0.9` | `compact_str` | `0.9.1` | Universal release matrix |
| `third_party/constant_time_eq` | `constant_time_eq` | `0.4.2` | Universal release matrix |
| `third_party/cpufeatures` | `cpufeatures` | `0.2.17` | Universal release matrix (duplicate major) |
| `third_party/cpufeatures-0.3` | `cpufeatures` | `0.3.0` | Universal release matrix (duplicate major) |
| `third_party/fs4` | `fs4` | `0.13.1` | POSIX lock portability (`2fb4277e7`) |
| `third_party/getrandom-0.3` | `getrandom` | `0.3.4` | Universal release matrix (duplicate major) |
| `third_party/getrandom-0.4` | `getrandom` | `0.4.3` | Universal release matrix (duplicate major) |
| `third_party/linux-raw-sys-0.12` | `linux-raw-sys` | `0.12.1` | Universal release matrix |
| `third_party/nix-0.28` | `nix` | `0.28.0` | Universal release matrix (duplicate major) |
| `third_party/nix-0.31` | `nix` | `0.31.3` | Universal release matrix (duplicate major) |
| `third_party/notify` | `notify` | `8.2.0` | DragonFly kqueue deps (`f82f4df72`) |
| `third_party/portable-pty` | `portable-pty` | `0.9.0` | Release matrix / PTY portability |
| `third_party/process-wrap` | `process-wrap` | `9.1.0` | Process cleanup hardening (`c9bad718d`) |
| `third_party/quanta` | `quanta` | `0.12.6` | Universal release matrix |
| `third_party/radium` | `radium` | `0.7.0` | Universal release matrix / warning fixes |
| `third_party/rustix-1.1` | `rustix` | `1.1.4` | Universal release matrix / warning fixes |
| `third_party/serial2` | `serial2` | `0.2.38` | Universal release matrix |
| `third_party/term-maths` | `term-maths` | `1.0.0` | Terminal math rendering |
| `third_party/winapi-0.3` | `winapi` | `0.3.9` | Universal release matrix |
| `third_party/windows-sys-0.52.0` | `windows-sys` | `0.52.0` | Universal release matrix (duplicate major) |
| `third_party/windows-sys-0.60.2` | `windows-sys` | `0.60.2` | Universal release matrix (duplicate major) |
| `third_party/windows-sys-0.61.2` | `windows-sys` | `0.61.2` | Universal release matrix (duplicate major) |

## Category E — Orphaned / Unreferenced Directories (Cleanup Candidates)

These 4 directories are not referenced in `[patch.crates-io]` or `[workspace.dependencies]` and should be verified against release-matrix scripts before removal:

- `third_party/compact_str-0.8` (`0.8.2`)
- `third_party/process-control` (`5.2.0`)
- `third_party/prometheus` (`0.14.0`)
- `third_party/xxhash-rust` (`0.8.18`)
