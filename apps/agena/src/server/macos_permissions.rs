//! A persistent macOS app identity for the installed launchd service.
//!
//! Linker/ad-hoc signatures identify one specific build by its cdhash. Replacing
//! that binary invalidates TCC's remembered grants (Apple TN3127). Keep one
//! signed supervisor bundle at `/Applications/Agena.app` (falling back to
//! `~/Applications/Agena.app` when `/Applications` is not writable), completely
//! outside both the program install directory and per-instance data directory,
//! and spawn the replaceable server as its child. Placing the app in
//! `/Applications` ensures macOS's root LaunchServices daemon (`lsd runAsRoot`)
//! and `tccd system` reliably index and display Agena in System Settings
//! (Device Control and Data Access / Accessibility, Full Disk Access, and
//! Screen Recording). Never exec the server, re-sign an existing host, or
//! invent a weaker designated requirement.

use std::{
    ffi::{CString, OsStr},
    fs,
    io::{BufRead as _, IsTerminal as _, Read as _, Write as _},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::macos_privacy_probe::{ARGUMENT, PermissionProbe, ProbeMode, REPORT_ARGUMENT};

pub(super) const BUNDLE_ID: &str = "com.agena.permission-host";
const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agena-permission-host"));
const APP_ICON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/AppIcon.icns"));
const HOST_DIR_OVERRIDE_ENV: &str = "AGENA_MACOS_PERMISSION_HOST_DIR";
const CODESIGN_IDENTITY_ENV: &str = "AGENA_MACOS_CODESIGN_IDENTITY";
const LSREGISTER_PATH: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
const SYSTEM_APPLICATIONS_DIR: &str = "/Applications";
const INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.agena.permission-host</string>
  <key>CFBundleName</key><string>Agena</string>
  <key>CFBundleDisplayName</key><string>Agena</string>
  <key>CFBundleExecutable</key><string>Agena</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleSignature</key><string>AGNA</string>
  <key>CFBundleVersion</key><string>2</string>
  <key>CFBundleShortVersionString</key><string>2.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSAccessibilityUsageDescription</key><string>Agena uses Device Control and Accessibility permissions for computer automation tools you authorize.</string>
  <key>NSAppleEventsUsageDescription</key><string>Agena uses Automation permissions to interact with macOS apps you authorize.</string>
  <key>NSScreenCaptureUsageDescription</key><string>Agena uses Screen Recording for computer tools you authorize.</string>
  <key>NSDesktopFolderUsageDescription</key><string>Agena accesses files in the workspaces you choose.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>Agena accesses files in the workspaces you choose.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>Agena accesses files in the workspaces you choose.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>Agena accesses your workspaces on external drives.</string>
  <key>NSNetworkVolumesUsageDescription</key><string>Agena accesses your workspaces on network drives.</string>
</dict></plist>
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnsureOutcome {
    Preserved,
    ReplacedLegacy,
    Created,
}

#[derive(Debug, Default, Deserialize)]
struct SavedPermissionReport {
    #[serde(default)]
    inspection: Option<String>,
    #[serde(default)]
    setup_completed: Option<bool>,
    #[serde(default)]
    setup_completed_cdhash: Option<String>,
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("cannot resolve the user home directory"))
}

fn host_dir_override() -> Option<PathBuf> {
    std::env::var_os(HOST_DIR_OVERRIDE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn is_dir_writable(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path is a valid NUL-terminated path string and access does not
    // mutate process or filesystem state.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn resolve_bundle_path(
    override_dir: Option<&Path>,
    system_applications: &Path,
    user_applications: &Path,
    system_applications_writable: bool,
) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.join("Agena.app");
    }
    let system_bundle = system_applications.join("Agena.app");
    if system_bundle.exists() {
        return system_bundle;
    }
    let user_bundle = user_applications.join("Agena.app");
    if user_bundle.exists() {
        return user_bundle;
    }
    if system_applications_writable {
        system_bundle
    } else {
        user_bundle
    }
}

pub(super) fn bundle_path() -> Result<PathBuf> {
    let override_dir = host_dir_override();
    let system_applications = Path::new(SYSTEM_APPLICATIONS_DIR);
    let user_applications = home_dir()?.join("Applications");
    Ok(resolve_bundle_path(
        override_dir.as_deref(),
        system_applications,
        &user_applications,
        is_dir_writable(system_applications),
    ))
}

fn app_support_dir() -> Result<PathBuf> {
    Ok(home_dir()?
        .join("Library")
        .join("Application Support")
        .join("Agena"))
}

fn report_path() -> Result<PathBuf> {
    if let Some(override_dir) = host_dir_override() {
        return Ok(override_dir.join("permissions.json"));
    }
    Ok(app_support_dir()?.join("permissions.json"))
}

