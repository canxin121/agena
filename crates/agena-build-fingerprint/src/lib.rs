//! Compiled-in tool-runtime source fingerprint metadata.
//!
//! Exposed as non-`const`, `#[inline(never)]` functions so downstream crates
//! depend only on this crate's stable `.rmeta` ABI and do not rebuild when the
//! source fingerprint hash changes.

#[inline(never)]
pub fn tool_source_fingerprint() -> &'static str {
    env!("AGENA_TOOL_SOURCE_FINGERPRINT")
}

#[inline(never)]
pub fn tool_source_scope() -> &'static str {
    env!("AGENA_TOOL_SOURCE_SCOPE")
}

#[inline(never)]
pub fn tool_build_target() -> &'static str {
    env!("AGENA_TOOL_BUILD_TARGET")
}
