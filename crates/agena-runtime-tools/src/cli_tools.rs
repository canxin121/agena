//! Runtime-PATH capability discovery. Default inspection only stats files;
//! explicit version probes use managed children with bounded output/time.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agena_tool::cli_catalog::{CLI_CATALOG, CliToolSpec};
use serde::Serialize;

static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
static CACHE: Mutex<Option<Arc<CachedInventory>>> = Mutex::new(None);
const CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
struct SearchEnvironment {
    directories: Vec<PathBuf>,
    path_ext: OsString,
}

struct CachedInventory {
    environment: SearchEnvironment,
    checked: Instant,
    inventory: CliInventory,
}

/// Availability status and metadata for one probed host CLI executable.
#[derive(Debug, Clone, Serialize)]
pub struct CliAvailability {
    pub name: String,
    pub purpose: String,
    pub tier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    pub available: bool,
    pub guidance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_error: Option<String>,
}

/// Cached inventory of host CLI tools probed for prompt and runtime hints.
#[derive(Debug, Clone, Serialize)]
pub struct CliInventory {
    pub tools: Vec<CliAvailability>,
    pub checked_at_unix_ms: u64,
    pub cache_age_ms: u64,
}

impl CliInventory {
    /// Returns the names of all probed CLI tools that were found on `PATH`.
    pub fn available_names(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|tool| tool.available)
            .map(|tool| tool.name.as_str())
            .collect()
    }

    /// Small environment payload; detailed guidance is queried only on demand.
    pub fn compact(&self) -> serde_json::Value {
        serde_json::json!({
            "available": self.tools.iter().filter(|tool| tool.available)
                .map(|tool| (tool.name.as_str(), &tool.executable)).collect::<std::collections::BTreeMap<_, _>>(),
            "checked_at_unix_ms": self.checked_at_unix_ms,
            "cache_age_ms": self.cache_age_ms,
            "versions_probed": false,
        })
    }
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // Check this process's actual access, rather than accepting any x bit.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn executable_names(name: &str, path_ext: &std::ffi::OsStr, windows: bool) -> Vec<OsString> {
    let mut names = vec![OsString::from(name)];
    if windows {
        let extensions = path_ext
            .to_str()
            .filter(|value| !value.is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        for extension in extensions
            .split(';')
            .filter(|extension| extension.starts_with('.') && !extension.contains(['/', '\\']))
        {
            names.push(OsString::from(format!("{name}{extension}")));
        }
    }
    names
}

