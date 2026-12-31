//! Safe, read-only discovery of user-installed CLI binaries and developer
//! toolchains for MXC-isolated shells, terminals, and language servers.
//!
//! Security boundaries:
//! - Never mounts `$HOME`, `/`, `/home`, `/Users`, `/root`, or shared temp roots.
//! - Never mounts `$HOME/.local/share` or `$HOME/.local/lib` wholesale.
//! - Never exposes `~/.cargo/credentials*`, `~/.cargo/config.toml`, or
//!   `~/.local/share/uv/credentials`.
//! - Always respects explicit `denied_paths`, `private_storage_roots`, and host
//!   read permissions, and skips anything overlapping `readwrite_paths` so a
//!   writable workspace tree is never silently downgraded to read-only.

use super::path_aliases::identities;
use super::*;
use std::collections::HashSet;

const MAX_AUTO_RUNTIME_MOUNTS: usize = 256;
const MAX_SYMLINK_SCAN_PER_DIR: usize = 512;

/// Trusted host locations captured before `sanitize_environment` strips `HOME`
/// and private cache variables. Never forwarded verbatim into workload env.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostRuntimeContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdg_config_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdg_data_home: Option<PathBuf>,
}

impl HostRuntimeContext {
    pub(super) fn capture(source: &HashMap<String, String>) -> Self {
        let lookup = |name: &str| {
            source
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = lookup("HOME").or_else(|| lookup("USERPROFILE"));
        let cargo_home = lookup("CARGO_HOME").or_else(|| home.as_ref().map(|h| h.join(".cargo")));
        let xdg_config_home =
            lookup("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        let xdg_data_home =
            lookup("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        Self {
            home,
            cargo_home,
            xdg_config_home,
            xdg_data_home,
        }
    }

    pub(super) fn resolved_home(&self) -> Option<PathBuf> {
        self.home
            .clone()
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .filter(|path| path.is_absolute())
    }

    pub(super) fn resolved_cargo_home(&self) -> Option<PathBuf> {
        self.cargo_home
            .clone()
            .or_else(|| self.resolved_home().map(|home| home.join(".cargo")))
            .filter(|path| path.is_absolute())
    }

    pub(super) fn resolved_xdg_config_home(&self) -> Option<PathBuf> {
        self.xdg_config_home
            .clone()
            .or_else(|| self.resolved_home().map(|home| home.join(".config")))
            .filter(|path| path.is_absolute())
    }

    pub(super) fn resolved_xdg_data_home(&self) -> Option<PathBuf> {
        self.xdg_data_home
            .clone()
            .or_else(|| self.resolved_home().map(|home| home.join(".local/share")))
            .filter(|path| path.is_absolute())
    }
}

#[derive(Debug, Default)]
pub(super) struct DiscoveredRuntimes {
    pub readonly_paths: Vec<PathBuf>,
    pub cargo_cache_links: Vec<(&'static str, PathBuf)>,
    pub extra_env: Vec<(String, String)>,
}

/// Recognize self-contained installation libraries adjacent to a directly
/// executed runtime binary (Node.js, Go, JDK). Never exposes `$HOME/.local`
/// siblings or arbitrary user repositories.
pub(super) fn add_toolchain_libraries(executable: &Path, paths: &mut Vec<PathBuf>) {
    let Some(stem) = executable.file_stem().and_then(OsStr::to_str) else {
        return;
    };
    let program = stem.to_ascii_lowercase();
    let Some(directory) = executable.parent() else {
        return;
    };
    let Some(prefix) = bin_prefix(directory) else {
        return;
    };
    if is_user_local_prefix(prefix) {
        return;
    }
    if matches!(
        program.as_str(),
        "node" | "nodejs" | "npm" | "npx" | "corepack" | "pnpm" | "pnpx" | "yarn" | "yarnpkg"
    ) {
        let node_modules = prefix.join("lib").join("node_modules");
        if node_modules.is_dir() {
            paths.push(node_modules);
            let include = prefix.join("include").join("node");
            if include.is_dir() {
                paths.push(include);
            }
        }
    } else if matches!(program.as_str(), "go" | "gofmt") {
        let src = prefix.join("src");
        let pkg = prefix.join("pkg");
        if src.is_dir() && pkg.is_dir() {
            paths.push(src);
            paths.push(pkg);
            let lib = prefix.join("lib");
            if lib.is_dir() {
                paths.push(lib);
            }
        }
    } else if matches!(
        program.as_str(),
        "java" | "javac" | "jar" | "javadoc" | "javap" | "jshell" | "jdeps" | "jlink" | "jpackage"
    ) {
        add_jdk_prefix_paths(prefix, paths);
    }
}

/// Best-effort discovery of host CLI directories from `PATH`, their resolved
/// executable symlink targets, well-known toolchain runtimes, and read-only
/// Cargo crate caches. Every candidate is strictly filtered against policy
/// denials, private storage roots, shared temp roots, and writable grants.
pub(super) fn discover_path_runtimes(
    policy: &SandboxPolicy,
    temporary_root: &Path,
    environment: &HashMap<String, String>,
    host: &HostRuntimeContext,
) -> io::Result<DiscoveredRuntimes> {
    let filter = RuntimeFilter::new(policy, temporary_root, host)?;
    let mut state = Collector::new(filter);

    let path_value = environment.get("PATH").or_else(|| environment.get("Path"));
    let mut mounted_path_dirs = Vec::new();
    let mut has_cargo_bin = false;
    let mut has_uv_bin = false;

    // Pass 1 (highest priority): mount readable PATH directories themselves and
    // safe adjacent toolchain libraries.
    if let Some(path) = path_value {
        for directory in std::env::split_paths(path) {
            if !directory.is_absolute() || !directory.is_dir() {
                continue;
            }
            if is_system_runtime_directory(&directory) {
                if executable_exists_in(&directory, "cargo") {
                    has_cargo_bin = true;
                }
                if executable_exists_in(&directory, "uv") {
                    has_uv_bin = true;
                }
                continue;
            }
            let Some(canonical) = state.add_path_and_alias(&directory)? else {
                continue;
            };
            if executable_exists_in(&canonical, "cargo") {
                has_cargo_bin = true;
            }
            if executable_exists_in(&canonical, "uv") {
                has_uv_bin = true;
            }
            add_prefix_runtimes(&directory, &canonical, &mut state)?;
            mounted_path_dirs.push((directory, canonical));
        }
    }

    // Pass 2: mount explicit runtime environment roots (JAVA_HOME, GOROOT,
    // DOTNET_ROOT) and version-manager shim stores referenced by PATH or env.
    add_environment_runtimes(environment, host, &mounted_path_dirs, &mut state)?;

    // Pass 3: expose uv-managed Python installations (strictly `python/`,
    // never sibling `credentials/`).
    if let Some(uv_python) = resolve_uv_python_dir(environment, host, has_uv_bin)
        && let Some(canonical) = state.add_or_reuse_accessible(&uv_python)?
        && !environment
            .keys()
            .any(|key| key.eq_ignore_ascii_case("UV_PYTHON_INSTALL_DIR"))
        && let Some(value) = canonical.to_str()
    {
        state
            .extra_env
            .push(("UV_PYTHON_INSTALL_DIR".to_owned(), value.to_owned()));
    }

    // Pass 4: expose read-only host Cargo crate cache (`registry` and `git`)
    // via symlinks inside the private writable scratch CARGO_HOME.
    // `~/.cargo/credentials*` and `~/.cargo/config.toml` are never exposed.
    if has_cargo_bin && let Some(cargo_home) = host.resolved_cargo_home() {
        for name in ["registry", "git"] {
            let candidate = cargo_home.join(name);
            if candidate.is_dir()
                && let Some(canonical) = state.add_canonical_or_reuse_accessible(&candidate)?
            {
                state.cargo_cache_links.push((name, canonical));
            }
        }
    }

    // Pass 5: resolve 1-level external symlinks inside non-system PATH
    // directories (mounting exact target files, plus enclosing `node_modules`
    // or Python venv stdlib when applicable).
    for (directory, canonical) in &mounted_path_dirs {
        if state.at_budget() {
            break;
        }
        add_directory_symlink_targets(directory, canonical, &mut state)?;
    }

    Ok(state.finish())
}

const MAX_CARGO_OVERLAY_ENTRIES: usize = 16_384;

fn symlink_dir_best_effort(target: &Path, link: &Path) {
    if link.exists() || link.symlink_metadata().is_ok() {
        return;
    }
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_dir(target, link);
}

fn symlink_file_best_effort(target: &Path, link: &Path) {
    if link.exists() || link.symlink_metadata().is_ok() {
        return;
    }
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_file(target, link);
}

/// Overlay a two-level Cargo cache directory (such as `registry/src/<index>/<crate>`
/// or `registry/cache/<index>/<crate>.crate` or `git/checkouts/<repo>/<rev>`) into
/// writable scratch: the `<index>` parent directories are created as real writable
/// directories inside scratch while each existing child entry is symlinked read-only
/// to the host cache. That lets Cargo both reuse all cached/unpacked crates and
/// unpack or fetch new ones into scratch without writing to the read-only host
/// `~/.cargo`.
fn overlay_two_level_cargo_dir(host_dir: &Path, scratch_dir: &Path, remaining: &mut usize) {
    if std::fs::create_dir_all(scratch_dir).is_err() {
        return;
    }
    let Ok(buckets) = std::fs::read_dir(host_dir) else {
        return;
    };
    for bucket in buckets.flatten() {
        if *remaining == 0 {
            break;
        }
        let bucket_path = bucket.path();
        let Ok(bucket_meta) = std::fs::metadata(&bucket_path) else {
            continue;
        };
        if !bucket_meta.is_dir() {
            continue;
        }
        let scratch_bucket = scratch_dir.join(bucket.file_name());
        if std::fs::create_dir_all(&scratch_bucket).is_err() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&bucket_path) else {
            continue;
        };
        for entry in entries.flatten() {
            if *remaining == 0 {
                break;
            }
            let target = entry.path();
            let link = scratch_bucket.join(entry.file_name());
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(&target, &link);
            #[cfg(windows)]
            if entry
                .file_type()
                .ok()
                .map(|kind| kind.is_dir())
                .unwrap_or_else(|| target.is_dir())
            {
                symlink_dir_best_effort(&target, &link);
            } else {
                symlink_file_best_effort(&target, &link);
            }
            *remaining -= 1;
        }
    }
}

/// Prepare a writable scratch `CARGO_HOME` backed by read-only links to the
/// host's Cargo caches (`registry/index`, `registry/cache/<idx>/*`,
/// `registry/src/<idx>/*`, `git/db`, `git/checkouts/<repo>/*`) and, when the
/// host `~/.cargo` is authorized read-only by policy, non-credential Cargo
/// config (`config.toml` / `config`).
///
/// Keeping `scratch/cargo`, `registry/src/<idx>`, and `registry/cache/<idx>`
/// writable allows `cargo build` / `cargo test --locked` to acquire
/// `.package-cache` locks and unpack crates even under the default
/// `external: readonly` policy, without mutating host `~/.cargo` or exposing
/// host `credentials*`.
pub(super) fn prepare_cargo_home_overlay(
    scratch_cargo: &Path,
    links: &[(&'static str, PathBuf)],
    readable_host_cargo: Option<&Path>,
) {
    if std::fs::create_dir_all(scratch_cargo).is_err() {
        return;
    }
    if let Some(host_cargo) = readable_host_cargo {
        for config_name in ["config.toml", "config"] {
            let candidate = host_cargo.join(config_name);
            if candidate.is_file()
                && let Ok(canonical) = candidate.canonicalize()
            {
                symlink_file_best_effort(&canonical, &scratch_cargo.join(config_name));
            }
        }
    }
    let mut remaining = MAX_CARGO_OVERLAY_ENTRIES;
    for (name, target) in links {
        match *name {
            "registry" => {
                let scratch_registry = scratch_cargo.join("registry");
                if std::fs::create_dir_all(&scratch_registry).is_err() {
                    continue;
                }
                let host_index = target.join("index");
                if host_index.is_dir() {
                    symlink_dir_best_effort(&host_index, &scratch_registry.join("index"));
                }
                let host_cache = target.join("cache");
                if host_cache.is_dir() {
                    overlay_two_level_cargo_dir(
                        &host_cache,
                        &scratch_registry.join("cache"),
                        &mut remaining,
                    );
                }
                let host_src = target.join("src");
                if host_src.is_dir() {
                    overlay_two_level_cargo_dir(
                        &host_src,
                        &scratch_registry.join("src"),
                        &mut remaining,
                    );
                } else {
                    let _ = std::fs::create_dir_all(scratch_registry.join("src"));
                }
            }
            "git" => {
                let scratch_git = scratch_cargo.join("git");
                if std::fs::create_dir_all(&scratch_git).is_err() {
                    continue;
                }
                let host_db = target.join("db");
                if host_db.is_dir() {
                    symlink_dir_best_effort(&host_db, &scratch_git.join("db"));
                }
                let host_checkouts = target.join("checkouts");
                if host_checkouts.is_dir() {
                    overlay_two_level_cargo_dir(
                        &host_checkouts,
                        &scratch_git.join("checkouts"),
                        &mut remaining,
                    );
                }
            }
            _ => symlink_dir_best_effort(target, &scratch_cargo.join(name)),
        }
    }
}

/// Check whether `path` is covered by at least one readable grant and not masked
/// by an explicit denial.
pub(super) fn path_is_readable(
    path: &Path,
    readonly_paths: &[PathBuf],
    readwrite_paths: &[PathBuf],
    denied_paths: &[PathBuf],
) -> bool {
    let Ok(target_ids) = identities(&[path.to_path_buf()]) else {
        return false;
    };
    let Ok(denied_ids) = identities(denied_paths) else {
        return false;
    };
    if target_ids
        .iter()
        .any(|id| denied_ids.iter().any(|denied| identity_within(id, denied)))
    {
        return false;
    }
    let Ok(ro_ids) = identities(readonly_paths) else {
        return false;
    };
    let Ok(rw_ids) = identities(readwrite_paths) else {
        return false;
    };
    target_ids.iter().any(|id| {
        ro_ids
            .iter()
            .chain(&rw_ids)
            .any(|grant| identity_within(id, grant))
    })
}

/// Check whether `path` is covered by a writable grant and not masked by an
/// explicit denial.
pub(super) fn path_is_writable(
    path: &Path,
    readwrite_paths: &[PathBuf],
    denied_paths: &[PathBuf],
) -> bool {
    let Ok(target_ids) = identities(&[path.to_path_buf()]) else {
        return false;
    };
    let Ok(denied_ids) = identities(denied_paths) else {
        return false;
    };
    if target_ids
        .iter()
        .any(|id| denied_ids.iter().any(|denied| identity_within(id, denied)))
    {
        return false;
    }
    let Ok(rw_ids) = identities(readwrite_paths) else {
        return false;
    };
    target_ids
        .iter()
        .any(|id| rw_ids.iter().any(|grant| identity_within(id, grant)))
}

/// Validate a user's `SSH_AUTH_SOCK` path before exposing that single socket
/// file inside a sandboxed shell. Only an existing Unix socket owned by the
/// current user outside denied paths, Agena private storage, and reserved
/// sandbox temporary directories is accepted.
#[cfg(unix)]
pub(super) fn safe_ssh_auth_sock_paths(
    sock: &Path,
    policy: &SandboxPolicy,
    temporary_root: &Path,
) -> Option<Vec<PathBuf>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    if !sock.is_absolute() || sock.as_os_str().is_empty() {
        return None;
    }
    let metadata = std::fs::metadata(sock).ok()?;
    if !metadata.file_type().is_socket() {
        return None;
    }
    // SAFETY: geteuid has no preconditions.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let canonical = sock.canonicalize().ok()?;
    let denied = identities(&policy.denied_paths).ok()?;
    let private_storage = identities(&policy.private_storage_roots).ok()?;
    for candidate in [sock, canonical.as_path()] {
        if denied.iter().any(|root| identity_within(candidate, root))
            || private_storage
                .iter()
                .any(|root| identity_within(candidate, root))
        {
            return None;
        }
    }
    let shared_roots = shared_temporary_roots(temporary_root).ok()?;
    if shared_roots.iter().any(|root| {
        identity_within(root, &canonical)
            || identity_within(root, sock)
            || reserved_temporary_child(&canonical, root)
            || reserved_temporary_child(sock, root)
    }) {
        return None;
    }
    let mut paths = vec![sock.to_path_buf()];
    if canonical != sock {
        paths.push(canonical);
    }
    Some(paths)
}

#[cfg(target_os = "linux")]
pub(super) struct SystemdUserAccess {
    /// Host `XDG_RUNTIME_DIR` when authorized and readable/writable.
    pub host_runtime_dir: Option<PathBuf>,
    /// Whether `host_runtime_dir` is writable in the sandbox policy (so
    /// `XDG_RUNTIME_DIR` should stay pointed at it rather than scratch/run).
    pub runtime_dir_writable: bool,
    /// User-owned bus socket path (`<runtime_dir>/bus` or explicit D-Bus socket).
    pub bus_socket: Option<PathBuf>,
    /// User-owned `<runtime_dir>/systemd` directory, when present and authorized.
    pub systemd_dir: Option<PathBuf>,
    /// User-owned `<runtime_dir>/gnupg` directory, when present and authorized.
    pub gnupg_dir: Option<PathBuf>,
    /// Additional read-only mount paths (sockets + `/run/systemd/system` + user journals).
    pub readonly_paths: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
fn parse_dbus_unix_path(address: &str) -> Option<PathBuf> {
    let rest = address.strip_prefix("unix:")?;
    for part in rest.split(',') {
        if let Some(path) = part.strip_prefix("path=")
            && !path.is_empty()
        {
            return Some(PathBuf::from(path));
        }
    }
    None
}

/// Inspect the host user runtime directory and D-Bus session bus address so
/// user-level `systemd --user` / `systemctl --user` / `systemd-run --user`
/// works inside Linux Bubblewrap whenever the sandbox filesystem policy
/// authorizes reading or writing those paths.
#[cfg(target_os = "linux")]
pub(super) fn safe_systemd_user_access(
    environment: &HashMap<String, String>,
    policy: &SandboxPolicy,
    readonly_paths: &[PathBuf],
    readwrite_paths: &[PathBuf],
    temporary_root: &Path,
    host_home_readable: bool,
) -> SystemdUserAccess {
    use std::os::unix::fs::MetadataExt;

    let mut access = SystemdUserAccess {
        host_runtime_dir: None,
        runtime_dir_writable: false,
        bus_socket: None,
        systemd_dir: None,
        gnupg_dir: None,
        readonly_paths: Vec::new(),
    };

    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    let denied = identities(&policy.denied_paths).unwrap_or_default();
    let is_denied = |path: &Path| {
        let canonical = path.canonicalize().ok();
        denied.iter().any(|root| {
            identity_within(path, root)
                || canonical
                    .as_deref()
                    .is_some_and(|resolved| identity_within(resolved, root))
        })
    };
    let is_authorized = |path: &Path| {
        !is_denied(path)
            && (host_home_readable
                || path_is_readable(path, readonly_paths, readwrite_paths, &policy.denied_paths))
    };

    let candidate_runtime_dir = environment
        .get("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let fallback = PathBuf::from(format!("/run/user/{euid}"));
            fallback.is_dir().then_some(fallback)
        });

    let mut authorized = false;
    if let Some(dir) = candidate_runtime_dir
        && dir.is_absolute()
        && let Ok(meta) = std::fs::metadata(&dir)
        && meta.is_dir()
        && meta.uid() == euid
        && !is_denied(&dir)
    {
        let dir_authorized = is_authorized(&dir);
        access.runtime_dir_writable = path_is_writable(&dir, readwrite_paths, &policy.denied_paths);
        let bus = dir.join("bus");
        if (dir_authorized || is_authorized(&bus))
            && let Some(paths) = safe_ssh_auth_sock_paths(&bus, policy, temporary_root)
        {
            authorized = true;
            access.bus_socket = Some(bus);
            access.readonly_paths.extend(paths);
        }
        let systemd_dir = dir.join("systemd");
        if let Ok(smeta) = std::fs::metadata(&systemd_dir)
            && smeta.is_dir()
            && smeta.uid() == euid
            && (dir_authorized || is_authorized(&systemd_dir))
            && !is_denied(&systemd_dir)
        {
            let private_sock = systemd_dir.join("private");
            if let Some(paths) = safe_ssh_auth_sock_paths(&private_sock, policy, temporary_root) {
                authorized = true;
                access.systemd_dir = Some(systemd_dir);
                access.readonly_paths.extend(paths);
            }
        }
        let gnupg_dir = dir.join("gnupg");
        if let Ok(gmeta) = std::fs::metadata(&gnupg_dir)
            && gmeta.is_dir()
            && gmeta.uid() == euid
            && (dir_authorized || is_authorized(&gnupg_dir))
            && !is_denied(&gnupg_dir)
        {
            let mut found_gnupg_socket = false;
            for name in [
                "S.gpg-agent",
                "S.gpg-agent.extra",
                "S.gpg-agent.browser",
                "S.gpg-agent.ssh",
                "S.keyboxd",
                "S.dirmngr",
            ] {
                let sock = gnupg_dir.join(name);
                if let Some(paths) = safe_ssh_auth_sock_paths(&sock, policy, temporary_root) {
                    found_gnupg_socket = true;
                    access.readonly_paths.extend(paths);
                }
            }
            if found_gnupg_socket {
                access.gnupg_dir = Some(gnupg_dir);
            }
        }
        if authorized || access.gnupg_dir.is_some() {
            access.host_runtime_dir = Some(dir);
        }
    }

    if let Some(addr) = environment.get("DBUS_SESSION_BUS_ADDRESS")
        && let Some(sock) = parse_dbus_unix_path(addr)
        && is_authorized(&sock)
        && let Some(paths) = safe_ssh_auth_sock_paths(&sock, policy, temporary_root)
    {
        authorized = true;
        if access.bus_socket.is_none() {
            access.bus_socket = Some(sock);
        }
        access.readonly_paths.extend(paths);
    }

    // `systemctl --user` checks `sd_booted()` via `lstat("/run/systemd/system")`,
    // and `journalctl --user` / `systemctl --user status` read user journal files
    // (protected by per-user ACLs) under `/var/log/journal` and `/run/log/journal`.
    if authorized && (access.bus_socket.is_some() || access.systemd_dir.is_some()) {
        for system_dir in [
            Path::new("/run/systemd/system"),
            Path::new("/var/log/journal"),
            Path::new("/run/log/journal"),
        ] {
            if system_dir.is_dir() && !is_denied(system_dir) {
                access.readonly_paths.push(system_dir.to_path_buf());
            }
        }
    }

    access
}

/// Standard read-only Linux toolchain and CPU/NUMA topology directories that
/// `mxc-sdk`'s minimal Bubblewrap baseline omits (`/usr/include` for C/C++
/// headers, `/usr/local/*` for locally installed tools/libraries, and
/// `/sys/devices/system/{cpu,node}` for `lscpu`/`hwloc`/OpenMP topology).
/// Every path is strictly read-only and skipped when absent or covered by
/// `policy.denied_paths` or `policy.private_storage_roots`.
#[cfg(target_os = "linux")]
pub(super) fn safe_linux_system_runtime_paths(policy: &SandboxPolicy) -> Vec<PathBuf> {
    let denied = identities(&policy.denied_paths).unwrap_or_default();
    let private_storage = identities(&policy.private_storage_roots).unwrap_or_default();
    let blocked = |path: &Path| {
        let canonical = path.canonicalize().ok();
        denied.iter().chain(private_storage.iter()).any(|root| {
            identity_within(path, root)
                || canonical
                    .as_deref()
                    .is_some_and(|resolved| identity_within(resolved, root))
        })
    };

    const CANDIDATES: &[&str] = &[
        "/usr/include",
        "/usr/local/bin",
        "/usr/local/sbin",
        "/usr/local/lib",
        "/usr/local/lib64",
        "/usr/local/include",
        "/usr/local/share",
        "/opt",
        "/var/lib/dpkg",
        "/var/lib/apt/lists",
        "/var/lib/rpm",
        "/var/lib/pacman",
        "/var/cache/fontconfig",
        "/sys/devices/system/cpu",
        "/sys/devices/system/node",
        "/sys/fs/cgroup",
    ];
    CANDIDATES
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.is_dir() && !blocked(path))
        .collect()
}

/// When the workload uses a private scratch `HOME` (for example under
/// `external: deny`), project any explicitly authorized descendants of the
/// host's `$HOME` / `$XDG_CONFIG_HOME` (such as `~/.gitconfig` or
/// `~/.config/gh`) into the private scratch directories as symlinks so tools
/// reading relative to `$HOME` / `$XDG_CONFIG_HOME` honor the user's grants.
pub(super) fn link_authorized_home_paths(
    scratch_home: &Path,
    scratch_config: &Path,
    host: &HostRuntimeContext,
    readonly_paths: &[PathBuf],
    readwrite_paths: &[PathBuf],
    denied_paths: &[PathBuf],
) {
    let Some(host_home) = host
        .resolved_home()
        .and_then(|home| home.canonicalize().ok())
    else {
        return;
    };
    let host_xdg_config = host
        .resolved_xdg_config_home()
        .and_then(|dir| dir.canonicalize().ok());
    let denied_ids = identities(denied_paths).unwrap_or_default();
    for grant in readonly_paths.iter().chain(readwrite_paths) {
        let Ok(canonical) = grant.canonicalize() else {
            continue;
        };
        if denied_ids
            .iter()
            .any(|denied| identity_within(&canonical, denied))
        {
            continue;
        }
        if canonical != host_home
            && let Ok(rel) = canonical.strip_prefix(&host_home)
            && !rel.as_os_str().is_empty()
        {
            create_projected_symlink(&scratch_home.join(rel), &canonical);
        }
        if let Some(xdg_config) = &host_xdg_config
            && canonical != *xdg_config
            && let Ok(rel) = canonical.strip_prefix(xdg_config)
            && !rel.as_os_str().is_empty()
        {
            create_projected_symlink(&scratch_config.join(rel), &canonical);
        }
    }
}

fn create_projected_symlink(link: &Path, target: &Path) {
    if link.exists() || link.symlink_metadata().is_ok() {
        return;
    }
    if let Some(parent) = link.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        if target.is_dir() {
            let _ = std::os::windows::fs::symlink_dir(target, link);
        } else {
            let _ = std::os::windows::fs::symlink_file(target, link);
        }
    }
}

struct RuntimeFilter {
    denied: Vec<PathBuf>,
    private_storage: Vec<PathBuf>,
    approved_explicit: Vec<PathBuf>,
    readwrite: Vec<PathBuf>,
    shared_temp_roots: Vec<PathBuf>,
    owned_private_temp: Vec<PathBuf>,
    forbidden_broad_roots: Vec<PathBuf>,
    host_home: Option<PathBuf>,
}

enum CandidateAccess {
    /// Safe to mount read-only (with canonical identity).
    MountReadOnly(PathBuf),
    /// Already covered by an authorized `readwrite_paths` entry; do not add a
    /// conflicting read-only mount, while still allowing read-only cache links
    /// or discovery env vars to point here.
    AlreadyWritable(PathBuf),
    /// Must be skipped (denied, private storage, broad root, temp, or unreadable).
    Skip,
}

impl RuntimeFilter {
    fn new(
        policy: &SandboxPolicy,
        temporary_root: &Path,
        host: &HostRuntimeContext,
    ) -> io::Result<Self> {
        let denied = identities(&policy.denied_paths)?;
        let private_storage = identities(&policy.private_storage_roots)?;
        let mut approved_explicit = identities(&policy.readonly_paths)?;
        let readwrite = identities(&policy.readwrite_paths)?;
        approved_explicit.extend(readwrite.iter().cloned());
        let shared_temp_roots = shared_temporary_roots(temporary_root)?;
        let mut owned_private_temp = Vec::new();
        for path in &policy.private_paths {
            if let Ok(canonical) = path.canonicalize() {
                owned_private_temp.push(canonical);
            }
        }
        let mut forbidden_broad_roots = vec![PathBuf::from("/")];
        #[cfg(unix)]
        forbidden_broad_roots.extend(
            [
                "/home", "/Users", "/root", "/etc", "/var", "/proc", "/sys", "/dev", "/run",
            ]
            .map(PathBuf::from),
        );
        let host_home = host
            .resolved_home()
            .and_then(|home| policy_path_identity(&home).ok().or(Some(home)));
        if let Some(home) = &host_home {
            forbidden_broad_roots.push(home.clone());
        }
        let forbidden_broad_roots = identities(&forbidden_broad_roots)?;
        Ok(Self {
            denied,
            private_storage,
            approved_explicit,
            readwrite,
            shared_temp_roots,
            owned_private_temp,
            forbidden_broad_roots,
            host_home,
        })
    }

