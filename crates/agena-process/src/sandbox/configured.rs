//! Translate broad configured grants into native mounts without exposing host
//! scratch directories or making the sandbox's own launcher replaceable.

use super::path_aliases::identities;
use super::*;
use std::collections::HashSet;

pub(super) fn prepare(
    policy: &SandboxPolicy,
    temporary_root: &Path,
    launcher: &Path,
    cwd: &Path,
    environment: &HashMap<String, String>,
) -> io::Result<SandboxPolicy> {
    if !policy.configured_filesystem {
        return Ok(policy.clone());
    }
    let mut protected = Vec::new();
    for (path, _) in protected_launcher_paths(launcher, cwd, environment)? {
        protected.extend(protected_path_identities(&path)?);
    }
    partition(policy, temporary_root, &protected)
}

fn partition(
    policy: &SandboxPolicy,
    temporary_root: &Path,
    protected_writes: &[PathBuf],
) -> io::Result<SandboxPolicy> {
    let mut normalized = policy.clone();
    normalized.readonly_paths = identities(&policy.readonly_paths)?;
    normalized.readwrite_paths = identities(&policy.readwrite_paths)?;
    normalized.denied_paths = identities(&policy.denied_paths)?;
    normalized.default_denied_paths = identities(&policy.default_denied_paths)?;
    normalized.private_paths = identities(&policy.private_paths)?;
    // Saved settings reject conflicting physical aliases. Preserve the stricter
    // mode if a path changes identity between validation and native preparation.
    normalized.readwrite_paths.retain(|write| {
        !normalized
            .readonly_paths
            .iter()
            .any(|read| identity_within(read, write) && identity_within(write, read))
    });
    let policy = &normalized;
    let grants: Vec<_> = policy
        .readonly_paths
        .iter()
        .chain(&policy.readwrite_paths)
        .cloned()
        .collect();
    check_temporary_grants(&grants, temporary_root, &policy.private_paths, true)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut private_roots = shared_temporary_roots(temporary_root)?;
    private_roots.extend(reserved_system_roots());
    let private_roots = identities(&private_roots)?;
    let mut excluded = private_roots.clone();
    excluded.extend(identities(&policy.default_denied_paths)?);
    let protected_writes = identities(protected_writes)?;
    let mut readonly = Vec::new();
    let mut readwrite = Vec::new();
    for root in &policy.readonly_paths {
        readonly.extend(expand(policy, root, false, &excluded, &private_roots, &[])?);
    }
    for root in &policy.readwrite_paths {
        let expanded = expand(
            policy,
            root,
            true,
            &excluded,
            &private_roots,
            &protected_writes,
        )?;
        if expanded.len() != 1 || expanded[0] != *root {
            // Retain readable directory structure, while leaving ancestors of
            // trusted executables read-only so they cannot be renamed/replaced.
            readonly.extend(expand(policy, root, false, &excluded, &private_roots, &[])?);
        }
        readwrite.extend(expanded);
    }
    readonly.sort();
    readonly.dedup();
    readwrite.sort();
    readwrite.dedup();
    readonly.retain(|read| {
        !readwrite
            .iter()
            .any(|write| identity_within(read, write) && identity_within(write, read))
    });
    if readonly.len() + readwrite.len() > 8192 {
        return Err(invalid(
            "configured sandbox roots require too many mounts; grant more specific directories",
        ));
    }
    let mut prepared = policy.clone();
    prepared.readonly_paths = readonly;
    prepared.readwrite_paths = readwrite;
    prepared.default_denied_paths.clear();
    prepared.configured_filesystem = false;
    Ok(prepared)
}

const MAX_UNWRITABLE_WRITE_DESCENT_DEPTH: usize = 2;