fn legacy_bundle_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        agena_storage_layout::StorageLayout::current()
            .root()
            .join("macos")
            .join("Agena.app"),
    ];
    if let Ok(support_dir) = app_support_dir() {
        paths.push(support_dir.join("Agena.app"));
    }
    paths
}

fn executable(bundle: &Path) -> PathBuf {
    bundle.join("Contents/MacOS/Agena")
}

fn validate(bundle: &Path) -> Result<()> {
    ensure!(
        !fs::symlink_metadata(bundle)?.file_type().is_symlink(),
        "the macOS permission host must not be a symlink: {}",
        bundle.display()
    );
    let signature = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "-R"])
        .arg(format!("=identifier \"{BUNDLE_ID}\""))
        .arg(bundle)
        .output()
        .context("failed to verify the macOS permission host signature")?;
    ensure!(
        signature.status.success(),
        "macOS permission host signature is invalid at {}: {}. Restore its original backup; replacing it requires re-granting macOS privacy permissions",
        bundle.display(),
        String::from_utf8_lossy(&signature.stderr).trim()
    );
    let protocol = Command::new(executable(bundle))
        .arg("--agena-host-protocol")
        .output()
        .context("failed to inspect the macOS permission host protocol")?;
    ensure!(
        protocol.status.success() && (protocol.stdout == b"1\n" || protocol.stdout == b"2\n"),
        "unsupported macOS permission host at {}; it was preserved to retain its authorization",
        bundle.display()
    );
    Ok(())
}

fn parse_cdhash_output(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let value = line.trim().strip_prefix("CDHash=")?.trim();
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| value.to_ascii_lowercase())
    })
}

fn bundle_cdhash(bundle: &Path) -> Result<String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(bundle)
        .output()
        .context("failed to inspect the macOS permission host code directory hash")?;
    ensure!(
        output.status.success(),
        "failed to inspect macOS permission host signature at {}: {}",
        bundle.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_cdhash_output(&stderr)
        .or_else(|| parse_cdhash_output(&stdout))
        .with_context(|| {
            format!(
                "codesign did not report a CDHash for macOS permission host {}",
                bundle.display()
            )
        })
}

fn is_agena_permission_host_bundle(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    let plist_path = path.join("Contents/Info.plist");
    let Ok(plist_meta) = fs::symlink_metadata(&plist_path) else {
        return false;
    };
    if plist_meta.file_type().is_symlink() || !plist_meta.is_file() {
        return false;
    }
    fs::read_to_string(&plist_path).is_ok_and(|content| content.contains(BUNDLE_ID))
}

fn cleanup_legacy_bundles(canonical: &Path, legacy_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for legacy in legacy_paths {
        if legacy == canonical {
            continue;
        }
        if !is_agena_permission_host_bundle(legacy) {
            continue;
        }
        if fs::remove_dir_all(legacy).is_ok() {
            removed.push(legacy.clone());
            if let Some(parent) = legacy.parent()
                && parent.file_name() == Some(OsStr::new("macos"))
            {
                let _ = fs::remove_file(parent.join("permissions.json"));
                let _ = fs::remove_dir(parent);
            }
        }
    }
    removed
}

fn signing_identity() -> String {
    std::env::var(CODESIGN_IDENTITY_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "-".to_owned())
}

fn write_bundle_contents(staged_bundle: &Path) -> Result<()> {
    let contents = staged_bundle.join("Contents");
    let macos_dir = contents.join("MacOS");
    let resources_dir = contents.join("Resources");
    fs::create_dir_all(&macos_dir)?;
    fs::create_dir_all(&resources_dir)?;
    for dir in [staged_bundle, &contents, &macos_dir, &resources_dir] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
    }

    let host = executable(staged_bundle);
    fs::write(&host, HOST)?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o755))?;

    let info_plist = contents.join("Info.plist");
    fs::write(&info_plist, INFO)?;
    fs::set_permissions(&info_plist, fs::Permissions::from_mode(0o644))?;

    let icon_path = resources_dir.join("AppIcon.icns");
    fs::write(&icon_path, APP_ICON)?;
    fs::set_permissions(&icon_path, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

/// Install only when absent. Once `/Applications/Agena.app` (or fallback
/// `~/Applications/Agena.app`) exists, every future upgrade, reinstall,
/// rollback, `--data-dir` change, and `--purge-data` reuses that exact signed
/// bundle without modifying or re-signing it.
fn ensure_bundle_at_with_legacy(
    canonical: &Path,
    legacy_paths: &[PathBuf],
) -> Result<(EnsureOutcome, Vec<PathBuf>)> {
    if canonical.try_exists()? {
        validate(canonical)?;
        let removed_legacy = cleanup_legacy_bundles(canonical, legacy_paths);
        return Ok((EnsureOutcome::Preserved, removed_legacy));
    }

    let parent = canonical
        .parent()
        .context("permission host has no parent")?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)?;
    }
    let staging = tempfile::tempdir_in(parent)?;
    let staged_bundle = staging.path().join("Agena.app");
    write_bundle_contents(&staged_bundle)?;

    let identity = signing_identity();
    let signed = Command::new("/usr/bin/codesign")
        .args([
            "--sign",
            identity.as_str(),
            "--timestamp=none",
            "--identifier",
            BUNDLE_ID,
        ])
        .arg(&staged_bundle)
        .output()
        .context("failed to sign the macOS permission host")?;
    ensure!(
        signed.status.success(),
        "failed to sign macOS permission host: {}",
        String::from_utf8_lossy(&signed.stderr)
    );
    validate(&staged_bundle)?;
    if let Err(error) = fs::rename(&staged_bundle, canonical) {
        // A concurrent install may have won. Validate and preserve that copy.
        if canonical.try_exists()? {
            validate(canonical)?;
            let removed_legacy = cleanup_legacy_bundles(canonical, legacy_paths);
            return Ok((EnsureOutcome::Preserved, removed_legacy));
        }
        return Err(error).with_context(|| {
            format!(
                "failed to install the macOS permission host at {}",
                canonical.display()
            )
        });
    }

    let removed_legacy = cleanup_legacy_bundles(canonical, legacy_paths);
    let outcome = if removed_legacy.is_empty() {
        EnsureOutcome::Created
    } else {
        EnsureOutcome::ReplacedLegacy
    };
    Ok((outcome, removed_legacy))
}