    fn is_denied_entry(&self, path: &Path) -> bool {
        if self.denied.is_empty() {
            return false;
        }
        let Ok(identity) = policy_path_identity(path) else {
            return true;
        };
        self.denied
            .iter()
            .any(|denied| identity_within(&identity, denied) || identity_within(path, denied))
    }

    fn classify(&self, candidate: &Path) -> io::Result<CandidateAccess> {
        if !candidate.is_absolute()
            || candidate.as_os_str().is_empty()
            || candidate.to_str().is_none()
        {
            return Ok(CandidateAccess::Skip);
        }
        if !host_access::can_delegate(candidate, false)? {
            return Ok(CandidateAccess::Skip);
        }
        let Ok(canonical) = policy_path_identity(candidate) else {
            return Ok(CandidateAccess::Skip);
        };
        if canonical.to_str().is_none() || !host_access::can_delegate(&canonical, false)? {
            return Ok(CandidateAccess::Skip);
        }
        let spellings = identities(&[candidate.to_path_buf(), canonical.clone()])?;
        let mut covered_by_readwrite = true;
        let mut overlaps_readwrite = false;
        for spelling in &spellings {
            if spelling.parent().is_none() {
                return Ok(CandidateAccess::Skip);
            }
            if self
                .forbidden_broad_roots
                .iter()
                .any(|broad| identity_within(spelling, broad) && identity_within(broad, spelling))
            {
                return Ok(CandidateAccess::Skip);
            }
            // Reject covering any shared temporary root or entering another
            // task's reserved temporary directory.
            if self
                .shared_temp_roots
                .iter()
                .any(|root| identity_within(root, spelling))
            {
                return Ok(CandidateAccess::Skip);
            }
            let reserved = self
                .shared_temp_roots
                .iter()
                .any(|root| reserved_temporary_child(spelling, root));
            if reserved
                && !self
                    .owned_private_temp
                    .iter()
                    .any(|owned| identity_within(spelling, owned))
            {
                return Ok(CandidateAccess::Skip);
            }
            // Explicit policy denials always win.
            if self
                .denied
                .iter()
                .any(|denied| identity_within(spelling, denied))
            {
                return Ok(CandidateAccess::Skip);
            }
            // Never overlap Agena private storage unless explicitly approved.
            let overlaps_private = self
                .private_storage
                .iter()
                .any(|root| identity_within(spelling, root) || identity_within(root, spelling));
            if overlaps_private
                && !self
                    .approved_explicit
                    .iter()
                    .any(|root| identity_within(spelling, root))
            {
                return Ok(CandidateAccess::Skip);
            }
            let within_rw = self
                .readwrite
                .iter()
                .any(|rw| identity_within(spelling, rw));
            let contains_rw = self
                .readwrite
                .iter()
                .any(|rw| identity_within(rw, spelling));
            if !within_rw {
                covered_by_readwrite = false;
            }
            if within_rw || contains_rw {
                overlaps_readwrite = true;
            }
        }
        if covered_by_readwrite && !self.readwrite.is_empty() {
            return Ok(CandidateAccess::AlreadyWritable(canonical));
        }
        if overlaps_readwrite {
            return Ok(CandidateAccess::Skip);
        }
        Ok(CandidateAccess::MountReadOnly(canonical))
    }