fn expand(
    policy: &SandboxPolicy,
    root: &Path,
    write: bool,
    excluded: &[PathBuf],
    private_roots: &[PathBuf],
    protected_writes: &[PathBuf],
) -> io::Result<Vec<PathBuf>> {
    let identity = policy_path_identity(root)?;
    // Class defaults and private shared roots remove an inherited broad grant;
    // a separate concrete descendant grant can still reopen its own subtree.
    let mut cuts: Vec<_> = excluded
        .iter()
        .filter(|cut| identity_within(cut, &identity))
        .cloned()
        .collect();
    // Trusted executable paths cannot be reopened through a more specific
    // writable grant. This also protects their replaceable directory entries.
    cuts.extend(protected_writes.iter().cloned());
    let mut result = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut visited = HashSet::new();
    while let Some((path, unwritable_depth)) = pending.pop() {
        let derived = path != root;
        // Broad defaults describe the invoking user's accessible resources.
        // An unreadable sibling or stale symlink must not make every granted
        // resource unusable. Explicit roots still reach strict MXC validation.
        if derived && !super::host_access::can_delegate(&path, false)? {
            continue;
        }
        let canonical = policy_path_identity(&path)?;
        if !visited.insert(canonical.clone()) {
            continue;
        }
        if cuts
            .iter()
            .any(|cut| identity_within(&canonical, cut) || identity_within(&path, cut))
        {
            continue;
        }
        let access = access_at(policy, &canonical);
        if access == 0 || (write && access != 2) {
            continue;
        }
        // Enumerating a parent grant must not turn one of its symlinks into an
        // additional grant for a reserved tree or a less-authorized target.
        if canonical != path
            && private_roots
                .iter()
                .any(|cut| identity_within(&canonical, cut))
            && !identity_within(&canonical, &identity)
        {
            continue;
        }
        let mut split = cuts
            .iter()
            .any(|cut| identity_within(cut, &canonical) || identity_within(cut, &path));
        let mut next_unwritable_depth = 0usize;
        if write && derived && !super::host_access::can_delegate(&path, true)? {
            // A read-only parent such as /home, /Users, or /media/<user> can
            // contain a user-owned writable subtree. Descend with a tight depth
            // bound to reach those subtrees without granting the parent, and
            // never crawl OS-owned system trees or macOS TCC privacy domains
            // during broad `/` or `$HOME` expansion.
            if !path.is_dir()
                || unwritable_depth >= MAX_UNWRITABLE_WRITE_DESCENT_DEPTH
                || !may_descend_unwritable(root, &path)
                || !may_descend_unwritable(&identity, &canonical)
            {
                continue;
            }
            split = true;
            next_unwritable_depth = unwritable_depth + 1;
        }
        // PSEC's writable Windows volume-root grant does not recursively cover
        // existing child trees. Keep an uncut root for new root entries and
        // explicitly grant each existing, authorized subtree as well.
        let volume_write = cfg!(windows) && write && path.parent().is_none();
        if volume_write && !split {
            result.push(path.clone());
        }
        if split || volume_write {
            let mut children = std::fs::read_dir(&path)
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "cannot partition configured sandbox directory {}: {error}",
                            path.display()
                        ),
                    )
                })?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()?;
            children.sort();
            pending.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| (child, next_unwritable_depth)),
            );
        } else {
            result.push(path);
        }
        if result.len() > 8192 {
            return Err(invalid(
                "configured sandbox roots require too many mounts; grant more specific directories",
            ));
        }
    }
    Ok(result)
}

