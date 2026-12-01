# AGENTS.md

Guidance for coding agents and contributors working in the Agena repository.

## Workspace Essentials

- **Toolchains**: Rust `1.97.0` (edition `2024`, pinned in `rust-toolchain.toml`), Bun `1.3.14` (`.bun-version`), Python `3.10+` (`3.13` in CI).
- **Default Cargo member**: `Cargo.toml` sets `default-members = ["apps/agena"]` and excludes `third_party/`. Always pass `--workspace` for repository-wide `clippy`, `check`, or `test` runs; a bare `cargo clippy` only checks `apps/agena`.
- **Vendored crates**: `third_party/` contains patched upstream dependencies. Read the crate's `AGENA_PATCH.md` before modifying anything there, and do not add Agena product tests under `third_party/`.
- **Generated files**: Whenever their inputs change, regenerate and commit the tracked outputs together with the code change (see `docs/development.md#generated-files`):
  - `crates/agena-bundled-plugins/generated/bundled-capability-identities.json`
  - `crates/agena-bundled-plugins/generated/tools-reference.md`
  - `packages/agena-web/src/generated/agenaState.ts`
  - `packages/agena-web/public/` app icons (`cd packages/agena-web && bun run icons:generate`)
  - `examples/integration-plugins/manifests.json`
- **State isolation**: Never read from or mutate host `$HOME` or `~/agena` in tests or scripts. Always use isolated temporary data directories and workspaces.

## Testing Rules

Agena prioritizes **holistic, real-process tests** that exercise the compiled `agena` product binary end to end over in-memory mock harnesses. Keep the test suite lean, durable, and directly tied to real product behavior.

### 1. Default to Real-Process Agena Tests (`apps/agena/tests/`)

All user-visible product workflows belong in `apps/agena/tests/` using `agena-testkit` (`TestAgena::builder(env!("CARGO_BIN_EXE_agena"))`) against the real `agena` server/CLI, real SQLite storage, real permission/plugin runtime, an isolated temp `AGENA_DATA_DIR`, and scripted local model/protocol fixtures (`ModelDriver`, local HTTP/WS/MCP/LSP peers):

- **Bundled plugin behavior** -> `apps/agena/tests/bundled/` (`cargo test-bundled`).
  - Every registered bundled plugin MUST stay mapped in `apps/agena/tests/bundled/mod.rs` (`CASES`); `every_registered_builtin_has_a_behavior_test` enforces 100% coverage against `bundled_plugin_entries()`.
- **Cross-cutting product & runtime scenarios** -> `apps/agena/tests/scenarios/` (`cargo test-system`).
  - Covers CLI commands, HTTP/WS/SSE routes, sessions, restart and crash recovery, settings reload, permission/user-input flows, hooks, `TestClock`/cron scheduling, `FaultDriver` storage/I/O failures, multi-protocol `ModelDriver`, MCP OAuth, real PTY terminals, and Git/FS workbenches.
- **Real browser & tmux UI acceptance tests** -> `#[ignore]` scenarios under `apps/agena/tests/scenarios/` (`assistant_ui`, `bot_operator_ui`, `bot_profiles_ui`, `live_delivery`), with executable Web/TUI drivers consolidated exclusively under `apps/agena/tests/ui_drivers/`.

See `apps/agena/tests/README.md`, `apps/agena/tests/MIGRATION.md`, and `crates/agena-testkit/README.md` for `TestAgena` patterns and helper APIs.

### 2. Do Not Build Fake Hosts or Fake Runtimes

- Do **not** add new in-memory `SessionManager`, fake `ModelRuntime`, fake `HostClient`, or direct-plugin-invocation harnesses in `agena-runtime-session`, `agena-bundled-plugins`, or `agena-application` to test product workflows that `TestAgena` can cover.
- When replacing an old unit/mock test with a `TestAgena` scenario, preserve every meaningful behavioral assertion (typed failure kind, side effects, persistence, revisions, protocol fields) before removing the old test.

### 3. Allowed Lower-Level Test Boundaries

Write non-`TestAgena` tests **only** for boundaries that real-process tests cannot isolate cheaply or inject deterministically:

1. **Pure unit & contract tests (`--lib`)**: parsers, codecs, crypto/HMAC/auth helpers, secret redaction, path & sandbox policy compilation, prompt assembly/token budgets, DTO/schema contracts, and generated-artifact drift checks (`agena-web-types --lib`, bundled snapshot checks).
2. **Retained crate contract integration suites (`crates/*/tests/`)**: focused contract suites wired in CI — currently `agena-storage-sqlite`, `agena-domain`, `agena-runtime-config`, `agena-skills`, `agena-tui-transcript`, `agena-mcp-client`, `agena-runtime-tools --test terminal_output`, and `agena-api-server --features http --test operation_parity`.
3. **Uninjectable low-level fault, race, or security seams**: deterministic failure/concurrency hooks that cannot be orchestrated cleanly from outside the process (e.g., `FailFirstReload`, `PausedWrite`, provider stream panics, callback-token revocation on drop, stdio transport cancellation). State the exact invariant being tested in a brief comment.
4. **Frontend & TUI interaction behavior**:
   - Web client state, retry/race safety, and view-model tests in `packages/agena-web/tests/` (`bun test ./tests`).
   - Terminal UI rendering and key-handling tests using Ratatui `TestBackend` in `agena-tui-app` and `agena-tui-components`.
5. **Repository tooling & examples**: `scripts/agena/tests/`, `scripts/refactors/tests/`, `examples/integration-plugins/test_adapters.py`, and `examples/web_dashboard_plugin_stdio/web/tests/`.

