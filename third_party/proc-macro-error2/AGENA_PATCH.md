# Agena Patch — `proc-macro-error2` (`2.0.1`)

- **Upstream crate**: `proc-macro-error2 = 2.0.1`
- **Cargo patch**: `[patch.crates-io] proc-macro-error2 = { path = "third_party/proc-macro-error2" }`
- **Why patched**: Upstream `proc-macro-error2 2.0.1` publicly re-exports a private `proc_macro` extern crate, which Rust 1.97+ flags as a future-incompatibility hard error. This minimal visibility patch resolves the compiler-recommended visibility error.
- **Removal criteria**: Upstream `proc-macro-error2` publishes a release fixing the `proc_macro` visibility re-export (or transitive callers drop `proc-macro-error2`).