fn may_descend_unwritable(root: &Path, path: &Path) -> bool {
    if !crate::macos_privacy_boundary::may_descend(root, path) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        may_descend_unwritable_on_linux(root, path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Platform-independent Linux OS system-tree boundary for broad write expansion.
///
/// OS-owned system trees remain mounted read-only via the read-only pass, and
/// explicitly granting a root inside one of them still allows descent within
/// that chosen scope.
#[cfg(any(target_os = "linux", test))]
fn may_descend_unwritable_on_linux(root: &Path, path: &Path) -> bool {
    if root == path {
        return true;
    }
    for base in [
        "/usr",
        "/var",
        "/etc",
        "/boot",
        "/snap",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/bin",
        "/sbin",
        "/bin.usr-is-merged",
        "/lib.usr-is-merged",
        "/sbin.usr-is-merged",
        "/cdrom",
        "/lost+found",
    ] {
        let base = Path::new(base);
        if path.starts_with(base) && !root.starts_with(base) {
            return false;
        }
    }
    true
}

/// OS-owned virtual/device/socket trees that must never be emitted as broad
/// `readonly_paths` or `readwrite_paths` mounts when partitioning `/`.
///
/// - On Linux, bind-mounting host `/proc`, `/sys`, `/dev`, or `/run` would
///   replace Bubblewrap's isolated kernel views or expose service sockets.
/// - On macOS Seatbelt, `readonly_paths` emits `(deny file-write* network-bind
///   network-outbound (subpath ...))` AFTER Seatbelt's baseline rules. Emitting
///   `/dev` overrides `(allow file-read* file-write* (literal "/dev/null"))`
///   (plus `/dev/zero`, `/dev/random`, `/dev/urandom`, `/dev/tty`, `/dev/ptmx`,
///   `/dev/ttys*`), breaking shell redirections and `git`/`xcodebuild`. Emitting
///   `/private/var/run` denies AF_UNIX `network-outbound` to system sockets such
///   as `mDNSResponder` and `syslog`.
fn reserved_system_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        ["/proc", "/sys", "/dev", "/run"]
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        reserved_system_roots_for_macos()
    }
    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
    {
        vec![PathBuf::from("/dev")]
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

#[cfg(any(target_os = "macos", test))]
fn reserved_system_roots_for_macos() -> Vec<PathBuf> {
    ["/dev", "/var/run", "/private/var/run"]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

/// Permission of a concrete target, including more-specific read-only roots.
/// Explicit denies are absolute; default denies can be reopened by descendants.
fn access_at(policy: &SandboxPolicy, path: &Path) -> u8 {
    if policy
        .denied_paths
        .iter()
        .any(|root| identity_within(path, root))
    {
        return 0;
    }
    policy
        .readonly_paths
        .iter()
        .map(|root| (root, 1))
        .chain(policy.readwrite_paths.iter().map(|root| (root, 2)))
        .chain(policy.default_denied_paths.iter().map(|root| (root, 0)))
        .filter(|(root, _)| identity_within(path, root))
        .max_by_key(|(root, access)| (root.components().count(), 2 - *access))
        .map_or(0, |(_, access)| access)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_grant(paths: &[PathBuf], target: &Path) -> bool {
        paths.iter().any(|root| identity_within(target, root))
    }

    #[cfg(unix)]
    #[test]
    fn broad_grants_skip_inaccessible_and_missing_derived_paths() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let readable = root.join("readable");
        let blocked = root.join("blocked");
        let missing = root.join("missing-link");
        std::fs::create_dir(&readable).unwrap();
        std::fs::create_dir(&blocked).unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o0)).unwrap();
        symlink(root.join("missing-target"), &missing).unwrap();
        let blocked_readable = super::super::host_access::can_delegate(&blocked, false).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![root.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("tmp"), &[]).unwrap();
        assert!(contains_grant(&prepared.readonly_paths, &readable));
        assert_eq!(
            contains_grant(&prepared.readonly_paths, &blocked),
            blocked_readable
        );
        assert!(!contains_grant(&prepared.readonly_paths, &missing));
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn broad_writable_grant_reaches_writable_children_of_host_readonly_directories() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let parent = root.join("readonly-parent");
        let writable = parent.join("writable-child");
        std::fs::create_dir_all(&writable).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let parent_writable = super::super::host_access::can_delegate(&parent, true).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readwrite_paths: vec![root.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("tmp"), &[]).unwrap();
        assert!(contains_grant(&prepared.readwrite_paths, &writable));
        assert_eq!(
            contains_grant(&prepared.readwrite_paths, &parent),
            parent_writable
        );
        assert!(contains_grant(&prepared.readonly_paths, &parent) || parent_writable);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn broad_readonly_grant_excludes_shared_scratch_and_reopens_concrete_workspace() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let temporary = root.join("tmp");
        let workspace = temporary.join("project");
        let outside = root.join("reference");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(temporary.join("agena-sandbox-other-task")).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![root.clone()],
            readwrite_paths: vec![workspace.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &temporary, &[]).unwrap();
        assert!(contains_grant(&prepared.readonly_paths, &outside));
        assert!(!contains_grant(&prepared.readonly_paths, &temporary));
        assert_eq!(prepared.readwrite_paths, [workspace]);
        assert!(!prepared.configured_filesystem);
    }

    #[test]
    fn default_denied_workspace_can_reopen_a_single_concrete_file() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let workspace = root.join("project");
        let outside = root.join("reference");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let allowed = workspace.join("allowed.txt");
        std::fs::write(&allowed, "allowed").unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![root.clone()],
            readwrite_paths: vec![allowed.clone()],
            default_denied_paths: vec![workspace.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("temp"), &[]).unwrap();
        assert!(contains_grant(&prepared.readonly_paths, &outside));
        assert!(!contains_grant(&prepared.readonly_paths, &workspace));
        assert_eq!(prepared.readwrite_paths, [allowed]);
        assert!(prepared.default_denied_paths.is_empty());
        assert!(prepared.denied_paths.is_empty());
    }

    #[test]
    fn broad_write_grant_keeps_trusted_ancestors_readonly_and_siblings_writable() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let trusted = root.join("install/bin");
        let output = root.join("output");
        std::fs::create_dir_all(&trusted).unwrap();
        std::fs::create_dir(&output).unwrap();
        let executable = trusted.join("agena");
        std::fs::write(&executable, "fixture").unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readwrite_paths: vec![root.clone()],
            ..Default::default()
        };
        let prepared = partition(
            &policy,
            &root.join("temp"),
            std::slice::from_ref(&executable),
        )
        .unwrap();
        assert!(contains_grant(&prepared.readwrite_paths, &output));
        assert!(!contains_grant(&prepared.readwrite_paths, &executable));
        assert!(!contains_grant(&prepared.readwrite_paths, &trusted));
        assert!(contains_grant(&prepared.readonly_paths, &executable));
    }

    #[cfg(unix)]
    #[test]
    fn splitting_writable_parent_does_not_grant_a_readonly_symlink_target() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let workspace = root.join("project");
        let outside = root.join("reference");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let protected = workspace.join("launcher");
        std::fs::write(&protected, "fixture").unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join("alias")).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![outside.clone()],
            readwrite_paths: vec![workspace.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("temp"), &[protected]).unwrap();
        assert!(!contains_grant(&prepared.readwrite_paths, &outside));
        assert!(!prepared.readwrite_paths.contains(&workspace.join("alias")));
        assert!(contains_grant(&prepared.readonly_paths, &workspace));
    }

    #[test]
    fn explicit_other_task_grant_is_still_rejected() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let reserved = root.join("agena-sandbox-other-task");
        std::fs::create_dir(&reserved).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![reserved],
            ..Default::default()
        };
        assert!(
            partition(&policy, &root, &[])
                .unwrap_err()
                .to_string()
                .contains("another task")
        );
    }

    #[test]
    fn equal_identity_readonly_boundary_cannot_be_reopened_by_a_write_alias() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let data = root.join("data.txt");
        std::fs::write(&data, "fixture").unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![root.clone()],
            readwrite_paths: vec![root.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("temp"), &[]).unwrap();
        assert!(prepared.readwrite_paths.is_empty());
        assert!(contains_grant(&prepared.readonly_paths, &data));
    }

    #[cfg(unix)]
    #[test]
    fn broad_root_partition_never_emits_dev_and_preserves_seatbelt_dev_null() {
        let macos_roots = reserved_system_roots_for_macos();
        assert!(macos_roots.contains(&PathBuf::from("/dev")));
        assert!(macos_roots.contains(&PathBuf::from("/private/var/run")));

        let fixture = tempfile::tempdir().unwrap();
        let temporary = fixture.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readonly_paths: vec![PathBuf::from("/")],
            ..Default::default()
        };
        let prepared = partition(&policy, &temporary, &[]).unwrap();
        assert!(
            !contains_grant(&prepared.readonly_paths, Path::new("/dev")),
            "partitioning `/` must never emit `/dev` in readonly_paths: {:?}",
            prepared.readonly_paths
        );
        assert!(
            !contains_grant(&prepared.readwrite_paths, Path::new("/dev")),
            "partitioning `/` must never emit `/dev` in readwrite_paths"
        );

        // Verify the exact Seatbelt profile emitted by mxc-sdk keeps `/dev/null`
        // writable when `/dev` is excluded from `readonly_paths` (and prove that
        // including `/dev` emits a shadowing `(deny file-write* ... (subpath "/dev"))`).
        let request = mxc_sdk::mxc_common::models::ExecutionRequest::default();
        let safe_profile = mxc_sdk::seatbelt_common::profile_builder::build_profile_with_proxy(
            &request,
            None,
            &mxc_sdk::seatbelt_common::profile_builder::ProfileInputs {
                readonly_paths: vec!["/Applications".into(), "/Volumes".into()],
                readwrite_paths: vec!["/Volumes/Rc20/Projects/thudo".into()],
                denied_paths: Vec::new(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(safe_profile.contains("(literal \"/dev/null\")"));
        assert!(!safe_profile.contains("(subpath \"/dev\")"));

        let broken_profile = mxc_sdk::seatbelt_common::profile_builder::build_profile_with_proxy(
            &request,
            None,
            &mxc_sdk::seatbelt_common::profile_builder::ProfileInputs {
                readonly_paths: vec!["/dev".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            broken_profile.contains(
                "(deny file-write* network-bind network-outbound\n    (subpath \"/dev\")"
            ),
            "Seatbelt emits a trailing write-deny whenever `/dev` enters readonly_paths"
        );
    }

    #[test]
    fn linux_system_tree_boundary_requires_explicit_root() {
        for system_path in [
            "/usr",
            "/usr/share",
            "/var",
            "/var/lib",
            "/etc",
            "/boot",
            "/snap",
            "/lib",
            "/lib64",
            "/bin",
            "/sbin",
        ] {
            assert!(
                !may_descend_unwritable_on_linux(Path::new("/"), Path::new(system_path)),
                "broad `/` write expansion must not descend into {system_path}"
            );
        }
        assert!(may_descend_unwritable_on_linux(
            Path::new("/"),
            Path::new("/home")
        ));
        assert!(may_descend_unwritable_on_linux(
            Path::new("/"),
            Path::new("/media")
        ));
        assert!(may_descend_unwritable_on_linux(
            Path::new("/var/www"),
            Path::new("/var/www/app")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn broad_writable_grant_bounds_unwritable_descent_depth() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let ro1 = root.join("ro1");
        let ro2 = ro1.join("ro2");
        let ro3 = ro2.join("ro3");
        let writable_within_bound = ro2.join("writable-at-depth-2");
        let writable_past_bound = ro3.join("writable-at-depth-3");
        std::fs::create_dir_all(&writable_within_bound).unwrap();
        std::fs::create_dir_all(&writable_past_bound).unwrap();

        // Set permissions bottom-up so child directories remain creatable first.
        std::fs::set_permissions(&ro3, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&ro2, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&ro1, std::fs::Permissions::from_mode(0o555)).unwrap();

        let ro1_writable = super::super::host_access::can_delegate(&ro1, true).unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readwrite_paths: vec![root.clone()],
            ..Default::default()
        };
        let prepared = partition(&policy, &root.join("tmp"), &[]).unwrap();

        // Always restore permissions before asserting so tempdir cleanup succeeds.
        std::fs::set_permissions(&ro1, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&ro2, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&ro3, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(contains_grant(
            &prepared.readwrite_paths,
            &writable_within_bound
        ));
        if !ro1_writable {
            assert!(
                !contains_grant(&prepared.readwrite_paths, &writable_past_bound),
                "unwritable descent beyond MAX_UNWRITABLE_WRITE_DESCENT_DEPTH must stop"
            );
            assert!(contains_grant(&prepared.readonly_paths, &ro1));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn broad_root_write_partition_skips_linux_system_trees_quickly() {
        let fixture = tempfile::tempdir().unwrap();
        let temporary = fixture.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            configured_filesystem: true,
            readwrite_paths: vec![PathBuf::from("/")],
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let prepared = partition(&policy, &temporary, &[]).unwrap();
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "broad `/` write partition took {elapsed:?}; likely crawled OS system trees"
        );
        assert!(contains_grant(&prepared.readonly_paths, Path::new("/usr")));
        if !super::super::host_access::can_delegate(Path::new("/usr"), true).unwrap() {
            assert!(
                !contains_grant(&prepared.readwrite_paths, Path::new("/usr")),
                "`/usr` must stay read-only during broad `/` write partition"
            );
        }
        assert!(!contains_grant(&prepared.readonly_paths, Path::new("/dev")));
        assert!(!contains_grant(
            &prepared.readwrite_paths,
            Path::new("/dev")
        ));
    }
}
