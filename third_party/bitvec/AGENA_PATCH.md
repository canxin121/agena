# Agena Patch — `bitvec` (`1.1.1`)

- **Upstream crate**: `bitvec = 1.1.1`
- **Cargo patch**: `[patch.crates-io] bitvec = { path = "third_party/bitvec" }`
- **Why patched**: The upstream `bitvec` alignment proof assumes `align_of(T) == size_of(T)`, which is false for wider scalar types under the m68k Linux ABI. `bitvec`'s pointer code already uses the actual Rust alignment, so this patch relaxes the ABI-incorrect assertion for universal-matrix portability.
- **Removal criteria**: Upstream `bitvec` merges the alignment proof fix and publishes a release.
