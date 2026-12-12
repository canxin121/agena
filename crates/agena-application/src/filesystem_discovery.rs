//! Bound opportunistic discovery before opening macOS privacy domains.
//!
//! A recursive home/root scan must not trigger a new TCC prompt for every app
//! container, standard user folder, or mounted disk it happens to encounter.
//! Explicitly choosing a workspace inside such a domain still allows access.
//! This is a discovery policy, not an authorization check; never probe private
//! files or cache an OS grant based on whether a previous read happened to work.

use std::path::Path;

/// Run a bounded single-worker walk whose filter executes BEFORE opening a
/// directory. ignore's serial iterator uses walkdir, which opens directories
/// before calling filter_entry; skipping afterwards is too late for TCC.
pub fn visit(
    builder: &mut ignore::WalkBuilder,
    visitor: impl FnMut(Result<ignore::DirEntry, ignore::Error>) -> ignore::WalkState + Send,
) {
    let visitor = std::sync::Mutex::new(visitor);
    builder
        .threads(1)
        .build_parallel()
        .run(|| Box::new(|entry| visitor.lock().expect("discovery visitor poisoned")(entry)));
}

/// Whether recursive file discovery may descend into `path` from `root`.
/// Direct directory listing and explicit file reads remain available.
pub fn may_descend(root: &Path, path: &Path) -> bool {
    agena_process::macos_privacy_boundary::may_descend(root, path)
}