    fn is_safe_readonly(&self, candidate: &Path) -> io::Result<Option<PathBuf>> {
        match self.classify(candidate)? {
            CandidateAccess::MountReadOnly(canonical) => Ok(Some(canonical)),
            CandidateAccess::AlreadyWritable(_) | CandidateAccess::Skip => Ok(None),
        }
    }

    fn is_home_dir(&self, path: &Path) -> bool {
        let Some(home) = &self.host_home else {
            return false;
        };
        let Ok(id) = policy_path_identity(path) else {
            return false;
        };
        identity_within(&id, home) && identity_within(home, &id)
    }

    fn is_home_local_dir(&self, path: &Path) -> bool {
        if is_user_local_prefix(path) {
            return true;
        }
        let Some(home) = &self.host_home else {
            return false;
        };
        let local = home.join(".local");
        let Ok(id) = policy_path_identity(path) else {
            return false;
        };
        let Ok(local_id) = policy_path_identity(&local) else {
            return false;
        };
        identity_within(&id, &local_id) && identity_within(&local_id, &id)
    }
}

struct Collector {
    filter: RuntimeFilter,
    paths: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    cargo_cache_links: Vec<(&'static str, PathBuf)>,
    extra_env: Vec<(String, String)>,
}

impl Collector {
    fn new(filter: RuntimeFilter) -> Self {
        Self {
            filter,
            paths: Vec::new(),
            seen: HashSet::new(),
            cargo_cache_links: Vec::new(),
            extra_env: Vec::new(),
        }
    }

