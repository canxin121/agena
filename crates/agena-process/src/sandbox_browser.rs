//! Launch Chromium inside an MXC native sandbox and bridge CDP over a private
//! Unix domain socket so the host never requires network ingress into the
//! sandboxed network namespace.

use std::{
    io,
    path::PathBuf,
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use agena_domain::{NetworkAction, NetworkIngressConfig};

use crate::sandbox::SandboxNetwork;

const ARGUMENT: &str = "--agena-browser-mxc-bridge";

/// Parameters for launching Chrome inside an MXC sandbox.
#[derive(Debug, Clone)]
pub struct SandboxedChromeLaunch {
    pub chrome_executable: PathBuf,
    pub chrome_args: Vec<String>,
    pub profile_dir: PathBuf,
    pub temp_profile_dir: Option<PathBuf>,
    pub startup_timeout: Duration,
    pub network: SandboxNetwork,
}

/// A running Chrome instance isolated inside an MXC sandbox, reachable from
/// the host via a local ephemeral loopback relay backed by a private Unix
/// domain socket.
pub struct SandboxedChromeProcess {
    pub ws_url: String,
    child: Child,
    stdin_guard: Option<std::process::ChildStdin>,
    stop_relay: Arc<AtomicBool>,
    relay_thread: Option<std::thread::JoinHandle<()>>,
    _ipc_dir: tempfile::TempDir,
    temp_profile_dir: Option<PathBuf>,
    persistent: bool,
}

impl SandboxedChromeProcess {
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Ask the in-sandbox bridge to SIGTERM Chrome so persistent profile state
    /// (cookies, LocalStorage, SQLite) flushes cleanly before teardown.
    pub fn terminate_gracefully(&mut self, timeout: Duration) {
        // Closing stdin notifies the in-sandbox bridge to send SIGTERM to
        // Chrome's process group and wait for it to flush and exit.
        self.stdin_guard.take();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        self.stop_relay();
        self.cleanup_temp_profile();
    }

    pub fn kill(&mut self) {
        self.stdin_guard.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.stop_relay();
        self.cleanup_temp_profile();
    }

    fn stop_relay(&mut self) {
        self.stop_relay.store(true, Ordering::Release);
        if let Some(handle) = self.relay_thread.take() {
            let _ = handle.join();
        }
    }

    fn cleanup_temp_profile(&mut self) {
        if let Some(dir) = self.temp_profile_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for SandboxedChromeProcess {
    fn drop(&mut self) {
        if self.persistent {
            self.terminate_gracefully(Duration::from_secs(4));
        } else {
            self.kill();
        }
    }
}

/// Sanitize a [`NetworkPermissionConfig`] for Chrome inside MXC.
///
/// CDP runs over a bind-mounted Unix domain socket rather than TCP ingress, so
/// Chrome never needs host ingress or host-loopback access. On Linux
/// Bubblewrap, `mxc-sdk` rejects `ingress.default = Allow` and
/// `ingress.host_loopback = Allow`; forcing both to `Deny` preserves every
/// egress rule while keeping the policy valid on Bubblewrap.
pub fn sanitize_network_for_mxc_browser(network: &SandboxNetwork) -> SandboxNetwork {
    match network {
        SandboxNetwork::Disabled => SandboxNetwork::Disabled,
        SandboxNetwork::Native { policy } => {
            let mut sanitized = policy.clone();
            let ingress = sanitized
                .ingress
                .get_or_insert_with(NetworkIngressConfig::default);
            ingress.default = Some(NetworkAction::Deny);
            ingress.host_loopback = Some(NetworkAction::Deny);
            SandboxNetwork::Native { policy: sanitized }
        }
    }
}

/// Entrypoint invoked early in `main()` when Agena is spawned as the
/// in-sandbox browser bridge worker.
pub fn try_run_worker() -> Option<i32> {
    if std::env::args().nth(1).as_deref() != Some(ARGUMENT) {
        return None;
    }
    #[cfg(unix)]
    {
        Some(unix_impl::run_worker())
    }
    #[cfg(not(unix))]
    {
        eprintln!("MXC browser bridge worker is only supported on Unix.");
        Some(1)
    }
}

/// Launch Chrome inside an MXC sandbox and return a handle with a host-local
/// `ws://127.0.0.1:<port>/devtools/browser/...` endpoint.
pub fn launch_sandboxed_chrome(
    launch: SandboxedChromeLaunch,
) -> io::Result<SandboxedChromeProcess> {
    #[cfg(unix)]
    {
        unix_impl::launch_sandboxed_chrome(launch)
    }
    #[cfg(not(unix))]
    {
        let _ = launch;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "MXC-sandboxed Chrome launch is currently supported only on Unix hosts",
        ))
    }
}

/// Check whether MXC browser sandboxing is supported on the current platform
/// and runtime configuration.
pub fn is_supported() -> bool {
    cfg!(target_os = "linux") && crate::sandbox::enabled()
}

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
        process::{Command, Stdio},
        sync::{Mutex, mpsc},
        time::Instant,
    };

    use crate::sandbox::{SandboxPolicy, launcher_executable, wrap_std_command};

    fn bridge_tcp_to_unix(tcp: TcpStream, unix: UnixStream) {
        let Ok(mut tcp_r) = tcp.try_clone() else {
            return;
        };
        let mut tcp_w = tcp;
        let Ok(mut unix_r) = unix.try_clone() else {
            return;
        };
        let mut unix_w = unix;

        let t1 = std::thread::spawn(move || {
            let _ = io::copy(&mut tcp_r, &mut unix_w);
            let _ = unix_w.shutdown(std::net::Shutdown::Write);
        });
        let t2 = std::thread::spawn(move || {
            let _ = io::copy(&mut unix_r, &mut tcp_w);
            let _ = tcp_w.shutdown(std::net::Shutdown::Write);
        });
        let _ = t1.join();
        let _ = t2.join();
    }

    fn bridge_unix_to_tcp(unix: UnixStream, tcp: TcpStream) {
        bridge_tcp_to_unix(tcp, unix);
    }

    pub(super) fn launch_sandboxed_chrome(
        launch: SandboxedChromeLaunch,
    ) -> io::Result<SandboxedChromeProcess> {
        let launcher = launcher_executable()?;
        let resolved_chrome = std::fs::canonicalize(&launch.chrome_executable)
            .unwrap_or_else(|_| launch.chrome_executable.clone());
        std::fs::create_dir_all(&launch.profile_dir)?;

        let ipc_dir = tempfile::Builder::new()
            .prefix("agena-browser-mxc-")
            .tempdir()?;
        let _ = std::fs::set_permissions(ipc_dir.path(), std::fs::Permissions::from_mode(0o700));
        let sock_path = ipc_dir.path().join("cdp.sock");

        let mut runtime_paths = Vec::new();
        for path in [&resolved_chrome, &launch.chrome_executable, &launcher] {
            if let Some(parent) = path.parent()
                && !runtime_paths.iter().any(|existing| existing == parent)
            {
                runtime_paths.push(parent.to_path_buf());
            }
        }

        let canonical_profile = std::fs::canonicalize(&launch.profile_dir)
            .unwrap_or_else(|_| launch.profile_dir.clone());
        let canonical_ipc =
            std::fs::canonicalize(ipc_dir.path()).unwrap_or_else(|_| ipc_dir.path().to_path_buf());
        let canonical_sock = canonical_ipc.join("cdp.sock");

        let network = sanitize_network_for_mxc_browser(&launch.network);

        let policy = SandboxPolicy {
            disabled: false,
            configured_filesystem: true,
            readwrite_paths: vec![canonical_profile.clone(), canonical_ipc.clone()],
            private_paths: vec![canonical_ipc.clone()],
            runtime_paths,
            workload_home: None,
            inherit_path_runtimes: false,
            network,
            ..SandboxPolicy::default()
        };

        let mut cmd = Command::new(&launcher);
        cmd.arg(ARGUMENT)
            .arg("--socket")
            .arg(&canonical_sock)
            .arg("--profile")
            .arg(&canonical_profile)
            .arg("--chrome")
            .arg(&resolved_chrome)
            .arg("--")
            .args(&launch.chrome_args)
            .current_dir(&canonical_ipc);

        wrap_std_command(&mut cmd, &policy)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("MXC browser bridge stdout unavailable"))?;
        let stderr = child.stderr.take();

        // Drain stderr in background so the bridge/MXC launcher never blocks.
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = stderr {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut buf = String::new();
                while let Ok(n) = reader.read_line(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = tail.lock() {
                        guard.push_str(&buf);
                        if guard.len() > 8192 {
                            let excess = guard.len() - 8192;
                            guard.drain(..excess);
                        }
                    }
                    buf.clear();
                }
            });
        }

        // Wait for `READY <chrome_port> <ws_path>` from the in-sandbox bridge.
        let (tx, rx) = mpsc::channel::<io::Result<String>>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let res = loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        break Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "MXC browser bridge exited before becoming ready",
                        ));
                    }
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.starts_with("READY ") {
                            break Ok(trimmed.to_owned());
                        }
                    }
                    Err(e) => break Err(e),
                }
            };
            let _ = tx.send(res);
        });

        let ready_line = match rx.recv_timeout(launch.startup_timeout) {
            Ok(Ok(line)) => line,
            Ok(Err(err)) => {
                let _ = child.kill();
                let _ = child.wait();
                let diag = stderr_tail
                    .lock()
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                let msg = if diag.is_empty() {
                    err.to_string()
                } else {
                    format!("{err}: {diag}")
                };
                return Err(io::Error::new(err.kind(), msg));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let diag = stderr_tail
                    .lock()
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                let msg = if diag.is_empty() {
                    format!(
                        "Timed out waiting {}s for MXC-sandboxed Chrome to start",
                        launch.startup_timeout.as_secs()
                    )
                } else {
                    format!(
                        "Timed out waiting {}s for MXC-sandboxed Chrome to start: {diag}",
                        launch.startup_timeout.as_secs()
                    )
                };
                return Err(io::Error::new(io::ErrorKind::TimedOut, msg));
            }
        };

        let mut parts = ready_line.splitn(3, ' ');
        let _ready = parts.next();
        let _chrome_port: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid READY port"))?;
        let ws_path = parts
            .next()
            .filter(|s| s.starts_with('/'))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid READY ws_path"))?
            .to_owned();

        // Start host-local TCP -> Unix socket relay so existing CdpClient
        // connects to `ws://127.0.0.1:<host_port><ws_path>` seamlessly.
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let host_port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let stop_relay = Arc::new(AtomicBool::new(false));
        let stop_flag = stop_relay.clone();
        let relay_sock = sock_path;
        let relay_thread = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        let _ = tcp.set_nonblocking(false);
                        let _ = tcp.set_nodelay(true);
                        let sock = relay_sock.clone();
                        std::thread::spawn(move || {
                            if let Ok(unix) = UnixStream::connect(&sock) {
                                bridge_tcp_to_unix(tcp, unix);
                            }
                        });
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let ws_url = format!("ws://127.0.0.1:{host_port}{ws_path}");
        let persistent = launch.temp_profile_dir.is_none();

        Ok(SandboxedChromeProcess {
            ws_url,
            child,
            stdin_guard: stdin,
            stop_relay,
            relay_thread: Some(relay_thread),
            _ipc_dir: ipc_dir,
            temp_profile_dir: launch.temp_profile_dir,
            persistent,
        })
    }

    pub(super) fn run_worker() -> i32 {
        match run_worker_inner() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("MXC browser bridge error: {err}");
                1
            }
        }
    }

    fn run_worker_inner() -> io::Result<()> {
        let mut args = std::env::args().skip(2);
        let mut socket_path: Option<PathBuf> = None;
        let mut profile_dir: Option<PathBuf> = None;
        let mut chrome_exe: Option<PathBuf> = None;
        let mut chrome_args: Vec<String> = Vec::new();

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--socket" => {
                    socket_path = args.next().map(PathBuf::from);
                }
                "--profile" => {
                    profile_dir = args.next().map(PathBuf::from);
                }
                "--chrome" => {
                    chrome_exe = args.next().map(PathBuf::from);
                }
                "--" => {
                    chrome_args.extend(args);
                    break;
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("unexpected bridge argument: {other}"),
                    ));
                }
            }
        }

        let socket_path = socket_path
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --socket"))?;
        let profile_dir = profile_dir
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --profile"))?;
        let chrome_exe = chrome_exe
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --chrome"))?;

        let port_file = profile_dir.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let _ = std::fs::remove_file(&socket_path);

        let mut cmd = Command::new(&chrome_exe);
        cmd.args(&chrome_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // Put Chrome in its own process group so we can cleanly SIGTERM the
        // entire browser tree on shutdown.
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setpgid(0, 0);
                Ok(())
            });
        }

        let mut child = cmd.spawn()?;
        let pgid = child.id() as libc::pid_t;

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut buf = String::new();
                while let Ok(n) = reader.read_line(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = tail.lock() {
                        guard.push_str(&buf);
                        if guard.len() > 8192 {
                            let excess = guard.len() - 8192;
                            guard.drain(..excess);
                        }
                    }
                    buf.clear();
                }
            });
        }

        // Wait for DevToolsActivePort.
        let deadline = Instant::now() + Duration::from_secs(120);
        let (chrome_port, ws_path) = loop {
            if let Ok(contents) = std::fs::read_to_string(&port_file) {
                let mut lines = contents.lines();
                if let (Some(port_str), Some(path_str)) = (lines.next(), lines.next())
                    && let Ok(port) = port_str.trim().parse::<u16>()
                    && path_str.trim().starts_with('/')
                {
                    break (port, path_str.trim().to_owned());
                }
            }
            if let Some(status) = child.try_wait()? {
                let diag = stderr_tail
                    .lock()
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                return Err(io::Error::other(format!(
                    "Chrome exited early ({status}): {diag}"
                )));
            }
            if Instant::now() >= deadline {
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Chrome did not create DevToolsActivePort",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        let listener = UnixListener::bind(&socket_path)?;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;

        // Notify host that the Unix socket is ready to accept connections.
        {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "READY {chrome_port} {ws_path}")?;
            stdout.flush()?;
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_stdin = shutdown.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut stdin = io::stdin().lock();
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        shutdown_stdin.store(true, Ordering::Release);
                        break;
                    }
                    Ok(_) => {}
                }
            }
        });

        while !shutdown.load(Ordering::Acquire) {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            match listener.accept() {
                Ok((unix, _)) => {
                    let _ = unix.set_nonblocking(false);
                    std::thread::spawn(move || {
                        if let Ok(tcp) = TcpStream::connect(("127.0.0.1", chrome_port)) {
                            let _ = tcp.set_nodelay(true);
                            bridge_unix_to_tcp(unix, tcp);
                        }
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }

        // Graceful shutdown: SIGTERM Chrome's process group so persistent
        // profile state flushes cleanly.
        if matches!(child.try_wait(), Ok(None)) {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGTERM);
            }
            let wait_deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < wait_deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if matches!(child.try_wait(), Ok(None)) {
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
                let _ = child.wait();
            }
        }

        let _ = std::fs::remove_file(&socket_path);
        Ok(())
    }
}