fn resolve(spec: &CliToolSpec, environment: &SearchEnvironment) -> Option<PathBuf> {
    for name in spec.executables {
        let names = executable_names(name, &environment.path_ext, cfg!(windows));
        for directory in &environment.directories {
            for name in &names {
                let candidate = directory.join(name);
                if executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn detect(environment: &SearchEnvironment) -> CliInventory {
    let tools = CLI_CATALOG
        .iter()
        .map(|spec| {
            let executable = resolve(spec, environment);
            CliAvailability {
                name: spec.name.into(),
                purpose: spec.purpose.into(),
                tier: spec.tier.into(),
                available: executable.is_some(),
                executable,
                guidance: spec.guidance.into(),
                version: None,
                probe_error: None,
            }
        })
        .collect();
    CliInventory {
        tools,
        checked_at_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64,
        cache_age_ms: 0,
    }
}

fn cached_detect(environment: SearchEnvironment, refresh: bool) -> CliInventory {
    let cached = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if !refresh
        && let Some(cached) = cached.as_ref()
        && cached.environment == environment
        && cached.checked.elapsed() < CACHE_TTL
        && cached
            .inventory
            .tools
            .iter()
            .filter_map(|tool| tool.executable.as_deref())
            .all(executable)
    {
        let mut inventory = cached.inventory.clone();
        inventory.cache_age_ms = cached.checked.elapsed().as_millis() as u64;
        return inventory;
    }
    let inventory = detect(&environment);
    *CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(CachedInventory {
        environment,
        checked: Instant::now(),
        inventory: inventory.clone(),
    }));
    inventory
}

/// Probe in the same PATH and workspace used by the runtime, never the user's
/// interactive shell startup files. Explicit refresh also notices new installs.
/// An unset PATH reports no candidates; it never implies the workspace or
/// guesses a platform/shell-specific fallback path.
pub async fn discover(workspace: &Path, refresh: bool) -> std::io::Result<CliInventory> {
    let path = std::env::var_os("PATH");
    let directories = path
        .iter()
        .flat_map(std::env::split_paths)
        .filter_map(|path| {
            if path.is_absolute() {
                Some(path)
            } else if workspace.is_absolute() {
                Some(workspace.join(path))
            } else {
                None
            }
        })
        .collect();
    let environment = SearchEnvironment {
        directories,
        path_ext: if cfg!(windows) {
            std::env::var_os("PATHEXT").unwrap_or_default()
        } else {
            OsString::new()
        },
    };
    let permit = WORKERS
        .acquire()
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        cached_detect(environment, refresh)
    })
    .await
    .map_err(|error| std::io::Error::other(error.to_string()))
}

/// Explicit probes use fixed version arguments in a private working directory.
/// Their only readable inputs are the selected executable and its runtime;
/// MXC denies network access and supplies private writable temporary storage.
pub async fn probe_version(tool: &mut CliAvailability, workspace: &Path) {
    tool.version = None;
    tool.probe_error = None;
    let Some(path) = tool.executable.as_deref() else {
        return;
    };
    let Some(spec) = agena_tool::cli_catalog::find(&tool.name) else {
        return;
    };
    let _permit = match WORKERS.acquire().await {
        Ok(permit) => permit,
        Err(error) => {
            tool.probe_error = Some(error.to_string());
            return;
        }
    };
    let executable = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.join(path)
    };
    let version_args = spec.version_args;
    let sandbox_enabled = agena_process::sandbox::enabled();
    let prepared = tokio::task::spawn_blocking(move || {
        let directory = tempfile::Builder::new()
            .prefix("agena-cli-version-")
            .tempdir()?;
        let mut command = tokio::process::Command::new(executable);
        command
            .args(version_args)
            .current_dir(directory.path())
            .env("NO_COLOR", "1")
            .env("PAGER", "cat")
            .env("GIT_PAGER", "cat");
        let policy = agena_process::sandbox::SandboxPolicy {
            disabled: !sandbox_enabled,
            readonly_paths: vec![directory.path().to_path_buf()],
            timeout_ms: Some(2_000),
            ..Default::default()
        };
        agena_process::sandbox::wrap_tokio_command(&mut command, &policy)?;
        command.stdin(std::process::Stdio::null());
        Ok::<_, std::io::Error>((command, directory))
    })
    .await;
    let (command, _directory) = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => {
            tool.probe_error = Some(format!("Version sandbox preparation failed: {error}"));
            return;
        }
        Err(error) => {
            tool.probe_error = Some(format!("Version probe worker failed: {error}"));
            return;
        }
    };
    match agena_process::output(command, Duration::from_secs(2), 8192).await {
        Ok(output) if output.status.success() => {
            let bytes = if output.stdout.is_empty() {
                &output.stderr
            } else {
                &output.stdout
            };
            let text = String::from_utf8_lossy(bytes);
            tool.version = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .map(|line| {
                    line.chars()
                        .filter(|ch| !ch.is_control())
                        .take(240)
                        .collect::<String>()
                });
            if tool.version.is_none() {
                tool.probe_error = Some("Version command returned no version text".into());
            }
        }
        Ok(output) => {
            tool.probe_error = Some(format!("Version command exited with {}", output.status))
        }
        Err(error) => tool.probe_error = Some(format!("Version probe failed: {error}")),
    }
}