    fn at_budget(&self) -> bool {
        self.paths.len() >= MAX_AUTO_RUNTIME_MOUNTS
    }

    fn push_raw(&mut self, path: PathBuf) {
        if !self.at_budget() && self.seen.insert(path.clone()) {
            self.paths.push(path);
        }
    }

    fn add_path_and_alias(&mut self, candidate: &Path) -> io::Result<Option<PathBuf>> {
        if self.at_budget() {
            return Ok(None);
        }
        let Some(canonical) = self.filter.is_safe_readonly(candidate)? else {
            return Ok(None);
        };
        self.push_raw(candidate.to_path_buf());
        if canonical != candidate {
            self.push_raw(canonical.clone());
        }
        Ok(Some(canonical))
    }

    fn add_canonical_only(&mut self, candidate: &Path) -> io::Result<Option<PathBuf>> {
        if self.at_budget() {
            return Ok(None);
        }
        let Some(canonical) = self.filter.is_safe_readonly(candidate)? else {
            return Ok(None);
        };
        self.push_raw(canonical.clone());
        Ok(Some(canonical))
    }

    fn add_or_reuse_accessible(&mut self, candidate: &Path) -> io::Result<Option<PathBuf>> {
        match self.filter.classify(candidate)? {
            CandidateAccess::MountReadOnly(canonical) => {
                if self.at_budget() {
                    return Ok(None);
                }
                self.push_raw(candidate.to_path_buf());
                if canonical != candidate {
                    self.push_raw(canonical.clone());
                }
                Ok(Some(canonical))
            }
            CandidateAccess::AlreadyWritable(canonical) => Ok(Some(canonical)),
            CandidateAccess::Skip => Ok(None),
        }
    }