### 4. Strictly Prohibited Patterns

- **No one-off probe scripts or ad-hoc harnesses**: Do not commit throwaway debug scripts, local smoke probes, or manual benchmarks (e.g., under `scripts/probes/` or `packages/agena-web/scripts/`). Either make a test a durable CI-wired test target or remove it before committing.
- **No static source-file grep tests**: Do not write tests that read `.rs`, `.vue`, `.css`, or prompt `.md` files as text (`include_str!`, `readFileSync`) just to assert literal substrings or prose wording, and do not commit temporary migration/retirement grep guards. Durable structural invariants belong in `scripts/refactors/failure-semantics-invariants.json` only when enforcing a real architectural contract.
- **No silent skips**: Never bypass a test via an environment variable while reporting `ok`. Use explicit `#[ignore = "reason"]` only when external runtime capabilities (real Chrome, `tmux`, OS sandbox features) are required.
- **No weak assertions or wildcard model stubs**:
  - Permission and approval denials MUST assert the exact typed failure (`result.assert_failure_kind(ModelFeedbackKind::PermissionDenied)` / `UserDeclined`, or `result.failure()`) **and** verify no unintended side effects occurred (target file unchanged, peer received zero requests). Never treat any generic error as proof of permission enforcement.
  - Prefer `result.data()` over `result.text()` when asserting structured IDs, revisions, hashes, or receipts.
  - Do not register catch-all wildcard model replies that silently mask unexpected model calls. Wait for exact execution generations and bounded real side effects (e.g., `wait_file_bytes`).
- **No live network or credentials**: Tests must never depend on external internet services, real provider API keys, or user machine state.

### 5. CI Wiring Is Mandatory

- Every new crate integration test target (`crates/*/tests/`), test binary, or script test suite MUST be wired into `.github/workflows/quality.yml` (or the relevant workflow). Do not leave orphaned or unexecuted test targets in the repository.
- Update `apps/agena/tests/README.md` or `docs/development.md` whenever test entrypoints or suites change.

## Quality & Verification Gates

Before finishing a change, run the checks covering everything you touched. Always pass `--locked` (and `--offline` when working without network access) as appropriate.

### Fast High-Concurrency Dev Checks & Target Pruning

- On multi-core hosts, use `scripts/dev/cargo-fast.sh <subcommand> ...` (e.g. `scripts/dev/cargo-fast.sh check-ws`, `scripts/dev/cargo-fast.sh clippy-ws`, `scripts/dev/cargo-fast.sh build -p agena --bin agena`) to enable parallel `rustc` frontend threads (`-Z threads`) on heavy critical-path crates without changing CI defaults.
- Reclaim stale `target/` artifact hashes safely without invalidating active `debug`/`release` caches via `python3 scripts/dev/prune-target.py --dry-run` and `--apply`.
- Keep compile-time-verified `Send + Sync` barriers (with exhaustive field destructuring) intact on cyclic runtime handles (`AgenaRuntime`, `RuntimeSnapshot`, `SessionManager`, `ToolExecutor`, `PluginHost`, `HostHandle`, `McpConnectionManager`, `Application`) and keep source-hash `build.rs` metadata in `crates/agena-build-fingerprint` so edits do not invalidate `agena-bundled-plugins`'s incremental cache.

### Rust Format, Clippy & Feature Matrix

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --locked -p agena-plugin-host --all-targets --all-features -- -D warnings
cargo check --locked -p agena-api-server --no-default-features
for feature in http ws sse ipc jsonrpc; do
  cargo check --locked -p agena-api-server --no-default-features --features "$feature"
done
python3 scripts/ci/verify-runtime-capabilities.py
```

### Rust Tests

```sh
# All workspace library unit/contract tests
cargo test-libs

# Real-process Agena system & bundled plugin suites
cargo --locked test-system
cargo --locked test-bundled

# Targeted real-process subsets
cargo test-clock
cargo test-faults
cargo test-native

# Retained crate contract integration suites (mirrors .github/workflows/quality.yml)
cargo test --locked -p agena-storage-sqlite --tests -- --test-threads=2
cargo test --locked -p agena-domain -p agena-runtime-config -p agena-skills -p agena-tui-transcript -p agena-mcp-client --tests -- --test-threads=2
cargo test --locked -p agena-runtime-tools --test terminal_output -- --test-threads=1
cargo test --locked -p agena-api-server --features http --test operation_parity -- --test-threads=2
cargo test --locked -p agena-web-types --lib
cargo test --locked -p agena-plugin-sdk --lib --features http,stdio -- --test-threads=2
cargo test --locked -p agena --bin agena tmux_cleanup_contract_tests -- --test-threads=1
```

> **Note on Linux sandboxing in local dev**: On Linux hosts where AppArmor or kernel policy blocks unprivileged user namespaces, stdio plugin sandbox tests in `agena-plugin-host --lib` may require `AGENA_SANDBOX=disabled` locally. Never disable sandbox enforcement in production defaults or CI.

### Web Frontend & Repository Tooling

```sh
# Web frontend (from packages/agena-web)
bun test ./tests
bun run build

# Repository scripts & architecture invariants (from repo root)
python3 -m unittest discover -s scripts/agena/tests -v
python3 -m unittest discover -s scripts/refactors/tests
python3 scripts/refactors/check-refactor-invariants.py --manifest scripts/refactors/failure-semantics-invariants.json
bash -n scripts/dependencies/check.sh
git diff --check
```

Confirm builds leave tracked generated files and lockfiles clean (`git diff --exit-code` when no source change is intended).
