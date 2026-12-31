pub use agena_agent_browser::agena::ChromeSandbox;
use agena_agent_browser::agena::{ChromeProcess, launch_chrome_with_profile};
use agena_process::sandbox::SandboxNetwork;
use agena_process::sandbox_browser::{
    SandboxedChromeLaunch, SandboxedChromeProcess, is_supported as mxc_browser_supported,
    launch_sandboxed_chrome,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use agena_plugin_host::{
    PluginError,
    sdk::{PluginErrorKind, Result as SdkResult},
};

#[derive(Debug, Clone)]
/// Options for launching a managed Chrome process.
pub struct ChromeOptions {
    sandbox: ChromeSandbox,
    pub executable_path: Option<PathBuf>,
    pub startup_timeout: Duration,
    /// How long the managed browser may stay idle before it is shut down
    /// automatically. `None` disables idle auto-close.
    pub idle_timeout: Option<Duration>,
    /// Optional persistent Chrome user-data-dir. When `None`, a temporary
    /// profile directory is created and removed on exit.
    pub profile_dir: Option<PathBuf>,
    /// Whether to isolate Chrome inside Agena's native MXC process & network
    /// sandbox when supported by the host and enabled by instance policy.
    pub mxc_sandbox: bool,
    /// Active native MXC network policy to enforce on the sandboxed Chrome
    /// process. When `None`, falls back to direct Chrome launch.
    pub sandbox_network: Option<SandboxNetwork>,
    /// Fail closed if MXC sandboxed Chrome is unavailable or an existing
    /// managed Chrome is running directly on the host.
    pub require_mxc_sandbox: bool,
}

impl ChromeOptions {
    pub fn new(
        executable_path: Option<&str>,
        startup_secs: u64,
        idle_secs: u64,
        sandbox: ChromeSandbox,
    ) -> Self {
        Self {
            sandbox,
            executable_path: executable_path.map(|path| PathBuf::from(path.trim())),
            startup_timeout: Duration::from_secs(startup_secs),
            idle_timeout: (idle_secs > 0).then(|| Duration::from_secs(idle_secs)),
            profile_dir: None,
            mxc_sandbox: true,
            sandbox_network: None,
            require_mxc_sandbox: false,
        }
    }

    pub fn with_profile(mut self, profile_dir: PathBuf) -> Self {
        self.profile_dir = Some(profile_dir);
        self
    }

    pub fn with_mxc_sandbox(mut self, enabled: bool) -> Self {
        self.mxc_sandbox = enabled;
        self
    }

    pub fn with_sandbox_network(mut self, network: Option<SandboxNetwork>) -> Self {
        self.sandbox_network = network;
        self
    }

    pub fn with_require_mxc_sandbox(mut self, required: bool) -> Self {
        self.require_mxc_sandbox = required;
        self
    }

    pub fn validate(&self) -> SdkResult<()> {
        if self
            .executable_path
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(PluginError::invalid_params(
                "Chrome executable_path must not be empty when set",
            ));
        }
        if self.startup_timeout.is_zero() {
            return Err(PluginError::invalid_params(
                "Chrome startup timeout must be greater than zero",
            ));
        }
        Ok(())
    }
}

enum ManagedChrome {
    Direct(ChromeProcess),
    Sandboxed(SandboxedChromeProcess),
}

impl ManagedChrome {
    fn ws_url(&self) -> &str {
        match self {
            Self::Direct(process) => &process.ws_url,
            Self::Sandboxed(process) => &process.ws_url,
        }
    }

    fn has_exited(&mut self) -> bool {
        match self {
            Self::Direct(process) => process.has_exited(),
            Self::Sandboxed(process) => process.has_exited(),
        }
    }

    fn graceful_shutdown(&mut self, timeout: Duration) {
        match self {
            Self::Direct(process) => process.graceful_shutdown(timeout),
            Self::Sandboxed(process) => process.terminate_gracefully(timeout),
        }
    }

    fn is_sandboxed(&self) -> bool {
        matches!(self, Self::Sandboxed(_))
    }
}

