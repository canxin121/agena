//! Real native-MXC Chrome smoke test:
//!   cargo run -p agena-process --example sandbox_browser_smoke
//!
//! Verifies:
//! 1. Offline MXC Chrome boots cleanly and serves CDP over the Unix-socket relay.
//! 2. Native MXC egress policy allows an explicitly permitted local HTTP endpoint
//!    and blocks an explicitly denied endpoint at the kernel/nftables layer
//!    (without any CDP Fetch interception).
//! 3. Graceful shutdown preserves persistent profile data on disk.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use agena_domain::{
    NetworkAction, NetworkEgressConfig, NetworkPeerConfig, NetworkPermissionConfig,
    NetworkPortConfig, NetworkProtocol, NetworkRuleConfig,
};
use agena_process::sandbox::{SandboxNetwork, try_run_launcher};
use agena_process::sandbox_browser::{
    SandboxedChromeLaunch, launch_sandboxed_chrome, try_run_worker,
};

fn find_chrome() -> PathBuf {
    for candidate in [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ] {
        let p = PathBuf::from(candidate);
        if p.exists() {
            return p;
        }
    }
    panic!("No Chrome/Chromium binary found for smoke test");
}

fn local_non_loopback_ipv4() -> Ipv4Addr {
    let sock = UdpSocket::bind("0.0.0.0:0").expect("bind udp");
    sock.connect("192.0.2.1:80")
        .expect("connect udp route probe");
    match sock.local_addr().expect("local addr").ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => ip,
        other => panic!("Expected non-loopback IPv4 interface, got {other}"),
    }
}

fn chrome_args(profile_dir: &std::path::Path) -> Vec<String> {
    vec![
        "--headless=new".into(),
        "--no-sandbox".into(),
        "--disable-gpu".into(),
        "--disable-dev-shm-usage".into(),
        "--disable-background-networking".into(),
        "--dns-prefetch-disable".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--remote-debugging-port=0".into(),
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--user-data-dir={}", profile_dir.display()),
        "about:blank".into(),
    ]
}

fn spawn_http_fixture(ip: Ipv4Addr, body: &'static str) -> (u16, Arc<AtomicBool>) {
    let listener = TcpListener::bind((ip, 0)).expect("bind http fixture");
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (port, stop)
}

/// Minimal RFC 6455 client over loopback for sending/receiving CDP JSON frames.
struct MiniWs {
    stream: TcpStream,
    next_id: u64,
}

