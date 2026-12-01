//! Generate Rustdoc pages from the checked-in bundled tools reference.
use std::path::PathBuf;

#[path = "build/rustdoc.rs"]
mod rustdoc;

fn main() {
    let manifest =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("build output directory"));
    rustdoc::write_pages(&manifest, &out);
}