fn build_mxc_chrome_args(profile_dir: &Path) -> Vec<String> {
    vec![
        "--headless=new".to_owned(),
        "--disable-blink-features=AutomationControlled".to_owned(),
        "--screen-info={1920x1080}".to_owned(),
        "--window-size=1440,900".to_owned(),
        // Outer isolation (user/pid/ipc/uts/net namespaces + nftables + filesystem)
        // is enforced by MXC; Chromium's nested userns sandbox conflicts with bwrap.
        "--no-sandbox".to_owned(),
        "--use-gl=angle".to_owned(),
        "--use-angle=swiftshader-webgl".to_owned(),
        "--enable-unsafe-swiftshader".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
        "--disable-background-networking".to_owned(),
        "--dns-prefetch-disable".to_owned(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-default-apps".to_owned(),
        "--remote-debugging-port=0".to_owned(),
        "--remote-debugging-address=127.0.0.1".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
        "about:blank".to_owned(),
    ]
}

fn start_browser(options: &ChromeOptions) -> SdkResult<ManagedChrome> {
    let executable = find_browser_executable(options.executable_path.as_deref())?;
    if options.mxc_sandbox
        && mxc_browser_supported()
        && let Some(network) = options.sandbox_network.clone()
    {
        let (profile_dir, temp_profile_dir) = if let Some(dir) = options.profile_dir.clone() {
            (dir, None)
        } else {
            let dir = std::env::temp_dir().join(format!(
                "agena-chrome-mxc-profile-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).map_err(|error| {
                PluginError::from_kind(
                    PluginErrorKind::HostUnavailable,
                    format!("Failed to create temporary Chrome profile directory: {error}"),
                )
            })?;
            (dir.clone(), Some(dir))
        };
        let chrome_args = build_mxc_chrome_args(&profile_dir);
        let process = launch_sandboxed_chrome(SandboxedChromeLaunch {
            chrome_executable: executable,
            chrome_args,
            profile_dir,
            temp_profile_dir,
            startup_timeout: options.startup_timeout,
            network,
        })
        .map_err(|error| {
            PluginError::from_kind(
                PluginErrorKind::HostUnavailable,
                format!("Failed to launch MXC-sandboxed Chrome: {error}"),
            )
        })?;
        tracing::info!(ws_url = %process.ws_url, "launched Chrome inside MXC sandbox");
        return Ok(ManagedChrome::Sandboxed(process));
    }

    if options.require_mxc_sandbox {
        return Err(PluginError::from_kind(
            PluginErrorKind::HostUnavailable,
            "MXC-sandboxed Chrome is required for this invocation, but native browser sandboxing is unavailable.",
        ));
    }

    launch_chrome_with_profile(
        &executable,
        options.startup_timeout,
        options.sandbox,
        options.profile_dir.as_deref(),
    )
    .map(ManagedChrome::Direct)
    .map_err(|error| PluginError::from_kind(PluginErrorKind::HostUnavailable, error))
}

/// A lazily started Chrome process owned by the Browser session pool.
#[derive(Clone, Default)]
pub struct ChromeRuntime(Arc<BrowserState>);

#[derive(Default)]
struct BrowserState {
    process: Mutex<ProcessState>,
    startup: Arc<tokio::sync::Mutex<()>>,
    activity: Mutex<BrowserActivity>,
    idle_janitor: OnceLock<()>,
}

#[derive(Default)]
struct ProcessState {
    browser: Option<ManagedChrome>,
    idle_timeout: Option<Duration>,
    persistent: bool,
}

#[derive(Default)]
struct BrowserActivity {
    last_used: Option<Instant>,
    active_uses: usize,
}

fn lock<T>(state: &Mutex<T>) -> SdkResult<MutexGuard<'_, T>> {
    state.lock().map_err(|error| {
        PluginError::internal(format!("local Chrome state is unavailable: {error}"))
    })
}

impl ChromeRuntime {
    /// Start Chrome lazily and return its DevTools endpoint.
    pub async fn endpoint(&self, options: ChromeOptions) -> SdkResult<String> {
        if let Some(endpoint) = self.warm_endpoint(&options)? {
            return Ok(endpoint);
        }
        let startup = self.0.startup.clone().lock_owned().await;
        if let Some(endpoint) = self.warm_endpoint(&options)? {
            return Ok(endpoint);
        }
        let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
            .acquire()
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = (permit, startup);
            runtime.start_or_reuse(&options)
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?
    }