    fn add_canonical_or_reuse_accessible(
        &mut self,
        candidate: &Path,
    ) -> io::Result<Option<PathBuf>> {
        match self.filter.classify(candidate)? {
            CandidateAccess::MountReadOnly(canonical) => {
                if self.at_budget() {
                    return Ok(None);
                }
                self.push_raw(canonical.clone());
                Ok(Some(canonical))
            }
            CandidateAccess::AlreadyWritable(canonical) => Ok(Some(canonical)),
            CandidateAccess::Skip => Ok(None),
        }
    }

    fn finish(mut self) -> DiscoveredRuntimes {
        self.paths = prune_redundant_children(self.paths);
        DiscoveredRuntimes {
            readonly_paths: self.paths,
            cargo_cache_links: self.cargo_cache_links,
            extra_env: self.extra_env,
        }
    }
}

fn bin_prefix(directory: &Path) -> Option<&Path> {
    let name = directory.file_name()?.to_str()?;
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "bin" | "sbin" | "scripts"
    ) {
        directory
            .parent()
            .filter(|parent| parent.parent().is_some())
    } else {
        None
    }
}

fn is_user_local_prefix(prefix: &Path) -> bool {
    prefix
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == ".local")
}

fn is_package_manager_prefix(prefix: &Path) -> bool {
    if is_system_runtime_directory(&prefix.join("bin")) {
        return true;
    }
    #[cfg(unix)]
    {
        // `/opt/<pkg>`, `/home/linuxbrew/.linuxbrew`, `/nix/store/<pkg>`
        if let Some(parent) = prefix.parent()
            && (parent == Path::new("/opt") || parent == Path::new("/nix/store"))
        {
            return true;
        }
        if prefix == Path::new("/home/linuxbrew/.linuxbrew") {
            return true;
        }
    }
    false
}