impl MiniWs {
    fn connect(ws_url: &str) -> Self {
        let rest = ws_url.strip_prefix("ws://").expect("ws:// url");
        let (host_port, path) = rest.split_once('/').expect("host/path");
        let path = format!("/{path}");
        let mut stream = TcpStream::connect(host_port).expect("connect ws relay");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            header.push(byte[0]);
        }
        let header_str = String::from_utf8_lossy(&header);
        assert!(
            header_str.starts_with("HTTP/1.1 101"),
            "WebSocket upgrade failed: {header_str}"
        );
        Self { stream, next_id: 1 }
    }

    fn send_text(&mut self, text: &str) {
        let payload = text.as_bytes();
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = vec![0x81u8];
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() < 65536 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).unwrap();
    }

    fn recv_text(&mut self) -> String {
        loop {
            let mut h = [0u8; 2];
            self.stream.read_exact(&mut h).unwrap();
            let opcode = h[0] & 0x0f;
            let masked = (h[1] & 0x80) != 0;
            let mut len = (h[1] & 0x7f) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                self.stream.read_exact(&mut b).unwrap();
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.stream.read_exact(&mut b).unwrap();
                len = u64::from_be_bytes(b);
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m).unwrap();
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.stream.read_exact(&mut payload).unwrap();
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            if opcode == 0x01 {
                return String::from_utf8(payload).unwrap();
            }
        }
    }

    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
        session_id: Option<&str>,
    ) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = serde_json::json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = serde_json::Value::String(sid.to_owned());
        }
        self.send_text(&msg.to_string());
        loop {
            let raw = self.recv_text();
            let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                return val;
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(code) = try_run_launcher() {
        std::process::exit(code);
    }
    if let Some(code) = try_run_worker() {
        std::process::exit(code);
    }

    let chrome = find_chrome();

    // --- Test 1: Offline MXC Chrome ---
    {
        let prof = tempfile::tempdir()?;
        let mut proc = launch_sandboxed_chrome(SandboxedChromeLaunch {
            chrome_executable: chrome.clone(),
            chrome_args: chrome_args(prof.path()),
            profile_dir: prof.path().to_path_buf(),
            temp_profile_dir: None,
            startup_timeout: Duration::from_secs(20),
            network: SandboxNetwork::Disabled,
        })?;
        let mut ws = MiniWs::connect(&proc.ws_url);
        let ver = ws.call("Browser.getVersion", serde_json::json!({}), None);
        let product = ver["result"]["product"].as_str().unwrap_or("");
        assert!(
            product.contains("Chrome") || product.contains("Chromium"),
            "Unexpected Browser.getVersion: {ver}"
        );
        proc.terminate_gracefully(Duration::from_secs(5));
        assert!(
            prof.path().exists(),
            "Persistent profile dir must be preserved"
        );
        println!("PASS [1/2]: Offline MXC Chrome booted ({product}) & shut down gracefully");
    }

    // --- Test 2: Native MXC egress allow/deny enforced on Chrome at kernel level ---
    {
        let ip = local_non_loopback_ipv4();
        let (allowed_port, stop_a) = spawn_http_fixture(ip, "ALLOWED_OK");
        let (denied_port, stop_b) = spawn_http_fixture(ip, "DENIED_FAIL");

        let policy = NetworkPermissionConfig {
            egress: Some(NetworkEgressConfig {
                default: Some(NetworkAction::Deny),
                allow: Some(vec![NetworkRuleConfig {
                    to: Some(vec![NetworkPeerConfig {
                        cidr: format!("{ip}/32"),
                        except: vec![],
                    }]),
                    ports: Some(vec![NetworkPortConfig {
                        port: Some(allowed_port),
                        end_port: None,
                        protocol: Some(NetworkProtocol::Tcp),
                    }]),
                }]),
                deny: Some(vec![NetworkRuleConfig {
                    to: Some(vec![NetworkPeerConfig {
                        cidr: format!("{ip}/32"),
                        except: vec![],
                    }]),
                    ports: Some(vec![NetworkPortConfig {
                        port: Some(denied_port),
                        end_port: None,
                        protocol: Some(NetworkProtocol::Tcp),
                    }]),
                }]),
            }),
            ingress: None,
        };

        let prof = tempfile::tempdir()?;
        let mut proc = launch_sandboxed_chrome(SandboxedChromeLaunch {
            chrome_executable: chrome,
            chrome_args: chrome_args(prof.path()),
            profile_dir: prof.path().to_path_buf(),
            temp_profile_dir: None,
            startup_timeout: Duration::from_secs(20),
            network: SandboxNetwork::Native { policy },
        })?;

        let mut ws = MiniWs::connect(&proc.ws_url);
        let target = ws.call(
            "Target.createTarget",
            serde_json::json!({"url": "about:blank"}),
            None,
        );
        let target_id = target["result"]["targetId"].as_str().expect("targetId");
        let attached = ws.call(
            "Target.attachToTarget",
            serde_json::json!({"targetId": target_id, "flatten": true}),
            None,
        );
        let sid = attached["result"]["sessionId"].as_str().expect("sessionId");

        // Fetch ALLOWED port from inside Chrome (no CDP Fetch interception!)
        let allow_expr = format!(
            "fetch('http://{ip}:{allowed_port}/').then(r => r.text()).catch(e => 'ERR:' + e)"
        );
        let allow_res = ws.call(
            "Runtime.evaluate",
            serde_json::json!({"expression": allow_expr, "awaitPromise": true, "returnByValue": true}),
            Some(sid),
        );
        let allow_val = allow_res["result"]["result"]["value"]
            .as_str()
            .unwrap_or("");
        assert_eq!(
            allow_val, "ALLOWED_OK",
            "Allowed port should succeed: {allow_res}"
        );

        // Fetch DENIED port from inside Chrome (must be blocked by MXC nftables!)
        let deny_expr = format!(
            "fetch('http://{ip}:{denied_port}/').then(r => r.text()).catch(e => 'ERR:' + e)"
        );
        let deny_res = ws.call(
            "Runtime.evaluate",
            serde_json::json!({"expression": deny_expr, "awaitPromise": true, "returnByValue": true}),
            Some(sid),
        );
        let deny_val = deny_res["result"]["result"]["value"].as_str().unwrap_or("");
        assert!(
            deny_val.starts_with("ERR:"),
            "Denied port MUST be blocked by MXC kernel nftables, got: {deny_res}"
        );

        proc.terminate_gracefully(Duration::from_secs(5));
        stop_a.store(true, Ordering::Release);
        stop_b.store(true, Ordering::Release);
        println!(
            "PASS [2/2]: Native MXC Chrome enforced kernel network policy (allowed={allow_val}, denied={deny_val})"
        );
    }

    Ok(())
}