    fn warm_endpoint(&self, options: &ChromeOptions) -> SdkResult<Option<String>> {
        let mut state = match self.0.process.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(error) => {
                return Err(PluginError::internal(format!(
                    "local Chrome state is unavailable: {error}"
                )));
            }
        };
        let endpoint = state
            .browser
            .as_mut()
            .and_then(|browser| (!browser.has_exited()).then(|| browser.ws_url().to_owned()));
        if endpoint.is_some() {
            if options.require_mxc_sandbox
                && state
                    .browser
                    .as_ref()
                    .is_some_and(|browser| !browser.is_sandboxed())
            {
                return Err(PluginError::from_kind(
                    PluginErrorKind::HostUnavailable,
                    "Active Chrome process is running without MXC sandbox isolation.",
                ));
            }
            state.idle_timeout = options.idle_timeout;
            lock(&self.0.activity)?.last_used = Some(Instant::now());
            if options.idle_timeout.is_some() {
                self.start_idle_janitor();
            }
        }
        Ok(endpoint)
    }

    fn start_or_reuse(&self, options: &ChromeOptions) -> SdkResult<String> {
        let mut state = lock(&self.0.process)?;
        if state.browser.as_mut().is_none_or(ManagedChrome::has_exited) {
            state.browser = None;
            state.browser = Some(start_browser(options)?);
            state.persistent = options.profile_dir.is_some();
        } else if options.require_mxc_sandbox
            && state
                .browser
                .as_ref()
                .is_some_and(|browser| !browser.is_sandboxed())
        {
            return Err(PluginError::from_kind(
                PluginErrorKind::HostUnavailable,
                "Active Chrome process is running without MXC sandbox isolation.",
            ));
        }
        state.idle_timeout = options.idle_timeout;
        lock(&self.0.activity)?.last_used = Some(Instant::now());
        if options.idle_timeout.is_some() {
            self.start_idle_janitor();
        }
        Ok(state
            .browser
            .as_ref()
            .expect("Chrome initialized")
            .ws_url()
            .to_owned())
    }

    pub async fn running(&self) -> SdkResult<bool> {
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || runtime.is_running())
            .await
            .map_err(|error| PluginError::internal_error(&error))?
    }

    fn is_running(&self) -> SdkResult<bool> {
        Ok(lock(&self.0.process)?
            .browser
            .as_mut()
            .is_some_and(|browser| !browser.has_exited()))
    }

    /// Prevent idle shutdown while a tool is using this browser.
    pub fn lease(&self) -> SdkResult<ChromeLease> {
        let mut activity = lock(&self.0.activity)?;
        activity.active_uses += 1;
        activity.last_used = Some(Instant::now());
        Ok(ChromeLease(self.0.clone()))
    }

    pub async fn shutdown(&self) -> SdkResult<()> {
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || runtime.stop())
            .await
            .map_err(|error| PluginError::internal_error(&error))?
    }

    fn stop(&self) -> SdkResult<()> {
        let mut state = lock(&self.0.process)?;
        let mut browser = state.browser.take();
        let persistent = state.persistent;
        state.idle_timeout = None;
        state.persistent = false;
        lock(&self.0.activity)?.last_used = None;
        // Reap the current Chrome before another endpoint call can spawn one.
        if persistent && let Some(ref mut process) = browser {
            process.graceful_shutdown(Duration::from_secs(5));
        }
        drop(browser);
        drop(state);
        Ok(())
    }

    fn start_idle_janitor(&self) {
        self.0.idle_janitor.get_or_init(|| {
            let browser = Arc::downgrade(&self.0);
            thread::spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(15));
                    let Some(state) = browser.upgrade() else {
                        return;
                    };
                    if let Err(error) = shutdown_if_idle(&state) {
                        tracing::error!(%error, "failed to close idle Chrome");
                    }
                }
            });
        });
    }
}

fn shutdown_if_idle(browser: &BrowserState) -> SdkResult<()> {
    // Launch and shutdown acquire the process state before the activity lock.
    // A tool lease only needs the activity lock, including on drop.
    let mut state = lock(&browser.process)?;
    let mut activity = lock(&browser.activity)?;
    if activity.active_uses != 0
        || !matches!(
            (state.idle_timeout, activity.last_used),
            (Some(timeout), Some(last_used)) if last_used.elapsed() >= timeout
        )
    {
        return Ok(());
    }
    let mut browser = state.browser.take();
    let persistent = state.persistent;
    state.idle_timeout = None;
    state.persistent = false;
    activity.last_used = None;
    drop(activity);
    if persistent && let Some(ref mut process) = browser {
        process.graceful_shutdown(Duration::from_secs(5));
    }
    drop(browser);
    drop(state);
    Ok(())
}

pub struct ChromeLease(Arc<BrowserState>);

impl Drop for ChromeLease {
    fn drop(&mut self) {
        match lock(&self.0.activity) {
            Ok(mut activity) => {
                activity.active_uses = activity.active_uses.saturating_sub(1);
                activity.last_used = Some(Instant::now());
            }
            Err(error) => tracing::error!(%error, "failed to release Chrome lease"),
        }
    }
}

fn find_browser_executable(configured: Option<&Path>) -> SdkResult<PathBuf> {
    if let Some(path) = configured {
        if let Ok(resolved) = which::which(path) {
            return Ok(resolved);
        }
        return Err(PluginError::invalid_params(format!(
            "configured Chrome executable '{}' is not executable",
            path.display()
        )));
    }

    match std::env::var("AGENA_CHROME_PATH") {
        Ok(path) => {
            let path = PathBuf::from(path);
            if let Ok(resolved) = which::which(&path) {
                return Ok(resolved);
            }
        }
        Err(std::env::VarError::NotPresent) => {}
        Err(error) => {
            return Err(PluginError::internal(format!(
                "failed to read AGENA_CHROME_PATH: {error}"
            )));
        }
    }

    for candidate in browser_candidates() {
        if let Ok(resolved) = which::which(candidate) {
            return Ok(resolved);
        }
    }

    Err(PluginError::from_kind(
        PluginErrorKind::HostUnavailable,
        "Chrome or Chromium is required. Set executable_path in plugin settings or AGENA_CHROME_PATH.",
    ))
}

fn browser_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "google-chrome",
            "chromium",
        ]
    }
    #[cfg(target_os = "windows")]
    {
        &[
            "chrome.exe",
            "msedge.exe",
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
        ]
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        &[
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ]
    }
}