fn run_lsregister(flag: &str, bundle: &Path, as_root_noninteractive: bool) {
    let mut command = if as_root_noninteractive {
        let mut sudo = Command::new("/usr/bin/sudo");
        sudo.args(["-n", "--", LSREGISTER_PATH]);
        sudo
    } else {
        Command::new(LSREGISTER_PATH)
    };
    let _ = command
        .arg(flag)
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn sync_launch_services(
    canonical: &Path,
    legacy_paths: &[PathBuf],
    removed_legacy: &[PathBuf],
    outcome: EnsureOutcome,
) {
    let needs_sync = outcome != EnsureOutcome::Preserved || !removed_legacy.is_empty();
    if !needs_sync {
        return;
    }
    let has_passwordless_sudo = Command::new("/usr/bin/sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());

    for legacy in legacy_paths {
        if legacy == canonical {
            continue;
        }
        run_lsregister("-u", legacy, false);
        if has_passwordless_sudo {
            run_lsregister("-u", legacy, true);
        }
    }
    run_lsregister("-f", canonical, false);
    if has_passwordless_sudo {
        run_lsregister("-f", canonical, true);
    }
}

fn ensure_bundle() -> Result<(PathBuf, EnsureOutcome, Vec<PathBuf>)> {
    let canonical = bundle_path()?;
    let legacy_paths = legacy_bundle_paths();
    let (outcome, removed_legacy) = ensure_bundle_at_with_legacy(&canonical, &legacy_paths)?;
    sync_launch_services(&canonical, &legacy_paths, &removed_legacy, outcome);
    Ok((canonical, outcome, removed_legacy))
}

pub(super) fn ensure_host() -> Result<PathBuf> {
    let (bundle, outcome, _) = ensure_bundle()?;
    if outcome != EnsureOutcome::Preserved {
        if outcome == EnsureOutcome::ReplacedLegacy {
            println!(
                "Installed standard macOS permission host at {} (replaced legacy bundle).",
                bundle.display()
            );
        }
        print_instructions(&bundle);
        // Interactive first install only. Service restarts/updates never open
        // settings or probe protected data to guess the current TCC state.
        if std::io::stdout().is_terminal()
            && graphical_session()
            && std::env::var_os("AGENA_MACOS_OPEN_PERMISSIONS").as_deref() != Some(OsStr::new("0"))
            && let Err(error) = open_settings_pane(&bundle, SettingsPane::FullDiskAccess, true)
        {
            eprintln!(
                "Could not open macOS settings: {error}. Run `agena server permissions` later."
            );
        }
    }
    Ok(executable(&bundle))
}

fn print_instructions(bundle: &Path) {
    println!(
        "macOS privacy setup for Agena:\n\
         App: {}\n\
         Enable Agena in System Settings > Privacy & Security:\n\
           1. Full Disk Access (grants one unified disk permission instead of per-folder popups)\n\
           2. Device Control and Data Access (Accessibility on macOS 15 and earlier)\n\
           3. Screen & System Audio Recording (optional, for computer/screenshot tools)\n\
         If Agena is not already listed in a pane, click + and select Agena in {}.\n\
         This signed app is preserved across upgrades, reinstalls, and data resets so macOS keeps the same privacy entry.\n\
         Repeat or repair setup at any time: agena server permissions",
        bundle.display(),
        bundle
            .parent()
            .unwrap_or(Path::new(SYSTEM_APPLICATIONS_DIR))
            .display()
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPane {
    FullDiskAccess,
    Accessibility,
    ScreenRecording,
}

impl SettingsPane {
    fn url(self) -> &'static str {
        match self {
            Self::FullDiskAccess => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
            }
            Self::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Self::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
        }
    }
}

fn planned_setup_steps(report: &PermissionProbe) -> Vec<SettingsPane> {
    // Always include Full Disk Access first: macOS has no public API to verify
    // it without touching private databases, and enabling Full Disk Access
    // upfront avoids repeated per-folder TCC dialogs during runtime.
    let mut steps = vec![SettingsPane::FullDiskAccess];
    if report.accessibility == Some(false) {
        steps.push(SettingsPane::Accessibility);
    }
    if report.screen_recording == Some(false) {
        steps.push(SettingsPane::ScreenRecording);
    }
    steps
}

fn is_standard_applications_bundle(bundle: &Path) -> bool {
    let Some(parent) = bundle.parent() else {
        return false;
    };
    if parent == Path::new(SYSTEM_APPLICATIONS_DIR) {
        return true;
    }
    home_dir().is_ok_and(|home| parent == home.join("Applications"))
}

fn open_settings_pane(bundle: &Path, pane: SettingsPane, reveal_custom: bool) -> Result<()> {
    // Only open a Finder window when the bundle is in a custom/non-standard
    // directory; `/Applications` and `~/Applications` are directly shown in the
    // System Settings `+` picker.
    if reveal_custom && !is_standard_applications_bundle(bundle) {
        let status = Command::new("/usr/bin/open")
            .args([OsStr::new("-R"), bundle.as_os_str()])
            .stdin(Stdio::null())
            .status()?;
        ensure!(status.success(), "macOS open failed with {status}");
    }
    let status = Command::new("/usr/bin/open")
        .arg(pane.url())
        .stdin(Stdio::null())
        .status()?;
    ensure!(status.success(), "macOS open failed with {status}");
    Ok(())
}

fn probe_command(bundle: &Path, binary: &Path, mode: ProbeMode, report: &Path) -> Command {
    // LaunchServices starts the stable application in its own responsibility
    // context. Directly spawning its executable from a terminal may attribute
    // the privacy decision to Terminal instead of the installed service.
    // Capture stderr so harmless `open -W` fast-exit notices ("Unable to block
    // on application") do not leak into the terminal when the probe succeeds.
    let mut command = Command::new("/usr/bin/open");
    command
        .args(["-W", "-n", "-a"])
        .arg(bundle)
        .arg("--args")
        .arg(binary)
        .arg(ARGUMENT)
        .arg(mode.as_arg())
        .arg(REPORT_ARGUMENT)
        .arg(report)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

fn read_probe_report(path: &Path) -> Result<PermissionProbe> {
    const MAX_REPORT_BYTES: u64 = 4096;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("the macOS privacy probe did not publish its report")?;
    ensure!(
        file.metadata()?.is_file(),
        "macOS privacy report is not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_REPORT_BYTES,
        "macOS privacy report exceeds the size limit"
    );
    let report: PermissionProbe =
        serde_json::from_slice(&bytes).context("invalid macOS privacy check report")?;
    ensure!(
        report.schema_version == 1
            && report.accessibility.is_some()
            && report.screen_recording.is_some(),
        "unsupported or incomplete macOS privacy report"
    );
    Ok(report)
}

fn read_saved_report(path: &Path) -> Option<SavedPermissionReport> {
    const MAX_SAVED_REPORT_BYTES: u64 = 16 * 1024;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SAVED_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SAVED_REPORT_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn prior_setup_completed_for_host(
    saved: Option<&SavedPermissionReport>,
    current_cdhash: &str,
    outcome: EnsureOutcome,
) -> bool {
    if outcome != EnsureOutcome::Preserved {
        return false;
    }
    let Some(saved) = saved else {
        return false;
    };
    match saved.setup_completed {
        Some(true) => saved.setup_completed_cdhash.as_deref() == Some(current_cdhash),
        Some(false) => false,
        // Legacy permissions.json written before `setup_completed` existed:
        // a launch_services inspection on a preserved host indicates desktop
        // privacy setup already ran for this identity.
        None => saved.inspection.as_deref() == Some("launch_services"),
    }
}

fn should_run_interactive_setup(
    auto_install: bool,
    requests_enabled: bool,
    prior_setup_completed: bool,
) -> bool {
    requests_enabled && (!auto_install || !prior_setup_completed)
}

fn reset_tcc_service(service: &str) {
    // Reset only an ungranted desktop service right before requesting it so a
    // stale cdhash record (TCC errSecCSReqFailed / -67050) cannot keep the
    // System Settings toggle stuck on a dead signature. Never touch granted
    // services or Full Disk Access (which has no public status probe API).
    let _ = Command::new("/usr/bin/tccutil")
        .args(["reset", service, BUNDLE_ID])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn finish_probe_output(
    output: &std::process::Output,
    report_path: &Path,
) -> Result<PermissionProbe> {
    // `open -W` can print "Unable to block on application" or exit with status 1
    // ("initial call to kevent() failed: No such process") when the fast probe
    // finishes and exits before `open` attaches its watcher. Accept a complete,
    // valid report inside our private temp dir; otherwise surface `open`'s error.
    match read_probe_report(report_path) {
        Ok(report) => Ok(report),
        Err(report_error) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            if !output.status.success() {
                if stderr.is_empty() {
                    anyhow::bail!(
                        "macOS LaunchServices could not run the privacy probe: {}",
                        output.status
                    );
                }
                anyhow::bail!(
                    "macOS LaunchServices could not run the privacy probe ({}): {stderr}",
                    output.status
                );
            }
            if stderr.is_empty() {
                Err(report_error)
            } else {
                Err(report_error.context(format!("macOS open stderr: {stderr}")))
            }
        }
    }
}

fn probe(bundle: &Path, mode: ProbeMode) -> Result<PermissionProbe> {
    let directory = tempfile::Builder::new()
        .prefix("agena-macos-permissions-")
        .tempdir()?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    let report_path = directory.path().join("report.json");
    let output = probe_command(bundle, &std::env::current_exe()?, mode, &report_path)
        .output()
        .context("failed to launch Agena.app through macOS LaunchServices")?;
    finish_probe_output(&output, &report_path)
}

fn graphical_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_none()
        && std::env::var_os("SSH_TTY").is_none()
        && Command::new("/bin/launchctl")
            // SAFETY: geteuid has no preconditions and does not mutate state.
            .args(["print", &format!("gui/{}", unsafe { libc::geteuid() })])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

fn save_report(
    report_file: &Path,
    bundle: &Path,
    cdhash: &str,
    report: &PermissionProbe,
    setup_completed: bool,
) -> Result<()> {
    let parent = report_file
        .parent()
        .context("permission report path has no parent")?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(
        &mut file,
        &serde_json::json!({
            "schema_version": 1,
            "permission_host": bundle,
            "cdhash": cdhash,
            "accessibility": report.accessibility,
            "screen_recording": report.screen_recording,
            "inspection": if report.accessibility.is_some() && report.screen_recording.is_some() {
                "launch_services"
            } else {
                "unavailable_no_local_desktop"
            },
            // macOS has no public API that verifies Full Disk Access. Do not
            // infer it by touching private databases or protected user data.
            "full_disk_access": "confirm_in_system_settings",
            "setup_completed": setup_completed,
            "setup_completed_cdhash": setup_completed.then_some(cdhash),
        }),
    )?;
    file.write_all(b"\n")?;
    file.persist(report_file)
        .map_err(|error| error.error)
        .context("failed to save the macOS permission report")?;
    println!("macOS permission report: {}", report_file.display());
    Ok(())
}

fn status_label(granted: Option<bool>) -> &'static str {
    match granted {
        Some(true) => "granted",
        Some(false) => "pending in System Settings",
        None => "unknown (requires a local macOS desktop session)",
    }
}

fn wait_for_enter(terminal: &mut fs::File, prompt: &str) -> Result<()> {
    write!(terminal, "{prompt}")?;
    terminal.flush()?;
    let mut answer = String::new();
    std::io::BufReader::new(&*terminal).read_line(&mut answer)?;
    Ok(())
}

fn print_report(report: &PermissionProbe) {
    println!("  Full Disk Access: confirm Agena is enabled in System Settings.");
    for (name, granted) in [
        ("Device Control & Accessibility", report.accessibility),
        ("Screen & System Audio Recording", report.screen_recording),
    ] {
        println!("  {name}: {}", status_label(granted));
    }
}

pub(super) fn setup() -> Result<()> {
    let (bundle, outcome, _) = ensure_bundle()?;
    if outcome == EnsureOutcome::ReplacedLegacy {
        println!(
            "Installed standard macOS permission host at {} (replaced legacy bundle).",
            bundle.display()
        );
    }
    let cdhash = bundle_cdhash(&bundle)?;
    let report_file = report_path()?;
    let saved_report = read_saved_report(&report_file);
    let prior_setup_completed =
        prior_setup_completed_for_host(saved_report.as_ref(), &cdhash, outcome);
    let graphical = graphical_session();
    let mut report = if graphical {
        probe(&bundle, ProbeMode::Check)?
    } else {
        PermissionProbe::unknown()
    };
    let auto_install =
        std::env::var_os("AGENA_MACOS_PERMISSION_INSTALL").as_deref() == Some(OsStr::new("1"));
    let requests_enabled =
        std::env::var_os("AGENA_MACOS_OPEN_PERMISSIONS").as_deref() != Some(OsStr::new("0"));
    let run_interactive =
        should_run_interactive_setup(auto_install, requests_enabled, prior_setup_completed);
    let mut setup_completed = prior_setup_completed;

    if run_interactive {
        print_instructions(&bundle);
        let terminal = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty");
        // A service/SSH installation must not leave hidden dialogs waiting on
        // another desktop. The printed command resumes setup locally.
        if let Ok(mut terminal) = terminal
            && terminal.is_terminal()
            && graphical
        {
            let steps = planned_setup_steps(&report);
            let total = steps.len();
            let bundle_dir = bundle
                .parent()
                .unwrap_or(Path::new(SYSTEM_APPLICATIONS_DIR));
            for (index, pane) in steps.into_iter().enumerate() {
                let step = index + 1;
                let reveal_custom = index == 0;
                match pane {
                    SettingsPane::FullDiskAccess => {
                        println!(
                            "\nStep {step}/{total}: Full Disk Access\n\
                             Granting Full Disk Access avoids repeated per-folder macOS prompts at runtime.\n\
                             In System Settings > Privacy & Security > Full Disk Access, click + and select Agena in {} (if not already listed), then enable it.",
                            bundle_dir.display()
                        );
                        open_settings_pane(&bundle, pane, reveal_custom)?;
                        wait_for_enter(
                            &mut terminal,
                            "Enable Agena in Full Disk Access, then press Enter to continue: ",
                        )?;
                    }
                    SettingsPane::Accessibility => {
                        println!(
                            "\nStep {step}/{total}: Device Control and Data Access (Accessibility)"
                        );
                        reset_tcc_service("Accessibility");
                        let requested = probe(&bundle, ProbeMode::RequestAccessibility)?;
                        if requested.accessibility == Some(true) {
                            report = requested;
                        } else {
                            open_settings_pane(&bundle, pane, reveal_custom)?;
                            wait_for_enter(
                                &mut terminal,
                                "Enable Agena in Device Control & Accessibility, then press Enter to recheck: ",
                            )?;
                            report = probe(&bundle, ProbeMode::Check)?;
                        }
                        println!(
                            "  Device Control & Accessibility: {}",
                            status_label(report.accessibility)
                        );
                    }
                    SettingsPane::ScreenRecording => {
                        println!("\nStep {step}/{total}: Screen & System Audio Recording");
                        reset_tcc_service("ScreenCapture");
                        let requested = probe(&bundle, ProbeMode::RequestScreenRecording)?;
                        if requested.screen_recording == Some(true) {
                            report = requested;
                        } else {
                            open_settings_pane(&bundle, pane, reveal_custom)?;
                            wait_for_enter(
                                &mut terminal,
                                "Enable Agena in Screen & System Audio Recording (or press Enter to skip): ",
                            )?;
                            report = probe(&bundle, ProbeMode::Check)?;
                        }
                        println!(
                            "  Screen & System Audio Recording: {}",
                            status_label(report.screen_recording)
                        );
                    }
                }
            }
            setup_completed = true;
        } else {
            println!(
                "Complete privacy authorization in a macOS desktop terminal: agena server permissions"
            );
        }
    } else if auto_install && prior_setup_completed {
        println!(
            "Reusing preserved macOS permission host: {}",
            bundle.display()
        );
    }

    print_report(&report);
    save_report(&report_file, &bundle, &cdhash, &report, setup_completed)?;
    if !report.desktop_permissions_granted() {
        if auto_install && prior_setup_completed {
            println!(
                "Some macOS desktop permissions are not currently active for Agena.app.\n\
                 Run `agena server permissions` at any time to grant or refresh them."
            );
        } else {
            println!("Pending permissions can be completed with: agena server permissions");
        }
    }
    if !auto_install {
        println!(
            "After changing permissions, restart the service: agena server stop && agena server start"
        );
    }
    Ok(())
}

#[cfg(test)]
mod privacy_report_tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::fs::symlink};

    #[test]
    fn privacy_check_launches_a_new_stable_app_with_a_private_report_argument() {
        let command = probe_command(
            Path::new("/Applications/Agena.app"),
            Path::new("/installed program/bin/agena"),
            ProbeMode::Check,
            Path::new("/private report/report.json"),
        );
        assert_eq!(command.get_program(), OsStr::new("/usr/bin/open"));
        assert_eq!(
            command
                .get_args()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>(),
            [
                "-W",
                "-n",
                "-a",
                "/Applications/Agena.app",
                "--args",
                "/installed program/bin/agena",
                ARGUMENT,
                "check",
                REPORT_ARGUMENT,
                "/private report/report.json",
            ],
        );

        let screen_request = probe_command(
            Path::new("/Applications/Agena.app"),
            Path::new("/installed program/bin/agena"),
            ProbeMode::RequestScreenRecording,
            Path::new("/private report/report.json"),
        );
        assert!(
            screen_request
                .get_args()
                .any(|arg| arg == OsStr::new("request-screen-recording"))
        );
    }

    #[test]
    fn finish_probe_output_ignores_open_wait_warnings_when_report_is_valid_and_surfaces_real_failures()
     {
        use std::os::unix::process::ExitStatusExt as _;

        let directory = tempfile::tempdir().unwrap();
        let report_path = directory.path().join("report.json");
        fs::write(
            &report_path,
            br#"{"schema_version":1,"accessibility":true,"screen_recording":false}"#,
        )
        .unwrap();

        let noisy_race = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr:
                b"Unable to block on application (GetProcessPID() returned 18446744073709551016)\n"
                    .to_vec(),
        };
        let parsed = finish_probe_output(&noisy_race, &report_path).unwrap();
        assert_eq!(parsed.accessibility, Some(true));
        assert_eq!(parsed.screen_recording, Some(false));

        let missing_path = directory.path().join("missing.json");
        let failed = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: b"LSOpenURLsWithRole() failed with error -10810\n".to_vec(),
        };
        let error = finish_probe_output(&failed, &missing_path).unwrap_err();
        assert!(error.to_string().contains("LSOpenURLsWithRole"));
    }

    #[test]
    fn resolve_bundle_path_prefers_system_applications_and_falls_back_to_user_applications() {
        let root = tempfile::tempdir().unwrap();
        let system_apps = root.path().join("Applications");
        let user_apps = root.path().join("home/Applications");
        fs::create_dir_all(&system_apps).unwrap();
        fs::create_dir_all(&user_apps).unwrap();

        assert_eq!(
            resolve_bundle_path(None, &system_apps, &user_apps, true),
            system_apps.join("Agena.app")
        );
        assert_eq!(
            resolve_bundle_path(None, &system_apps, &user_apps, false),
            user_apps.join("Agena.app")
        );

        let override_dir = root.path().join("override");
        assert_eq!(
            resolve_bundle_path(Some(&override_dir), &system_apps, &user_apps, true),
            override_dir.join("Agena.app")
        );

        // Existing user Applications install is preserved even if system Applications is writable.
        fs::create_dir_all(user_apps.join("Agena.app")).unwrap();
        assert_eq!(
            resolve_bundle_path(None, &system_apps, &user_apps, true),
            user_apps.join("Agena.app")
        );
        // Existing system Applications install takes precedence.
        fs::create_dir_all(system_apps.join("Agena.app")).unwrap();
        assert_eq!(
            resolve_bundle_path(None, &system_apps, &user_apps, false),
            system_apps.join("Agena.app")
        );
    }

    #[test]
    fn probe_reader_requires_bounded_complete_regular_file_reports() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        fs::write(
            &path,
            br#"{"schema_version":1,"accessibility":true,"screen_recording":false}"#,
        )
        .unwrap();
        let report = read_probe_report(&path).unwrap();
        assert_eq!(report.accessibility, Some(true));
        assert_eq!(report.screen_recording, Some(false));
        assert!(!report.desktop_permissions_granted());

        for invalid in [
            br#"{"schema_version":1,"accessibility":true}"#.as_slice(),
            br#"{"schema_version":1,"accessibility":null,"screen_recording":true}"#.as_slice(),
            br#"{"schema_version":2,"accessibility":true,"screen_recording":true}"#.as_slice(),
            b"not-json".as_slice(),
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(read_probe_report(&path).is_err());
        }
        fs::write(&path, vec![b' '; 4097]).unwrap();
        assert!(read_probe_report(&path).is_err());
        let link = directory.path().join("link.json");
        symlink(&path, &link).unwrap();
        assert!(read_probe_report(&link).is_err());
        assert!(read_probe_report(directory.path()).is_err());
    }

    #[test]
    fn ensure_bundle_creates_signed_v2_app_with_icon_and_preserves_exact_cdhash() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().join("Applications/Agena.app");
        let missing_legacy = vec![root.path().join("data-a/macos/Agena.app")];

        let (first, removed) = ensure_bundle_at_with_legacy(&canonical, &missing_legacy).unwrap();
        assert_eq!(first, EnsureOutcome::Created);
        assert!(removed.is_empty());
        assert!(canonical.join("Contents/Resources/AppIcon.icns").is_file());
        let info = fs::read_to_string(canonical.join("Contents/Info.plist")).unwrap();
        assert!(info.contains("<key>CFBundleIconFile</key><string>AppIcon</string>"));
        assert!(info.contains("<key>NSAccessibilityUsageDescription</key>"));
        assert!(info.contains("<key>CFBundleVersion</key><string>2</string>"));

        let protocol = Command::new(executable(&canonical))
            .arg("--agena-host-protocol")
            .output()
            .unwrap();
        assert!(protocol.status.success());
        assert_eq!(protocol.stdout, b"2\n");

        let original_cdhash = bundle_cdhash(&canonical).unwrap();
        assert!(!original_cdhash.is_empty());

        let other_legacy = vec![root.path().join("data-b/macos/Agena.app")];
        let (second, _) = ensure_bundle_at_with_legacy(&canonical, &other_legacy).unwrap();
        assert_eq!(second, EnsureOutcome::Preserved);
        assert_eq!(bundle_cdhash(&canonical).unwrap(), original_cdhash);
    }

    #[test]
    fn ensure_bundle_replaces_legacy_copies_with_canonical_app_and_never_removes_foreign_apps() {
        let root = tempfile::tempdir().unwrap();
        let legacy_data_app = root.path().join("data/macos/Agena.app");
        let legacy_support_app = root.path().join("Application Support/Agena/Agena.app");
        let foreign_app = root.path().join("foreign/Agena.app");
        let canonical = root.path().join("Applications/Agena.app");

        for legacy in [&legacy_data_app, &legacy_support_app] {
            fs::create_dir_all(legacy.join("Contents")).unwrap();
            fs::write(legacy.join("Contents/Info.plist"), INFO).unwrap();
        }
        fs::create_dir_all(foreign_app.join("Contents")).unwrap();
        fs::write(
            foreign_app.join("Contents/Info.plist"),
            "<string>com.example.other</string>",
        )
        .unwrap();

        let (outcome, removed) = ensure_bundle_at_with_legacy(
            &canonical,
            &[
                legacy_data_app.clone(),
                legacy_support_app.clone(),
                foreign_app.clone(),
            ],
        )
        .unwrap();
        assert_eq!(outcome, EnsureOutcome::ReplacedLegacy);
        assert!(canonical.exists());
        assert!(!legacy_data_app.exists());
        assert!(!legacy_support_app.exists());
        assert!(foreign_app.exists());
        assert_eq!(removed, vec![legacy_data_app, legacy_support_app]);
    }

    #[test]
    fn setup_completion_and_settings_pane_selection_behave_predictably() {
        let matching = SavedPermissionReport {
            inspection: Some("launch_services".to_owned()),
            setup_completed: Some(true),
            setup_completed_cdhash: Some("abcdef1234".to_owned()),
        };
        assert!(prior_setup_completed_for_host(
            Some(&matching),
            "abcdef1234",
            EnsureOutcome::Preserved
        ));
        assert!(!prior_setup_completed_for_host(
            Some(&matching),
            "different99",
            EnsureOutcome::Preserved
        ));
        assert!(!prior_setup_completed_for_host(
            Some(&matching),
            "abcdef1234",
            EnsureOutcome::Created
        ));
        assert!(!prior_setup_completed_for_host(
            Some(&matching),
            "abcdef1234",
            EnsureOutcome::ReplacedLegacy
        ));

        assert!(!should_run_interactive_setup(true, true, true));
        assert!(should_run_interactive_setup(true, true, false));
        assert!(should_run_interactive_setup(false, true, true));
        assert!(!should_run_interactive_setup(false, false, false));

        assert_eq!(
            planned_setup_steps(&PermissionProbe {
                schema_version: 1,
                accessibility: Some(false),
                screen_recording: Some(false),
            }),
            vec![
                SettingsPane::FullDiskAccess,
                SettingsPane::Accessibility,
                SettingsPane::ScreenRecording,
            ]
        );
        assert_eq!(
            planned_setup_steps(&PermissionProbe {
                schema_version: 1,
                accessibility: Some(true),
                screen_recording: Some(false),
            }),
            vec![SettingsPane::FullDiskAccess, SettingsPane::ScreenRecording]
        );
        assert_eq!(
            planned_setup_steps(&PermissionProbe {
                schema_version: 1,
                accessibility: Some(true),
                screen_recording: Some(true),
            }),
            vec![SettingsPane::FullDiskAccess]
        );
        assert!(
            SettingsPane::FullDiskAccess
                .url()
                .ends_with("Privacy_AllFiles")
        );
        assert!(
            SettingsPane::Accessibility
                .url()
                .ends_with("Privacy_Accessibility")
        );
        assert!(
            SettingsPane::ScreenRecording
                .url()
                .ends_with("Privacy_ScreenCapture")
        );
    }

    #[test]
    fn parse_cdhash_output_extracts_lowercase_hex_and_rejects_malformed() {
        let sample = "\
Executable=/Applications/Agena.app/Contents/MacOS/Agena
Identifier=com.agena.permission-host
CDHash=F432ADBD16D312CE87D4BA92F3F5EBF2DDD3034D
Signature=adhoc
";
        assert_eq!(
            parse_cdhash_output(sample).as_deref(),
            Some("f432adbd16d312ce87d4ba92f3f5ebf2ddd3034d")
        );
        assert_eq!(parse_cdhash_output("CDHash=not-hex\n"), None);
        assert_eq!(parse_cdhash_output("CDHash=\n"), None);
    }
}
