//! Guard broad filesystem traversal against crossing macOS TCC privacy domains.
//!
//! Opportunistic discovery or broad root partitioning from `/` or `$HOME` must
//! not descend into protected user folders, app data containers, or mounted
//! drives and trigger a storm of per-folder macOS TCC dialogs. Explicitly
//! selecting a workspace or grant root inside one of those domains still allows
//! traversal within that chosen scope.

use std::path::{Component, Path, PathBuf};

/// Whether broad discovery or root expansion rooted at `root` may descend into `path`.
pub fn may_descend(root: &Path, path: &Path) -> bool {
    if cfg!(target_os = "macos") {
        may_descend_on_macos(root, path)
    } else {
        true
    }
}

/// Platform-independent implementation of the macOS TCC boundary policy so it
/// can be tested on any OS.
pub fn may_descend_on_macos(root: &Path, path: &Path) -> bool {
    if root == path {
        return true;
    }
    // Do not traverse mounted drives just because the caller started from `/`
    // or `/Volumes`. Selecting `/Volumes/MyDrive` or a project under it is explicit.
    for base in ["/Volumes", "/Network"] {
        let base = Path::new(base);
        if path.starts_with(base) && !root.starts_with(base) {
            return false;
        }
        if root == base && path != base {
            return false;
        }
    }
    for base in ["/Library", "/System", "/Applications", "/private/var"] {
        let base = Path::new(base);
        if path.starts_with(base) && !root.starts_with(base) {
            return false;
        }
    }

    let mut components = path.components();
    if components.next() != Some(Component::RootDir)
        || components.next() != Some(Component::Normal("Users".as_ref()))
    {
        return true;
    }
    let Some(Component::Normal(user)) = components.next() else {
        return true;
    };
    let Some(Component::Normal(folder)) = components.next() else {
        return true;
    };
    if matches!(
        folder.to_str(),
        Some(
            "Library"
                | "Desktop"
                | "Documents"
                | "Downloads"
                | "Pictures"
                | "Music"
                | "Movies"
                | ".Trash"
        )
    ) {
        let boundary = PathBuf::from("/Users").join(user).join(folder);
        return root.starts_with(boundary);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_and_root_traversal_does_not_cross_macos_privacy_domains() {
        for folder in [
            "Library",
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Movies",
            ".Trash",
        ] {
            let protected = PathBuf::from("/Users/alice").join(folder);
            assert!(!may_descend_on_macos(Path::new("/Users/alice"), &protected));
            assert!(!may_descend_on_macos(
                Path::new("/"),
                &protected.join("nested")
            ));
            assert!(may_descend_on_macos(&protected, &protected.join("project")));
        }
        assert!(may_descend_on_macos(
            Path::new("/Users/alice"),
            Path::new("/Users/alice/Projects/Library/src")
        ));
    }

    #[test]
    fn system_app_and_volume_trees_require_explicit_root() {
        assert!(!may_descend_on_macos(Path::new("/"), Path::new("/Volumes")));
        assert!(!may_descend_on_macos(
            Path::new("/Volumes"),
            Path::new("/Volumes/External")
        ));
        assert!(may_descend_on_macos(
            Path::new("/Volumes/External"),
            Path::new("/Volumes/External/project")
        ));
        for protected in [
            "/Library/Application Support",
            "/System/Library",
            "/Applications/Example.app",
            "/private/var/folders",
        ] {
            assert!(!may_descend_on_macos(Path::new("/"), Path::new(protected)));
        }
        assert!(may_descend_on_macos(
            Path::new("/Library/Example"),
            Path::new("/Library/Example/src")
        ));
        assert!(may_descend_on_macos(
            Path::new("/private/var/folders/test"),
            Path::new("/private/var/folders/test/child")
        ));
    }
}