fn is_baseline_system_path(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        [
            "/bin",
            "/sbin",
            "/lib",
            "/lib32",
            "/lib64",
            "/libx32",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib",
            "/usr/lib32",
            "/usr/lib64",
            "/usr/libx32",
            "/usr/libexec",
            "/usr/share",
        ]
        .iter()
        .any(|root| path.starts_with(root))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

fn executable_exists_in(directory: &Path, name: &str) -> bool {
    if directory.join(name).is_file() {
        return true;
    }
    #[cfg(windows)]
    {
        for ext in ["exe", "cmd", "bat"] {
            if directory.join(format!("{name}.{ext}")).is_file() {
                return true;
            }
        }
    }
    false
}

fn add_jdk_prefix_paths(prefix: &Path, paths: &mut Vec<PathBuf>) {
    let lib = prefix.join("lib");
    let looks_like_jdk = lib.is_dir()
        && (prefix.join("release").is_file()
            || prefix.join("conf").is_dir()
            || prefix.join("jmods").is_dir());
    if !looks_like_jdk {
        return;
    }
    for child in ["lib", "conf", "release", "jmods", "include"] {
        let path = prefix.join(child);
        if path.exists() {
            paths.push(path);
        }
    }
}

fn add_prefix_runtimes(
    original_dir: &Path,
    canonical_dir: &Path,
    state: &mut Collector,
) -> io::Result<()> {
    for dir in [original_dir, canonical_dir] {
        let Some(prefix) = bin_prefix(dir) else {
            continue;
        };
        if state.filter.is_home_dir(prefix) {
            continue;
        }
        // Special handling for `$HOME/.local`: NEVER mount `.local/share` or
        // `.local/lib` wholesale; expose only Python user site-packages so
        // `pip install --user` scripts in `~/.local/bin` can run.
        if state.filter.is_home_local_dir(prefix) {
            add_python_site_packages(prefix, state)?;
            continue;
        }
        // System/package prefixes like `/opt/riscv`, `/nix/store/<pkg>`,
        // `/home/linuxbrew/.linuxbrew`.
        if is_package_manager_prefix(prefix) {
            let mut library_dirs = Vec::new();
            add_prefix_library_directories(prefix, &mut library_dirs);
            for path in library_dirs {
                let _ = state.add_path_and_alias(&path)?;
            }
            add_cross_sysroots(prefix, state)?;
            continue;
        }
        // Node.js prefix (nvm, fnm, n, volta image, standalone tarball).
        if executable_exists_in(dir, "node") {
            let node_modules = prefix.join("lib").join("node_modules");
            if node_modules.is_dir() {
                let _ = state.add_path_and_alias(&node_modules)?;
            }
            let include = prefix.join("include").join("node");
            if include.is_dir() {
                let _ = state.add_path_and_alias(&include)?;
            }
        }
        // Go installation prefix (`/usr/local/go`, `~/sdk/go*`, etc.).
        if executable_exists_in(dir, "go")
            && prefix.join("src").is_dir()
            && prefix.join("pkg").is_dir()
        {
            for child in ["src", "pkg", "lib"] {
                let path = prefix.join(child);
                if path.is_dir() {
                    let _ = state.add_path_and_alias(&path)?;
                }
            }
        }
        // JDK installation prefix.
        if executable_exists_in(dir, "java") {
            let mut jdk_paths = Vec::new();
            add_jdk_prefix_paths(prefix, &mut jdk_paths);
            for path in jdk_paths {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
        // Python virtual environment (`pyvenv.cfg`).
        if prefix.join("pyvenv.cfg").is_file() {
            add_venv_paths(prefix, state)?;
        }
        // Conda environment (`conda-meta`).
        if prefix.join("conda-meta").is_dir() {
            for child in ["lib", "include", "share", "conda-meta"] {
                let path = prefix.join(child);
                if path.is_dir() {
                    let _ = state.add_path_and_alias(&path)?;
                }
            }
        }
    }
    Ok(())
}

/// Cross-compiler prefixes under `/opt/<toolchain>` (such as `/opt/riscv`) often
/// keep their target sysroot in `/opt/<toolchain>/<target-triple>/{lib,include}`.
fn add_cross_sysroots(prefix: &Path, state: &mut Collector) -> io::Result<()> {
    let entries = match std::fs::read_dir(prefix) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("lib").is_dir() && path.join("include").is_dir() {
            let _ = state.add_path_and_alias(&path)?;
        }
    }
    Ok(())
}

fn add_python_site_packages(prefix: &Path, state: &mut Collector) -> io::Result<()> {
    for lib_name in ["lib", "lib64"] {
        let lib_dir = prefix.join(lib_name);
        let Ok(entries) = std::fs::read_dir(&lib_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let Some(version) = name.strip_prefix("python") else {
                continue;
            };
            if !version.is_empty() && version.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
                let site_packages = path.join("site-packages");
                if site_packages.is_dir() {
                    let _ = state.add_path_and_alias(&site_packages)?;
                }
            }
        }
    }
    Ok(())
}

fn add_venv_paths(prefix: &Path, state: &mut Collector) -> io::Result<()> {
    let cfg = prefix.join("pyvenv.cfg");
    if cfg.is_file() {
        let _ = state.add_path_and_alias(&cfg)?;
    }
    for bin_name in ["bin", "Scripts"] {
        let bin_dir = prefix.join(bin_name);
        if bin_dir.is_dir() {
            let _ = state.add_path_and_alias(&bin_dir)?;
        }
    }
    for lib_name in ["lib", "lib64"] {
        let lib_dir = prefix.join(lib_name);
        let Ok(entries) = std::fs::read_dir(&lib_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let Some(version) = name.strip_prefix("python") else {
                continue;
            };
            if !version.is_empty()
                && version.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
                && path.is_dir()
                && (path.join("os.py").is_file() || path.join("site-packages").is_dir())
            {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
    }
    #[cfg(windows)]
    {
        let lib = prefix.join("Lib");
        if lib.is_dir() {
            let _ = state.add_path_and_alias(&lib)?;
        }
    }
    Ok(())
}

fn add_environment_runtimes(
    environment: &HashMap<String, String>,
    host: &HostRuntimeContext,
    mounted_path_dirs: &[(PathBuf, PathBuf)],
    state: &mut Collector,
) -> io::Result<()> {
    let env_path = |name: &str| {
        environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| PathBuf::from(value))
            .filter(|path| path.is_absolute() && path.is_dir())
    };
    let path_under = |root: &Path| {
        let Ok(root_id) = policy_path_identity(root) else {
            return false;
        };
        mounted_path_dirs.iter().any(|(orig, canon)| {
            identity_within(orig, &root_id) || identity_within(canon, &root_id)
        })
    };

    if let Some(java_home) = env_path("JAVA_HOME")
        && (executable_exists_in(&java_home.join("bin"), "java")
            || java_home.join("release").is_file())
    {
        let _ = state.add_path_and_alias(&java_home)?;
    }
    if let Some(goroot) = env_path("GOROOT")
        && (executable_exists_in(&goroot.join("bin"), "go")
            || (goroot.join("src").is_dir() && goroot.join("pkg").is_dir()))
    {
        let _ = state.add_path_and_alias(&goroot)?;
    }
    if let Some(dotnet_root) = env_path("DOTNET_ROOT")
        && (executable_exists_in(&dotnet_root, "dotnet") || dotnet_root.join("shared").is_dir())
    {
        let _ = state.add_path_and_alias(&dotnet_root)?;
    }

    // Version managers whose shims in PATH dispatch into a sibling store.
    let volta_home =
        env_path("VOLTA_HOME").or_else(|| host.resolved_home().map(|home| home.join(".volta")));
    if let Some(volta) = volta_home
        && volta.is_dir()
        && (env_path("VOLTA_HOME").is_some() || path_under(&volta))
    {
        for child in ["tools", "default.json", "bin"] {
            let path = volta.join(child);
            if path.exists() {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
    }

    let pyenv_root =
        env_path("PYENV_ROOT").or_else(|| host.resolved_home().map(|home| home.join(".pyenv")));
    if let Some(pyenv) = pyenv_root
        && pyenv.is_dir()
        && (env_path("PYENV_ROOT").is_some() || path_under(&pyenv))
    {
        for child in ["versions", "version", "libexec", "shims", "bin"] {
            let path = pyenv.join(child);
            if path.exists() {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
    }

    let asdf_dir = env_path("ASDF_DATA_DIR")
        .or_else(|| env_path("ASDF_DIR"))
        .or_else(|| host.resolved_home().map(|home| home.join(".asdf")));
    if let Some(asdf) = asdf_dir
        && asdf.is_dir()
        && (env_path("ASDF_DATA_DIR").is_some()
            || env_path("ASDF_DIR").is_some()
            || path_under(&asdf))
    {
        for child in ["installs", "shims", "lib", "bin"] {
            let path = asdf.join(child);
            if path.exists() {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
    }

    let mise_dir = env_path("MISE_DATA_DIR")
        .or_else(|| host.resolved_xdg_data_home().map(|data| data.join("mise")));
    if let Some(mise) = mise_dir
        && mise.is_dir()
        && (env_path("MISE_DATA_DIR").is_some() || path_under(&mise))
    {
        for child in ["installs", "shims"] {
            let path = mise.join(child);
            if path.exists() {
                let _ = state.add_path_and_alias(&path)?;
            }
        }
    }

    Ok(())
}

fn resolve_uv_python_dir(
    environment: &HashMap<String, String>,
    host: &HostRuntimeContext,
    has_uv_bin: bool,
) -> Option<PathBuf> {
    if let Some(explicit) = environment
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("UV_PYTHON_INSTALL_DIR"))
        .map(|(_, value)| PathBuf::from(value))
        .filter(|path| path.is_absolute() && path.is_dir())
    {
        return Some(explicit);
    }
    if !has_uv_bin {
        return None;
    }
    let candidate = host.resolved_xdg_data_home()?.join("uv").join("python");
    candidate.is_dir().then_some(candidate)
}

fn add_directory_symlink_targets(
    original_dir: &Path,
    canonical_dir: &Path,
    state: &mut Collector,
) -> io::Result<()> {
    let entries = match std::fs::read_dir(canonical_dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.take(MAX_SYMLINK_SCAN_PER_DIR).flatten() {
        if state.at_budget() {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_symlink() {
            continue;
        }
        let link_path = entry.path();
        if state.filter.is_denied_entry(&link_path) {
            continue;
        }
        if original_dir != canonical_dir
            && state
                .filter
                .is_denied_entry(&original_dir.join(entry.file_name()))
        {
            continue;
        }
        let Ok(target) = link_path.canonicalize() else {
            continue;
        };
        if target.starts_with(canonical_dir)
            || target.starts_with(original_dir)
            || is_baseline_system_path(&target)
        {
            continue;
        }
        if !target.is_file() {
            continue;
        }
        // Preserve the normalized first-hop symlink destination alongside the
        // canonical file so MXC reconstructs intermediate symlinks (for example
        // `~/.local/bin/codex -> ~/.codex/.../current/bin/codex`).
        let first_hop = std::fs::read_link(&link_path)
            .ok()
            .and_then(|raw| resolve_link_hop(canonical_dir, &raw))
            .filter(|hop| hop != &target);
        // If a CLI symlink points inside a `node_modules` tree (for example
        // `npm -> ../lib/node_modules/npm/bin/npm-cli.js` or Bun global tools),
        // mount that `node_modules` tree read-only so JS module resolution works.
        if let Some(node_modules) = first_hop
            .as_deref()
            .and_then(enclosing_node_modules)
            .or_else(|| enclosing_node_modules(&target))
        {
            let _ = state.add_path_and_alias(node_modules)?;
            continue;
        }
        // If a CLI symlink points inside a Python virtualenv (`pipx` / `uv tool`),
        // mount its virtualenv runtime rather than only the single script.
        if let Some(venv) = enclosing_venv(&target) {
            add_venv_paths(venv, state)?;
            if let Some(hop) = first_hop.as_deref() {
                let _ = state.add_path_and_alias(hop)?;
            }
            continue;
        }
        // Otherwise expose only the exact resolved binary file (plus its
        // intermediate symlink spelling when multi-hop) — never its arbitrary
        // parent directory (which may hold unrelated data or repos).
        if let Some(hop) = first_hop.as_deref() {
            let _ = state.add_path_and_alias(hop)?;
        } else {
            let _ = state.add_canonical_only(&target)?;
        }
    }
    Ok(())
}

fn resolve_link_hop(base_dir: &Path, raw_target: &Path) -> Option<PathBuf> {
    let joined = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        base_dir.join(raw_target)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.is_absolute().then_some(normalized)
}

fn enclosing_node_modules(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|ancestor| ancestor.file_name().and_then(OsStr::to_str) == Some("node_modules"))
}

fn enclosing_venv(target: &Path) -> Option<&Path> {
    let bin_dir = target.parent()?;
    let prefix = bin_prefix(bin_dir)?;
    prefix.join("pyvenv.cfg").is_file().then_some(prefix)
}

/// Remove redundant descendants already covered by a parent directory in `paths`.
fn prune_redundant_children(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort_by_key(|path| (path.components().count(), path.clone()));
    paths.dedup();
    let mut kept: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for path in paths {
        let covered = kept
            .iter()
            .any(|parent| parent.is_dir() && identity_within(&path, parent));
        if !covered {
            kept.push(path);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_user_path_tool_directories_without_exposing_home_or_local_share() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().canonicalize().unwrap();
        let cargo_bin = home.join(".cargo/bin");
        let cargo_registry = home.join(".cargo/registry/src");
        let cargo_git = home.join(".cargo/git/checkouts");
        let cargo_creds = home.join(".cargo/credentials.toml");
        let bun_bin = home.join(".bun/bin");
        let local_bin = home.join(".local/bin");
        let local_share_agena = home.join(".local/share/agena/secrets");
        let uv_python = home.join(".local/share/uv/python/cpython-3.12");
        let uv_creds = home.join(".local/share/uv/credentials");
        let node_prefix = home.join(".nvm/versions/node/v24.12.0");
        let node_bin = node_prefix.join("bin");
        let node_modules = node_prefix.join("lib/node_modules/npm/bin");
        for dir in [
            &cargo_bin,
            &cargo_registry,
            &cargo_git,
            &bun_bin,
            &local_bin,
            &local_share_agena,
            &uv_python,
            &uv_creds,
            &node_bin,
            &node_modules,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(cargo_bin.join("cargo"), b"#!/bin/sh\n").unwrap();
        std::fs::write(&cargo_creds, b"token = \"secret\"\n").unwrap();
        std::fs::write(bun_bin.join("bun"), b"#!/bin/sh\n").unwrap();
        std::fs::write(local_bin.join("uv"), b"#!/bin/sh\n").unwrap();
        std::fs::write(local_share_agena.join("api.key"), b"secret").unwrap();
        std::fs::write(uv_creds.join("netrc"), b"secret").unwrap();
        std::fs::write(node_bin.join("node"), b"#!/bin/sh\n").unwrap();
        let npm_cli = node_modules.join("npm-cli.js");
        std::fs::write(&npm_cli, b"console.log('npm')").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&npm_cli, node_bin.join("npm")).unwrap();

        let path_env = std::env::join_paths([
            home.clone(), // $HOME itself must be skipped
            cargo_bin.clone(),
            bun_bin.clone(),
            local_bin.clone(),
            node_bin.clone(),
            home.join("does-not-exist/bin"),
        ])
        .unwrap()
        .into_string()
        .unwrap();
        let env = HashMap::from([("PATH".to_owned(), path_env)]);
        let host = HostRuntimeContext {
            home: Some(home.clone()),
            cargo_home: Some(home.join(".cargo")),
            xdg_config_home: Some(home.join(".config")),
            xdg_data_home: Some(home.join(".local/share")),
        };
        let policy = SandboxPolicy {
            inherit_path_runtimes: true,
            ..Default::default()
        };
        let discovered =
            discover_path_runtimes(&policy, &capture_temporary_root().unwrap(), &env, &host)
                .unwrap();

        assert!(discovered.readonly_paths.contains(&cargo_bin));
        assert!(discovered.readonly_paths.contains(&bun_bin));
        assert!(discovered.readonly_paths.contains(&local_bin));
        assert!(discovered.readonly_paths.contains(&node_bin));
        assert!(
            discovered
                .readonly_paths
                .contains(&node_prefix.join("lib/node_modules"))
        );
        assert!(
            discovered
                .readonly_paths
                .contains(&home.join(".cargo/registry"))
        );
        assert!(discovered.readonly_paths.contains(&home.join(".cargo/git")));
        assert!(
            discovered
                .readonly_paths
                .contains(&home.join(".local/share/uv/python"))
        );
        assert!(
            discovered
                .extra_env
                .iter()
                .any(|(k, v)| k == "UV_PYTHON_INSTALL_DIR"
                    && Path::new(v) == home.join(".local/share/uv/python"))
        );

        // Critical security invariants:
        assert!(!discovered.readonly_paths.contains(&home));
        assert!(
            !discovered
                .readonly_paths
                .iter()
                .any(|p| identity_within(&cargo_creds, p))
        );
        assert!(
            !discovered
                .readonly_paths
                .iter()
                .any(|p| identity_within(&local_share_agena, p))
        );
        assert!(
            !discovered
                .readonly_paths
                .iter()
                .any(|p| identity_within(&uv_creds, p))
        );
    }

    #[test]
    fn skips_denied_private_storage_and_readwrite_path_entries_without_failing() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let allowed_bin = root.join("tools/bin");
        let denied_bin = root.join("denied/bin");
        let private_bin = root.join("agena-data/secrets/bin");
        let workspace = root.join("workspace");
        let workspace_bin = workspace.join("node_modules/.bin");
        for dir in [&allowed_bin, &denied_bin, &private_bin, &workspace_bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let path_env = std::env::join_paths([
            allowed_bin.clone(),
            denied_bin.clone(),
            private_bin.clone(),
            workspace_bin.clone(),
        ])
        .unwrap()
        .into_string()
        .unwrap();
        let env = HashMap::from([("PATH".to_owned(), path_env)]);
        let host = HostRuntimeContext {
            home: Some(root.clone()),
            cargo_home: None,
            xdg_config_home: None,
            xdg_data_home: None,
        };
        let policy = SandboxPolicy {
            inherit_path_runtimes: true,
            denied_paths: vec![root.join("denied")],
            private_storage_roots: vec![root.join("agena-data/secrets")],
            readwrite_paths: vec![workspace.clone()],
            ..Default::default()
        };
        let discovered =
            discover_path_runtimes(&policy, &capture_temporary_root().unwrap(), &env, &host)
                .unwrap();

        assert!(discovered.readonly_paths.contains(&allowed_bin));
        assert!(!discovered.readonly_paths.contains(&denied_bin));
        assert!(!discovered.readonly_paths.contains(&private_bin));
        // Must NOT downgrade workspace's writable subdir to readonly!
        assert!(!discovered.readonly_paths.contains(&workspace_bin));
    }

    #[cfg(unix)]
    #[test]
    fn external_symlink_in_path_mounts_only_target_file_not_parent_repo() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let local_bin = root.join(".local/bin");
        let repo_assets = root.join("secret-repo/assets");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&repo_assets).unwrap();
        let tool = repo_assets.join("my-tool");
        let sibling_secret = repo_assets.join("secret.txt");
        std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
        std::fs::write(&sibling_secret, b"top-secret").unwrap();
        std::os::unix::fs::symlink(&tool, local_bin.join("my-tool")).unwrap();

        let env = HashMap::from([("PATH".to_owned(), local_bin.display().to_string())]);
        let host = HostRuntimeContext {
            home: Some(root.clone()),
            cargo_home: None,
            xdg_config_home: None,
            xdg_data_home: None,
        };
        let policy = SandboxPolicy {
            inherit_path_runtimes: true,
            ..Default::default()
        };
        let discovered =
            discover_path_runtimes(&policy, &capture_temporary_root().unwrap(), &env, &host)
                .unwrap();

        assert!(discovered.readonly_paths.contains(&local_bin));
        assert!(discovered.readonly_paths.contains(&tool));
        assert!(
            !discovered
                .readonly_paths
                .iter()
                .any(|p| identity_within(&sibling_secret, p))
        );
    }

    #[cfg(unix)]
    #[test]
    fn multi_hop_symlink_retains_intermediate_alias_for_mxc_reconstruction() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let local_bin = root.join(".local/bin");
        let release_bin = root.join(".tool/releases/1.0/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&release_bin).unwrap();
        let binary = release_bin.join("demo");
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        let current = root.join(".tool/current");
        std::os::unix::fs::symlink(root.join(".tool/releases/1.0"), &current).unwrap();
        let hop = current.join("bin/demo");
        std::os::unix::fs::symlink(&hop, local_bin.join("demo")).unwrap();

        let env = HashMap::from([("PATH".to_owned(), local_bin.display().to_string())]);
        let host = HostRuntimeContext {
            home: Some(root.clone()),
            cargo_home: None,
            xdg_config_home: None,
            xdg_data_home: None,
        };
        let policy = SandboxPolicy {
            inherit_path_runtimes: true,
            ..Default::default()
        };
        let discovered =
            discover_path_runtimes(&policy, &capture_temporary_root().unwrap(), &env, &host)
                .unwrap();

        assert!(discovered.readonly_paths.contains(&local_bin));
        assert!(discovered.readonly_paths.contains(&hop));
        assert!(discovered.readonly_paths.contains(&binary));
    }

    #[test]
    fn cargo_cache_links_work_even_when_external_is_already_writable() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let cargo_home = root.join(".cargo");
        let cargo_bin = cargo_home.join("bin");
        let cargo_registry = cargo_home.join("registry");
        std::fs::create_dir_all(&cargo_bin).unwrap();
        std::fs::create_dir_all(&cargo_registry).unwrap();
        std::fs::write(cargo_bin.join("cargo"), b"#!/bin/sh\n").unwrap();

        let env = HashMap::from([("PATH".to_owned(), cargo_bin.display().to_string())]);
        let host = HostRuntimeContext {
            home: Some(root.clone()),
            cargo_home: Some(cargo_home.clone()),
            xdg_config_home: None,
            xdg_data_home: None,
        };
        // Simulate external: readwrite where cargo_registry is already writable,
        // while cargo_bin stays read-only (protected launcher/PATH boundary).
        let policy = SandboxPolicy {
            inherit_path_runtimes: true,
            readonly_paths: vec![cargo_bin.clone()],
            readwrite_paths: vec![cargo_registry.clone()],
            ..Default::default()
        };
        let discovered =
            discover_path_runtimes(&policy, &capture_temporary_root().unwrap(), &env, &host)
                .unwrap();

        assert!(!discovered.readonly_paths.contains(&cargo_registry));
        assert!(
            discovered
                .cargo_cache_links
                .iter()
                .any(|(name, target)| *name == "registry" && target == &cargo_registry)
        );
    }

    #[test]
    fn mxc_request_wires_path_runtimes_and_cargo_cache_only_when_opted_in() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let home = root.join("home");
        let cargo_bin = home.join(".cargo/bin");
        let cargo_registry = home.join(".cargo/registry");
        let cargo_creds = home.join(".cargo/credentials.toml");
        let bun_bin = home.join(".bun/bin");
        let scratch = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(&cargo_bin).unwrap();
        std::fs::create_dir_all(cargo_registry.join("index")).unwrap();
        std::fs::create_dir_all(&bun_bin).unwrap();
        std::fs::write(cargo_bin.join("cargo"), b"#!/bin/sh\n").unwrap();
        std::fs::write(&cargo_creds, b"secret").unwrap();
        std::fs::write(bun_bin.join("bun"), b"#!/bin/sh\n").unwrap();

        let path_env = std::env::join_paths([cargo_bin.clone(), bun_bin.clone()])
            .unwrap()
            .into_string()
            .unwrap();
        let environment = HashMap::from([("PATH".to_owned(), path_env)]);
        let host_runtime = HostRuntimeContext {
            home: Some(home.clone()),
            cargo_home: Some(home.join(".cargo")),
            xdg_config_home: Some(home.join(".config")),
            xdg_data_home: Some(home.join(".local/share")),
        };

        // Disabled by default for scoped workers:
        let worker_scratch = tempfile::tempdir().unwrap();
        let worker_payload = LauncherRequest {
            argv: vec![std::env::current_exe().unwrap().display().to_string()],
            cwd: root.clone(),
            temporary_root: capture_temporary_root().unwrap(),
            environment_keys: environment.keys().cloned().collect(),
            environment: environment.clone(),
            policy: SandboxPolicy::default(),
            host_runtime: host_runtime.clone(),
            host_home_readable: false,
            host_cargo_readable: false,
        };
        let worker_request = mxc_request(&worker_payload, worker_scratch.path()).unwrap();
        let worker_ro = worker_request.filesystem.unwrap().readonly_paths;
        assert!(!worker_ro.contains(&cargo_bin.display().to_string()));
        assert!(!worker_ro.contains(&bun_bin.display().to_string()));
        assert!(!worker_scratch.path().join("cargo/registry").exists());

        // Enabled for shells/LSPs:
        let shell_payload = LauncherRequest {
            argv: vec![std::env::current_exe().unwrap().display().to_string()],
            cwd: root.clone(),
            temporary_root: capture_temporary_root().unwrap(),
            environment_keys: environment.keys().cloned().collect(),
            environment,
            policy: SandboxPolicy {
                inherit_path_runtimes: true,
                ..Default::default()
            },
            host_runtime,
            host_home_readable: false,
            host_cargo_readable: false,
        };
        let shell_request = mxc_request(&shell_payload, scratch.path()).unwrap();
        let shell_ro = shell_request.filesystem.unwrap().readonly_paths;
        assert!(shell_ro.contains(&cargo_bin.display().to_string()));
        assert!(shell_ro.contains(&bun_bin.display().to_string()));
        assert!(shell_ro.contains(&cargo_registry.display().to_string()));
        assert!(
            !shell_ro
                .iter()
                .any(|p| identity_within(&cargo_creds, Path::new(p)))
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::read_link(scratch.path().join("cargo/registry/index")).unwrap(),
            cargo_registry.join("index")
        );
        assert!(scratch.path().join("cargo/registry/src").is_dir());
    }

    #[test]
    fn prefix_library_directories_include_homebrew_kegs_without_exposing_state_dirs() {
        let fixture = tempfile::tempdir().unwrap();
        let homebrew = fixture.path().join("homebrew");
        for child in ["lib", "share", "Cellar", "opt", "Frameworks", "etc", "var"] {
            std::fs::create_dir_all(homebrew.join(child)).unwrap();
        }
        let mut homebrew_paths = Vec::new();
        add_prefix_library_directories(&homebrew, &mut homebrew_paths);
        assert!(homebrew_paths.contains(&homebrew.join("lib")));
        assert!(homebrew_paths.contains(&homebrew.join("share")));
        assert!(homebrew_paths.contains(&homebrew.join("Cellar")));
        assert!(homebrew_paths.contains(&homebrew.join("opt")));
        assert!(homebrew_paths.contains(&homebrew.join("Frameworks")));
        assert!(!homebrew_paths.contains(&homebrew.join("etc")));
        assert!(!homebrew_paths.contains(&homebrew.join("var")));

        let plain = fixture.path().join("usr-local");
        for child in ["lib", "opt", "Frameworks", "etc"] {
            std::fs::create_dir_all(plain.join(child)).unwrap();
        }
        let mut plain_paths = Vec::new();
        add_prefix_library_directories(&plain, &mut plain_paths);
        assert!(plain_paths.contains(&plain.join("lib")));
        assert!(!plain_paths.contains(&plain.join("opt")));
        assert!(!plain_paths.contains(&plain.join("Frameworks")));
        assert!(!plain_paths.contains(&plain.join("etc")));
    }
}
